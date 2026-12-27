//! `IsoWorld.render` and `IsoCell.render` (`FBORenderCell`) through
//! pz-world-render and pz-iso-render: the render squares of the chunks
//! the streamer handed off, the lighting frame of each player, the chunk
//! textures culled to the screen (`plan_chunks`) and the frame itself
//! (`world_frame_full`: the chunk composite, the translucent passes and
//! the screen shader).

use crate::iso_world::{IsoWorld, RenderChunkEvents};
use crate::world_models::{CharacterView, CorpseSquare, WorldModels};
use pz_character_model::corpse::PointLight;
use pz_character_model::lights::LightContext;
use pz_entity::runtime_load::{HostResult, RuntimeHostError};
use pz_fs::GameFs;
use pz_iso_render::cache::ChunkCache;
use pz_iso_render::chunk::dirty;
use pz_iso_render::cutaways::{CutawayPlayer, Cutaways, Drawn};
use pz_iso_render::frame::{plan_chunks, world_frame_for_player_extras, FrameSize, PlayerView};
use pz_iso_render::objects::FrameObjects;
use pz_iso_render::outlines::OutlineHighlight;
use pz_iso_render::weather::{SurfaceSettings, SurfaceTextures, Surfaces};
use pz_iso_render::weather_fx::{IsoWeatherFx, WeatherFxView};
use pz_iso_render::weather_fx_mask::{
    render_weather_fx, FxMaskCharacters, FxMaskFrame, FxMaskPlayer, FxMaskSprites, WeatherFxMask,
};
use pz_iso_render::{Camera, ChunkRenderer, CutawayWorld, RenderInfos};
use pz_lighting::jni::{
    detection_range, effective_fatigue, player_torch_id, IsoDirection, PlayerInput, TorchInfo,
    VisionConeInput,
};
use pz_lua_api::bind_character_sim::{LuaGameCharacter, LuaGameCharacterRef};
use pz_render::tile_depth::{
    TileDepthTextureAssignmentManager, TileDepthTextureManager, TileGeometryManager,
};
use pz_render::{DrawCmd, ScreenParams, Texture, TextureManager};
use pz_world::isoregion::IsoRegions;
use pz_world::square::IsoDirections;
use pz_world_render::{
    check_changed_buildings, default_player, ClimateSettings, GameTextures, NoWorldHooks,
    master_region, PendingRender, PlayerFrameInput, PuddleInputs, RenderInvalidation, RenderWorld,
    SpriteCache, WorldFxMask, WorldLighting, WorldView,
};
use std::cell::RefCell;
use std::time::Instant;

#[cfg(test)]
mod city_tests;
#[cfg(test)]
mod host_tests;

/// `IsoPlayer.MAX`.
const MAX_PLAYERS: usize = 4;

/// Port extension: how many chunks around the player the 3D view draws
/// (6 = 13 x 13 chunks, about 50 squares each way).
const VIEW3D_CHUNK_RADIUS: i32 = 6;
/// Port extension: in third person, walls whose centre is closer than this
/// (model units) to the camera are not drawn.
const VIEW3D_NEAR_WALL: f32 = 0.9;
/// How far from its position (squares) a character's body, what it carries,
/// its shadow and its outline can reach.
const CHARACTER_REACH: f32 = 4.0;
/// Port extension: the lift between stacked flat faces on one square.
const VIEW3D_FLOOR_LAYER_LIFT: f32 = 0.004;
/// LWJGL key codes the 3D view reads.
const KEY_O: usize = 24;
const KEY_LSHIFT: usize = 42;
const KEY_RSHIFT: usize = 54;
/// GLFW's middle mouse button.
const MOUSE_MIDDLE: usize = 2;

/// What one player's frame of the world is drawn from.
pub struct RenderView {
    /// `IsoCamera.frameState.playerIndex`.
    pub player: usize,
    /// The camera character's position and `getDir()`.
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub dir: IsoDirections,
    /// The player's chunk map: `getWorldXMin()`, `getWorldYMin()` and
    /// `chunkGridWidth`.
    pub chunk_map: (i32, i32, i32),
    /// The offscreen view (`IsoCamera.getOffscreenWidth/Height(player)`).
    pub width: u32,
    pub height: u32,
    /// Split-screen quarter/half placement inside the shared offscreen buffer
    /// (`None` for single player).
    pub split_view: Option<PlayerView>,
    /// `Core.getZoom(player)`.
    pub zoom: f32,
    /// `RenderSettings` over `ClimateManager`.
    pub climate: ClimateSettings,
    /// The player's `WeatherShader` inputs.
    pub screen: ScreenParams,
    /// `PlayerCamera.rightClickX/Y`: aiming / right-click look-ahead pan.
    pub right_click_pan: (f32, f32),
    /// `isAiming()`.
    pub aiming: bool,
    /// What the mouse of an aiming player points at, on their level.
    pub mouse: Option<[f32; 2]>,
    pub tick: i64,
    pub multiplier: f32,
}

/// The render side of the world: the tile depth tables, the render
/// squares and their lighting, each player's chunk textures and cutaways.
pub struct WorldRender {
    /// What each player's screen showed of the world the last time.
    pub(crate) shows: [Option<pz_iso_render::models::Frustum>; MAX_PLAYERS],
    drawn_door_hits: Vec<pz_pathfind::mover::ObjectRef>,
    depth: TileDepthTextureManager,
    assignments: TileDepthTextureAssignmentManager,
    geometry: TileGeometryManager,
    /// `SEAMS_01.png`'s masks and the cutaway stencils.
    seams: Vec<Texture>,
    cutaway_stencils: Vec<Texture>,
    drop_shadow: Option<Texture>,
    /// The `blood_floor_*` tiles (`Texture.getSharedTexture` in
    /// `renderOneLevel_Blood`).
    surface_textures: GroundTextures,
    surface_checks: [pz_iso_render::weather::SurfaceChecks; MAX_PLAYERS],
    pub splashes: crate::world_surfaces::WorldSplashes,
    winter: [bool; MAX_PLAYERS],
    puddle_geometry_settings: Option<(i32, bool)>,
    sprites: SpriteCache,
    pub world: RenderWorld,
    pub lighting: WorldLighting,
    /// `IsoFire.lightSource` links kept in step with [`WorldLighting`].
    pub fire_lights: pz_world_render::FireLightLinks,
    /// `FBORenderChunkManager`'s chunk textures, per player.
    caches: [ChunkCache; MAX_PLAYERS],
    /// What the chunk renderer recorded about each drawn object
    /// (`IsoObject.getRenderInfo(player)`), for the object picker.
    pub infos: RenderInfos,
    cutaways: [Cutaways; MAX_PLAYERS],
    /// What each player's chunk textures were cut away as.
    drawn: [Drawn; MAX_PLAYERS],
    /// The furniture between each player and the camera, see-through while
    /// it hides them.
    obscuring: [pz_iso_render::obscuring::Obscuring; MAX_PLAYERS],
    start: Instant,
    /// Tests: the time since `start`, not measured.
    #[cfg(test)]
    fixed_nanos: Option<u64>,
    /// The lighting session failed; frames draw unlit.
    lighting_error: bool,
    /// The last corpse render error, reported once.
    corpse_error: Option<String>,
    /// The last mannequin render error, reported once.
    mannequin_error: Option<String>,
    /// What the square mutations changed since the last frame.
    pub pending: PendingRender,
    /// Squares reported `first_seen` by `WorldLighting::frame`, queued for
    /// `Meta.instance.dealWithSquareSeen` / `Meta.instance.update`.
    pending_first_seen: Vec<(i32, i32, i32)>,
    /// The characters the last player frame drew (local players by
    /// index, zombies by position in the world's list), for their
    /// `renderlast`.
    pub drawn_players: [bool; MAX_PLAYERS],
    pub drawn_zombies: Vec<usize>,
    /// Per-world state for `FrameExtras` (ImprovedFog, CorpseFlies, VisPolyChunks, WorldMarkers).
    pub extras: crate::world_extras::WorldExtras,
    /// `WeatherFxMask.playerFxMasks`.
    fx_masks: [WeatherFxMask; MAX_PLAYERS],
    /// `WeatherFxMask.init`'s stand-in sprites, built on the first frame.
    fx_sprites: Option<FxMaskSprites>,
    /// `WeatherFxMask.playerHasMaskToDraw(player)` after the last frame's
    /// `initMask`, for `IsoWeatherFX.update`.
    pub fx_mask_to_draw: [bool; MAX_PLAYERS],
    /// Port extension: the 3D view (off by default).
    pub view3d: pz_world3d::view::ViewState,
    /// Last frame's O and middle-button state, for presses.
    view3d_held: (bool, bool),
    /// The cursor was freed with the middle button: no mouse-look.
    view3d_cursor_free: bool,
}

/// `GameWindow.enter`'s tile packs at `Core.tileScale` 2. The original
/// loads them before any world. The port loads them when a game starts
/// loading, so that the menu does not pay for them; square loading
/// (`TileOverlays.updateTileOverlaySprite`) needs them. Loads once.
pub fn load_tile_packs(fs: &GameFs, tm: &mut TextureManager) {
    if tm.packs.iter().any(|p| p.pack_name == "Tiles2x") {
        return;
    }
    let flags = if tm.use_compression { 4 } else { 0 } | 0x40;
    for (pack, f) in [
        ("Tiles2x", flags),
        ("Overlays2x", flags),
        ("JumboTrees2x", flags),
        ("JumboTreesBigs2x", flags),
        ("Tiles2x.floor", flags & !4),
        ("B42ChunkCaching2x", flags),
        ("B42ChunkCaching2x.floor", flags & !4),
        ("Clock2x", flags),
    ] {
        tm.load_texture_pack(fs, pack, f, None);
    }
    for pack in crate::boot::new_packs(fs, true) {
        let f = if pack.ends_with(".floor") { flags & !4 } else { flags };
        tm.load_texture_pack(fs, &pack, f, None);
    }
    let mods = fs.mod_ids().to_vec();
    tm.set_texture_pack_lookup(&mods);
}

/// How far something lying on a square may reach out of it: three tiles,
/// for bodies and long items.
const MARGIN: i32 = 3 * 64 * pz_render::iso::TILE_SCALE;

/// The squares that can reach the view and hold what is drawn by itself,
/// not into the chunk textures. Found in one walk over the chunk levels on
/// screen, in the original's order: a city has far more squares around it.
#[derive(Default)]
struct Things {
    corpses: Vec<pz_world::SquareRef>,
    items: Vec<pz_world::SquareRef>,
    mannequins: Vec<pz_world::SquareRef>,
    /// Objects highlighted for the player.
    outlined: Vec<pz_world::SquareRef>,
}

impl Things {
    fn on_screen(cell: &pz_world::chunk::IsoCell, v: &RenderView, cam: &Camera) -> Self {
        use pz_world::objects::ObjectKind;
        let render_hl = pz_lua_api::bind_character_sim::outline::RENDER_CONTAINER_HIGHLIGHT;
        let mut found = Things::default();
        let wide = Camera { off_x: cam.off_x - MARGIN, off_y: cam.off_y - MARGIN, ..*cam };
        let margin = (2.0 * MARGIN as f32 / cam.zoom).ceil() as u32;
        let (width, height) = (v.width + margin, v.height + margin);
        let (x0, y0, n) = v.chunk_map;
        // The squares of the highlighted objects; `None`: look at them all.
        let highlighted = if render_hl { pz_world::object_slot::outlined_squares(v.player) } else { Some(Default::default()) };
        for (wx, wy) in (x0..x0 + n).flat_map(|wx| (y0..y0 + n).map(move |wy| (wx, wy))) {
            let Some(chunk) = cell.chunks.get(&(wx, wy)) else { continue };
            let levels = (chunk.min_level..=chunk.max_level)
                .filter(|&z| pz_iso_render::cache::level_on_screen(&wide, width, height, wx, wy, z));
            for slot in levels.flat_map(|z| chunk.level_squares(z)) {
                let square = slot.borrow();
                let (mut item, mut mannequin) = (false, false);
                for object in square.objects.iter().filter(|o| o.stands_alone()) {
                    if let Ok(o) = object.try_borrow() {
                        item |= matches!(o.kind, ObjectKind::WorldInventory(_));
                        mannequin |= matches!(o.kind, ObjectKind::Mannequin(_));
                    }
                }
                let outlined = match &highlighted {
                    Some(squares) => !squares.is_empty() && squares.contains(&(square.x, square.y, square.z)),
                    None => square.objects.iter().any(|o| o.try_borrow().is_ok_and(|o| o.outline.shown(v.player, render_hl).is_some())),
                };
                let push = |there: bool, list: &mut Vec<_>| {
                    if there {
                        list.push(slot.ref_handle());
                    }
                };
                push(mannequin, &mut found.mannequins);
                push(outlined, &mut found.outlined);
                let corpse = !square.static_moving.is_empty();
                if (corpse || item) && square_on_screen(cam, v, square.x, square.y, square.z) {
                    push(corpse, &mut found.corpses);
                    push(item, &mut found.items);
                }
            }
        }
        found
    }
}

/// Whether anything lying on square `(x, y, z)` can reach the view: its
/// diamond with a margin of [`MARGIN`].
fn square_on_screen(cam: &Camera, v: &RenderView, x: i32, y: i32, z: i32) -> bool {
    const MARGIN: f32 = self::MARGIN as f32;
    let (x, y, z) = (x as f32, y as f32, z as f32);
    let sx = pz_render::iso::x_to_screen(x, y) - cam.off_x as f32;
    let sy = pz_render::iso::y_to_screen(x, y, z, 0) - cam.off_y as f32;
    (-MARGIN..v.width as f32 * v.zoom + MARGIN).contains(&sx)
        && (-MARGIN..v.height as f32 * v.zoom + MARGIN).contains(&sy)
}

/// `IsoCell.playerWindowPeekingRoomId`: the room somebody outside looks into,
/// at a window or a door of it that lets see.
fn peeked_into(view: &WorldView<'_>, world: &RenderWorld, v: &RenderView) -> Option<pz_iso_render::cutaways::PeekedRoom> {
    use pz_iso_render::cutaways::{peeked_in_room, CutawayWorld, Dir8};
    use pz_world::los::{line_clear, TestResults};
    let (x, y, z) = (v.x.floor() as i32, v.y.floor() as i32, v.z.floor() as i32);
    let square = world.square(x, y, z)?;
    if square.cut.room.is_some() {
        return None;
    }
    let env = pz_world::square::VisionEnv::new(view.cell, view.sprites, &pz_world::square::NoSquareHooks);
    let look = Dir8::ALL.into_iter().find(|d| d.delta() == v.dir.delta())?;
    peeked_in_room(world, square, look, |dx, dy| line_clear(&env, x, y, z, x + dx, y + dy, z, false) != TestResults::Blocked)
}

/// Whether a player is shown who stands on a square: those the character
/// sees, or all but the ones on a floor that is not drawn.
fn shows_who_is_on(light: Option<&pz_lighting::jni::SquareLight>, drawn: &pz_iso_render::cutaways::Drawn, (x, y, z): (i32, i32, i32)) -> bool {
    light.is_none_or(|l| l.vis & 2 != 0) || pz_world_render::lighting::full_view() && drawn.shows(x, y, z)
}

impl WorldRender {

    /// The textures and tables the world renderer reads: the tile packs
    /// (see [`load_tile_packs`]), `TileDepthTextureManager.init`, the tile
    /// depth assignments and the tile geometry, the seam and cutaway masks.
    pub fn new(game_dir: &std::path::Path, fs: &mut GameFs, tm: &mut TextureManager) -> Self {
        load_tile_packs(fs, tm);
        let depth = TileDepthTextureManager::init(fs, tm);
        let assignments = TileDepthTextureAssignmentManager::init(fs);
        let geometry = TileGeometryManager::from_media_dirs([game_dir.join("media").as_path()]);
        let seams = tm
            .shared_texture_flags(fs, "media/depthmaps/SEAMS_01.png", 0)
            .map(|t| pz_iso_render::seam::seam_masks(&t))
            .unwrap_or_default();
        let cutaway_stencils = [
            "media/wallcutaways.png",
            "media/windowframe_cutaways.png",
            "media/windowframe_cutaways_2.png",
            "media/windowframe_cutaways_3.png",
        ]
        .iter()
        .filter_map(|p| tm.shared_texture_flags(fs, p, 3))
        .collect();
        WorldRender {
            shows: [None; MAX_PLAYERS],
            drawn_door_hits: Vec::new(),
            depth,
            assignments,
            geometry,
            seams,
            cutaway_stencils,
            drop_shadow: tm.shared_texture_flags(fs, "media/textures/NewShadow.png", 0),
            surface_checks: Default::default(),
            splashes: crate::world_surfaces::WorldSplashes::new(),
            winter: Default::default(),
            puddle_geometry_settings: None,
            surface_textures: GroundTextures(
                pz_iso_render::blood::FLOOR_BLOOD_TYPES
                    .iter()
                    .map(|&name| name.to_owned())
                    .chain(["media/textures/river_bottom.png", "media/textures/puddles_hm.png", "media/textures/CMVehicleReflection/ref_am.png"].map(str::to_owned))
                    .chain((0..48).map(|index| format!("e_newsnow_ground_1_{index}")))
                    .chain(crate::world_surfaces::splash_texture_names())
                    .filter_map(|name| tm.shared_texture(fs, &name).map(|tex| (name, tex)))
                    .collect(),
            ),
            sprites: SpriteCache::new(),
            world: RenderWorld::new(),
            lighting: WorldLighting::new(),
            fire_lights: pz_world_render::FireLightLinks::new(),
            caches: Default::default(),
            infos: RenderInfos::new(),
            obscuring: Default::default(),
            cutaways: std::array::from_fn(|_| Cutaways::new()),
            drawn: Default::default(),
            start: Instant::now(),
            #[cfg(test)]
            fixed_nanos: None,
            lighting_error: false,
            corpse_error: None,
            mannequin_error: None,
            pending: PendingRender::new(),
            pending_first_seen: Vec::new(),
            drawn_players: [false; MAX_PLAYERS],
            drawn_zombies: Vec::new(),
            extras: crate::world_extras::WorldExtras::new(fs, tm),
            fx_masks: std::array::from_fn(|_| WeatherFxMask::default()),
            fx_sprites: None,
            fx_mask_to_draw: [false; MAX_PLAYERS],
            view3d: Default::default(),
            view3d_held: (false, false),
            view3d_cursor_free: false,
        }
    }

    /// Drain squares seen for the first time since the last `Meta.update`.
    pub fn take_first_seen(&mut self) -> Vec<(i32, i32, i32)> {
        std::mem::take(&mut self.pending_first_seen)
    }

    /// Port extension: player 0's 3D view keys and mouse-look, before its
    /// frame. O turns first person on and off, Shift+O swaps first and
    /// third person, the middle button frees the cursor (for the UI) and
    /// captures it again. `facing` is the player's `getDir()` vector.
    pub fn update_view3d(&mut self, facing: (i32, i32)) {
        let (o, shift, middle) = pz_input::with_input(|i| {
            (
                i.keys_down[KEY_O],
                i.keys_down[KEY_LSHIFT] || i.keys_down[KEY_RSHIFT],
                i.buttons_down[MOUSE_MIDDLE],
            )
        });
        let typing = pz_lua_api::bind_core::shared_core()
            .borrow()
            .is_doing_text_entry();
        let (o_held, middle_held) = self.view3d_held;
        self.view3d_held = (o, middle);
        if o && !o_held && !typing {
            if shift {
                self.view3d.swap_person((facing.0 as f32, facing.1 as f32));
            } else {
                self.view3d.toggle_first_person((facing.0 as f32, facing.1 as f32));
            }
        }
        let on = self.view3d.is_3d();
        if !on {
            self.view3d_cursor_free = false;
        } else if middle && !middle_held {
            self.view3d_cursor_free = !self.view3d_cursor_free;
        }
        let look = on && !self.view3d_cursor_free;
        pz_input::set_mouse_look(look);
        if !look {
            // The world mouse follows the crosshair only under mouse-look
            // (set in `render_player`); otherwise it is the real cursor.
            pz_input::set_world_mouse(None);
        }
        let (dx, dy) = pz_input::take_mouse_motion();
        if look {
            self.view3d.apply_mouse(dx, dy);
        }
        pz_player_input::set_view_yaw(0, on.then_some(self.view3d.yaw));
    }

    /// Port extension: the 3D view's faces within [`VIEW3D_CHUNK_RADIUS`]
    /// chunks of the camera character, in model space around it. Floors
    /// above the camera are seen from below, so they take the light of the
    /// square under them (their own is the light on their upper side).
    fn view3d_faces(&self, v: &RenderView) -> Vec<pz_world3d::mesh::Face> {
        let origin = [v.x, v.y, v.z];
        let mut faces = Vec::new();
        let (pwx, pwy) = (
            pz_render::iso::fastfloor(v.x / 8.0),
            pz_render::iso::fastfloor(v.y / 8.0),
        );
        let eye_level = pz_render::iso::fastfloor(v.z);
        for wx in pwx - VIEW3D_CHUNK_RADIUS..=pwx + VIEW3D_CHUNK_RADIUS {
            for wy in pwy - VIEW3D_CHUNK_RADIUS..=pwy + VIEW3D_CHUNK_RADIUS {
                let Some((lo, hi)) = self.world.chunk_levels(wx, wy) else {
                    continue;
                };
                for z in lo..=hi {
                    for sq in self.world.level_squares(wx, wy, z).iter().flatten() {
                        let start = faces.len();
                        pz_world3d::mesh::square_faces(sq, origin, &mut faces);
                        self.view3d_relight(v, eye_level, sq, &mut faces[start..]);
                        // Rugs and other floor-layer sprites lie on the
                        // floor: lift each later flat face a little so it
                        // does not z-fight the one under it.
                        let mut layer = 0.0;
                        for f in &mut faces[start..] {
                            let y = f.pos[0][1];
                            if f.pos.iter().all(|p| (p[1] - y).abs() < 1.0e-4) {
                                for p in &mut f.pos {
                                    p[1] += layer;
                                }
                                layer += VIEW3D_FLOOR_LAYER_LIFT;
                            }
                        }
                    }
                }
            }
        }
        faces
    }

    /// Port extension: the sprites' lights are for the faces the
    /// isometric camera sees. A floor above the camera is seen from below,
    /// so it takes the light of the square under it. A north or west wall
    /// seen from its north or west side takes the light of the square on
    /// that side (its own square's light is the other side's, often the
    /// dark outdoors).
    fn view3d_relight(
        &self,
        v: &RenderView,
        eye_level: i32,
        sq: &pz_iso_render::RenderSquare,
        faces: &mut [pz_world3d::mesh::Face],
    ) {
        let lights = |x: i32, y: i32, z: i32| self.world.square(x, y, z).map(|s| s.vert_lights);
        let below = (sq.z > eye_level).then(|| lights(sq.x, sq.y, sq.z - 1)).flatten();
        let north = (v.y < sq.y as f32).then(|| lights(sq.x, sq.y - 1, sq.z)).flatten();
        let west = (v.x < sq.x as f32).then(|| lights(sq.x - 1, sq.y, sq.z)).flatten();
        let plane = |f: &pz_world3d::mesh::Face, axis: usize| {
            let a = f.pos[0][axis];
            f.pos.iter().all(|p| (p[axis] - a).abs() < 1.0e-4)
        };
        // Model space: x = -(wx - ox), y = up, z = -(wy - oy).
        let north_z = -(sq.y as f32 - v.y);
        let west_x = -(sq.x as f32 - v.x);
        for f in faces {
            if plane(f, 1) {
                if let Some(l) = below {
                    f.color = [l[0], l[1], l[2], l[3]];
                }
            } else if plane(f, 2) && (f.pos[0][2] - north_z).abs() < 1.0e-3 {
                // Bottom (x, y), (x + 1, y), then the tops: the north
                // square's south corners.
                if let Some(l) = north {
                    f.color = [l[3], l[2], l[2], l[3]];
                }
            } else if plane(f, 0) && (f.pos[0][0] - west_x).abs() < 1.0e-3 {
                // Bottom (x, y), (x, y + 1), then the tops: the west
                // square's east corners.
                if let Some(l) = west {
                    f.color = [l[1], l[2], l[2], l[1]];
                }
            }
        }
    }

    fn update_door_hits(
        &mut self,
        runtime: &pz_world_states::StatesRuntime,
        render_effects: &crate::world_render_effects::WorldRenderEffects,
        cell: &pz_world::IsoCell,
    ) -> HostResult<()> {
        let mut active = runtime.visible_door_hits(cell)?;
        for (pos, corners) in render_effects.visible_effects(cell) {
            if let Some((_, existing)) = active.iter_mut().find(|(p, _)| *p == pos) {
                for i in 0..4 {
                    existing[i][0] += corners[i][0];
                    existing[i][1] += corners[i][1];
                }
            } else {
                active.push((pos, corners));
            }
        }
        let previous = std::mem::take(&mut self.drawn_door_hits);
        for &pos in &previous {
            if !active.iter().any(|(p, _)| *p == pos) {
                self.set_door_offsets(pos, None);
            }
        }
        for (pos, corners) in active {
            self.set_door_offsets(pos, Some(corners));
            self.drawn_door_hits.push(pos);
        }
        Ok(())
    }

    fn set_door_offsets(&mut self, pos: pz_pathfind::mover::ObjectRef, offsets: Option<[[f32; 2]; 4]>) {
        let Some(object) = self.world.squares.get_mut(&(pos.x, pos.y, pos.z))
            .and_then(|sq| sq.objects.iter_mut().find(|o| o.id == pos.id)) else { return };
        if object.render_effect.as_deref() == offsets.as_ref() { return; }
        match (&mut object.render_effect, offsets) {
            (Some(old), Some(new)) => **old = new,
            (slot, new) => *slot = new.map(Box::new),
        }
        self.invalidate_floor_chunk(pos.x.div_euclid(8), pos.y.div_euclid(8), pos.z,
            pz_iso_render::chunk::dirty::OBJECT_MODIFY);
    }

    /// The same actual chunk cache invalidation used by RenderInvalidation,
    /// without borrowing unrelated lighting/sprite inputs before Native PC20.
    pub(crate) fn invalidate_floor_chunk(&mut self, wx: i32, wy: i32, level: i32, flags: u64) {
        for cache in &mut self.caches {
            cache.invalidate(wx, wy, level, flags);
        }
    }

    /// The `RenderSquareHooks` the square mutations (fire, Lua, the
    /// states) are given: chunk texture, lighting, water and building
    /// invalidation, rebuilt by the next frame.
    pub fn invalidation(
        &mut self,
        water_flag: pz_world::sprite::IsoFlagType,
        num_players: i32,
    ) -> RenderInvalidation<'_> {
        RenderInvalidation::new(
            &mut self.world,
            &mut self.lighting,
            &mut self.caches,
            &mut self.pending,
            water_flag,
            num_players,
        )
    }

    /// The pending rebuilds, before the lighting frames and chunk recording
    /// (`PendingRender::apply`).
    fn apply_pending(
        &mut self,
        view: &WorldView<'_>,
        regions: &IsoRegions,
        fs: &GameFs,
        tm: &mut TextureManager,
    ) -> HostResult<()> {
        let mut tex = GameTextures {
            fs,
            textures: tm,
            depth: &self.depth,
            assignments: &self.assignments,
            geometry: &self.geometry,
        };
        let core = pz_lua_api::bind_core::shared_core();
        let (perf_puddles, low_quality, shader) = {
            let core = core.borrow();
            (core.get_perf_puddles(), core.performance.puddles_quality == 2, core.performance.water_quality != 2)
        };
        if self.puddle_geometry_settings.replace((perf_puddles, low_quality)).is_some_and(|old| old != (perf_puddles, low_quality)) {
            self.world.puddles_recalc.extend(self.world.squares.keys());
            for cache in &mut self.caches { cache.invalidate_all(dirty::REDRAW); }
        }
        self.pending.apply(
            view,
            &mut self.world,
            &mut self.lighting,
            &NoWorldHooks,
            &mut self.sprites,
            &mut tex,
            PuddleInputs {
                regions,
                perf_puddles,
            },
        )?;
        let flow = pz_lua_api::bind_world::lua_world::shared_water_flow();
        let flow = flow.try_borrow().map_err(|_| RuntimeHostError::Borrowed("IsoWaterFlow"))?;
        for (wx, wy) in self.world.refresh_water(&flow, shader) {
            for cache in &mut self.caches { cache.invalidate_chunk(wx, wy, dirty::REDRAW); }
        }
        Ok(())
    }

    /// The chunks that entered the cell get their render squares and
    /// lighting chunk (`FBORenderChunk` creation, `LightingJNI.chunkLoaded`),
    /// the ones that left lose them.
    fn sync_chunks(
        &mut self,
        view: &WorldView<'_>,
        events: &mut RenderChunkEvents,
        fs: &GameFs,
        tm: &mut TextureManager,
    ) -> HostResult<()> {
        // The world chunks' splats, before chunks leave: a chunk that left
        // has no copy to add to.
        let lock_fps = pz_lua_api::bind_climate::climate_settings().lock_fps;
        for b in events.blood.drain(..) {
            if let Some(level) = self
                .world
                .add_blood_splat(b.wx, b.wy, b.x, b.y, b.z, b.kind, b.world_age, lock_fps)
            {
                for c in self.caches.iter_mut() {
                    c.invalidate(b.wx, b.wy, level, dirty::BLOOD);
                }
            }
        }
        self.infos.forget_chunks(&events.removed);
        for (wx, wy) in events.removed.drain(..) {
            self.world.remove_chunk(wx, wy);
            self.lighting.remove_chunk(wx, wy);
            self.extras.on_chunk_removed(wx, wy);
            self.splashes.on_chunk_removed(wx, wy);
        }
        let mut tex = GameTextures {
            fs,
            textures: tm,
            depth: &self.depth,
            assignments: &self.assignments,
            geometry: &self.geometry,
        };
        // TODO(port): `NoWorldHooks`: thumpables, barricades, power and
        // the players' torches (`WorldHooks`).
        let hooks = NoWorldHooks;
        // Preserve the current and remaining host notifications on a fault;
        // a Drain destructor would silently discard every unprocessed entry.
        while let Some(&(wx, wy)) = events.added.first() {
            for level in self
                .world
                .build_chunk(view, wx, wy, &mut self.sprites, &mut tex)?
            {
                for c in self.caches.iter_mut() {
                    c.invalidate(level.0, level.1, level.2, dirty::CREATE);
                }
            }
            // The neighbours' seams changed with it.
            for (nx, ny) in [(wx - 1, wy), (wx, wy - 1)] {
                for c in self.caches.iter_mut() {
                    c.invalidate_chunk(nx, ny, dirty::REDRAW);
                }
            }
            self.lighting.sync_chunk(view, wx, wy, &hooks)?;
            self.extras.on_chunk_added();
            events.added.remove(0);
        }
        Ok(())
    }

    /// `WeatherFxMask.init`: the floor and wall sprites the mask is drawn
    /// with and the white texture, once.
    fn init_fx_sprites(&mut self, view: &WorldView<'_>, fs: &GameFs, tm: &mut TextureManager) {
        if self.fx_sprites.is_some() {
            return;
        }
        let mut tex = GameTextures {
            fs,
            textures: tm,
            depth: &self.depth,
            assignments: &self.assignments,
            geometry: &self.geometry,
        };
        let cache = &mut self.sprites;
        let mut sprite = |name: &str| {
            let idx = *view.sprites.named_map.get(name)?;
            Some(cache.get(view.sprites, idx, &mut tex))
        };
        let [floor, n, w, nw, se] = FxMaskSprites::SPRITES;
        let mut sprites = FxMaskSprites {
            floor: sprite(floor),
            wall_n: sprite(n),
            wall_w: sprite(w),
            wall_nw: sprite(nw),
            wall_se: sprite(se),
            ..Default::default()
        };
        sprites.white = tm.shared_texture(fs, FxMaskSprites::WHITE);
        self.fx_sprites = Some(sprites);
    }

    /// `IsoDeadBody.render` and `renderShadow` for the corpses on the
    /// squares of the player's chunk map: their atlas draws and shadows
    /// into `objects`, the atlas render jobs into `jobs`.
    ///
    /// TODO(port): the stairs test of `renderCorpseShadows`, the on-screen
    /// and seen tests, and corpses in the 3D view.
    fn render_corpses(
        &mut self,
        view: &WorldView<'_>,
        v: &RenderView,
        cam: &Camera,
        squares: &[pz_world::SquareRef],
        models: &mut WorldModels,
        objects: &mut FrameObjects,
        jobs: &mut Vec<DrawCmd>,
    ) {
        let p = v.player as i32;
        let world_age_days = (pz_lua_api::bind_climate::shared_game_time()
            .borrow()
            .world_age_hours()
            / 24.0) as f32;
        for sq_owner in squares {
            let sq = sq_owner.borrow();
            let (sx, sy, sz) = (sq.x, sq.y, sq.z);
            let outside = sq.is_exterior(view.sprites);
            let room = sq.room_id != -1;
            // `BodyParams.initLights`: `square.lighting[0]`.
            let lights: Vec<PointLight> = self
                .lighting
                .result_lights(0, sx, sy, sz)
                .iter()
                .map(|l| PointLight {
                    x: l.x,
                    y: l.y,
                    z: l.z,
                    rgb: [l.r, l.g, l.b],
                    radius: l.radius,
                })
                .collect();
            let vert_light = self.lighting.square_light(p, sx, sy, sz).map(|l| l.vert_light);
            for body in &sq.static_moving {
                let Ok(mut body) = body.try_borrow_mut() else {
                    continue;
                };
                let rgb = vert_light
                    .as_ref()
                    .map(|vl| {
                        let c = pz_iso_render::models::interpolate_light(
                            vl,
                            body.base.x - sx as f32,
                            body.base.y - sy as f32,
                        );
                        [c.r, c.g, c.b]
                    })
                    .unwrap_or([v.climate.climate.ambient; 3]);
                let input = CorpseSquare {
                    outside,
                    room,
                    lights: lights.clone(),
                    light: [rgb[0], rgb[1], rgb[2], 1.0],
                    world_age_days,
                };
                match models.render_corpse(&mut body, &input, cam, jobs) {
                    Ok(Some(d)) => {
                        objects.corpses.extend(d.draws);
                        objects.corpse_shadows.push(d.shadow);
                    }
                    Ok(None) => {}
                    Err(e) => {
                        if self.corpse_error.as_deref() != Some(e.as_str()) {
                            eprintln!("ERROR: IsoDeadBody.render: {e}");
                            self.corpse_error = Some(e);
                        }
                    }
                }
            }
        }
    }

    /// `FBORenderCorpses.render(renderChunkIndex, IsoMannequin)` and
    /// `renderMannequinShadows`: draws ready mannequin models straight into
    /// dirty chunk textures (`objects.chunk_models`) and emits each
    /// mannequin's drop shadow every frame (`objects.mannequins`).
    #[allow(clippy::too_many_arguments)]
    fn render_mannequins(
        lighting: &WorldLighting,
        cache: &mut ChunkCache,
        mannequin_error: &mut Option<String>,
        view: &WorldView<'_>,
        v: &RenderView,
        chunks: &[pz_iso_render::frame::ChunkLevels<'_>],
        squares: &[pz_world::SquareRef],
        models: &mut WorldModels,
        objects: &mut FrameObjects,
    ) {
        let p_i32 = v.player as i32;
        let world_age_days = (pz_lua_api::bind_climate::shared_game_time()
            .borrow()
            .world_age_hours()
            / 24.0) as f32;
        let cam_xy = [v.x, v.y];
        for sq_owner in squares {
            let sq = sq_owner.borrow();
            let (sx, sy, sz) = (sq.x, sq.y, sq.z);
            let (wx, wy) = (sx.div_euclid(8), sy.div_euclid(8));
            let outside = sq.is_exterior(view.sprites);
            let room = sq.room_id != -1;
            let rgb = lighting
                .square_light(p_i32, sx, sy, sz)
                .map(|l| {
                    let c = pz_iso_render::models::interpolate_light(&l.vert_light, 0.5, 0.5);
                    [c.r, c.g, c.b]
                })
                .unwrap_or([v.climate.climate.ambient; 3]);
            // Collect table surface offsets for every object on the square.
            let mut surfaces_all = Vec::new();
            for slot in &sq.objects {
                let handle = slot.ref_handle();
                let Ok(o) = handle.try_borrow() else { continue };
                if let Ok(Some(s)) = o.sprite.metadata_projection(view.sprites) {
                    let info = s.properties.surface_info(&view.sprites.alias);
                    if info.is_table {
                        surfaces_all.push(info.surface as f32);
                    }
                }
            }
            let dirty_texture = chunks
                .iter()
                .find(|c| {
                    c.dirty
                        && c.texture.wx == wx
                        && c.texture.wy == wy
                        && sz >= c.texture.min_level
                        && sz <= c.texture.top_level
                })
                .map(|c| c.texture);
            let mut surfaces_below = Vec::new();
            for slot in &sq.objects {
                let handle = slot.ref_handle();
                let Ok(mut obj) = handle.try_borrow_mut() else {
                    continue;
                };
                let obj_id = obj.id;
                if let pz_world::objects::ObjectKind::Mannequin(man) = &mut obj.kind {
                    let input = crate::world_models::MannequinSquare {
                        x: sx,
                        y: sy,
                        z: sz,
                        object_id: obj_id,
                        surfaces_below: surfaces_below.clone(),
                        surfaces_all: surfaces_all.clone(),
                        outside,
                        room,
                        light: [rgb[0], rgb[1], rgb[2], 1.0],
                        tint: [1.0; 3],
                        alpha: 1.0,
                        world_age_days,
                    };
                    match models.render_mannequin(man, &input, dirty_texture, cam_xy) {
                        Ok(d) => {
                            objects.mannequins.push(pz_iso_render::objects::ObjectRender {
                                shadow: Some(d.shadow),
                                ..Default::default()
                            });
                            if let Some(cm) = d.chunk_models {
                                objects.chunk_models.push(cm);
                            }
                            if d.pending_textures {
                                cache.invalidate(wx, wy, sz, dirty::REDRAW);
                            }
                        }
                        Err(e) => {
                            if mannequin_error.as_deref() != Some(e.as_str()) {
                                eprintln!("ERROR: IsoMannequin.render: {e}");
                                *mannequin_error = Some(e);
                            }
                        }
                    }
                }
                if let Ok(Some(s)) = obj.sprite.metadata_projection(view.sprites) {
                    let info = s.properties.surface_info(&view.sprites.alias);
                    if info.is_table {
                        surfaces_below.push(info.surface as f32);
                    }
                }
            }
        }
    }

    /// `IsoWorldInventoryObject.render`: draws placed 3D items through
    /// `WorldItemAtlas` (with `item_params_with_fluid` and `atlas_smart_texture`)
    /// and 2D sprite fallback into `objects.items`, prepending any pending
    /// atlas build commands into `jobs`.
    fn render_world_items(
        &mut self,
        view: &WorldView<'_>,
        v: &RenderView,
        cam: &Camera,
        squares: &[pz_world::SquareRef],
        models: &mut WorldModels,
        objects: &mut FrameObjects,
        jobs: &mut Vec<DrawCmd>,
    ) {
        models.take_world_item_jobs(jobs);
        let p = v.player as i32;
        let high_res = pz_lua_api::bind_core::shared_core()
            .try_borrow()
            .map_or(true, |c| c.get_option_high_res_placed_items());
        let max_zoom_is_one = pz_iso_render::item_atlas::max_zoom_is_one(high_res, v.zoom);
        for sq_owner in squares {
            let Ok(sq) = sq_owner.try_borrow() else {
                continue;
            };
            let (sx, sy, sz) = (sq.x, sq.y, sq.z);
            let carpet = sq.properties.property_equals(
                &view.sprites.alias,
                "FootstepMaterial",
                "Carpet",
            );
            let vert_light = self.lighting.square_light(p, sx, sy, sz).map(|l| l.vert_light);
            for obj_slot in &sq.objects {
                let Ok(obj) = obj_slot.try_borrow() else {
                    continue;
                };
                let pz_world::objects::ObjectKind::WorldInventory(floor_obj) = &obj.kind
                else {
                    continue;
                };
                let wio = floor_obj.borrow();
                let Some(item_ref) = wio.item.item_slot() else {
                    continue;
                };
                let wx_pos = sx as f32 + wio.xoff;
                let wy_pos = sy as f32 + wio.yoff;
                let wz_pos = sz as f32 + wio.zoff;
                let rgb = vert_light
                    .as_ref()
                    .map(|vl| {
                        let c = pz_iso_render::models::interpolate_light(
                            vl,
                            wio.xoff.clamp(0.0, 1.0),
                            wio.yoff.clamp(0.0, 1.0),
                        );
                        [c.r, c.g, c.b]
                    })
                    .unwrap_or([v.climate.climate.ambient; 3]);
                let at = pz_iso_render::item_atlas::ItemPlacement {
                    x: wx_pos,
                    y: wy_pos,
                    z: wz_pos,
                    carpet,
                    rgb,
                    alpha: 1.0,
                };
                match models.render_world_item(
                    item_ref,
                    &obj.components,
                    &at,
                    cam,
                    max_zoom_is_one,
                ) {
                    Ok(draws) => objects.items.extend(draws),
                    Err(e) => {
                        eprintln!("ERROR: IsoWorldInventoryObject.render: {e}");
                    }
                }
            }
        }
    }

    /// One player's world frame (`FBORenderCell.renderInternal` and what
    /// `IsoWorld.render` draws around it), appended to `out`.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    fn render_player(
        &mut self,
        view: &WorldView<'_>,
        v: &mut RenderView,
        models: Option<&mut WorldModels>,
        zombies: &[Box<LuaGameCharacter>],
        regions: &IsoRegions,
        weather_fx: Option<&RefCell<IsoWeatherFx>>,
        designation_registry: Option<&pz_world::designation::DesignationRegistryRef>,
        out: &mut Vec<DrawCmd>,
    ) {
        self.render_player_inner(view, v, models, zombies, &mut Default::default(), None, regions, weather_fx, designation_registry, out);
    }

    #[allow(clippy::too_many_arguments)]
    fn render_player_inner(
        &mut self,
        view: &WorldView<'_>,
        v: &mut RenderView,
        mut models: Option<&mut WorldModels>,
        zombies: &[Box<LuaGameCharacter>],
        horde: &mut crate::zombie_turns::HordeTime,
        vehicles: Option<(
            &crate::world_vehicles::WorldVehicles,
            &GameFs,
            &std::rc::Rc<std::cell::RefCell<TextureManager>>,
        )>,
        regions: &IsoRegions,
        weather_fx: Option<&RefCell<IsoWeatherFx>>,
        designation_registry: Option<&pz_world::designation::DesignationRegistryRef>,
        out: &mut Vec<DrawCmd>,
    ) {
        let p = v.player;
        let cam = Camera::player_with_pan(
            v.x,
            v.y,
            v.z,
            v.width as i32,
            v.height as i32,
            v.zoom,
            v.right_click_pan.0,
            v.right_click_pan.1,
        );
        let size = FrameSize {
            width: v.width,
            height: v.height,
        };
        // `LightingJNI.update` for the player, then the decoded results
        // into the render squares.
        if !self.lighting_error {
            let (player_input, cone_input) = player_lighting_inputs(p, view, v);
            let input = PlayerFrameInput {
                index: p as i32,
                player: player_input,
                cone: cone_input,
                chunk_x_min: v.chunk_map.0,
                chunk_y_min: v.chunk_map.1,
                chunk_grid_width: v.chunk_map.2,
            };
            let nanos = self.start.elapsed().as_nanos() as u64;
            #[cfg(test)]
            let nanos = self.fixed_nanos.unwrap_or(nanos);
            let (w, h) = (v.width, v.height);
            let on_screen = |wx: i32, wy: i32, z: i32| {
                pz_iso_render::cache::level_on_screen(&cam, w, h, wx, wy, z)
            };
            match self.lighting.frame(
                view,
                &input,
                &mut v.climate,
                &VehicleTorchesHooks,
                nanos,
                &on_screen,
            ) {
                Ok(r) => {
                    if !r.first_seen.is_empty() {
                        self.pending_first_seen.extend(r.first_seen);
                    }
                    for (wx, wy, z) in r.dirty_levels {
                        self.caches[p].invalidate(wx, wy, z, dirty::LIGHTING);
                    }
                    self.lighting.apply(p as i32, &mut self.world);
                }
                Err(e) => {
                    eprintln!("ERROR: LightingJNI: {e:?}");
                    self.lighting_error = true;
                }
            }
        }
        // Port extension: the 3D camera, for player 0 with the view on.
        let faces = if p == 0 && self.view3d.is_3d() {
            self.view3d_faces(v)
        } else {
            Vec::new()
        };
        let cam3 = if p == 0 {
            self.view3d.camera_with([v.x, v.y, v.z], [v.x, v.y, v.z], &faces)
        } else {
            None
        };
        // Third person: walls right at the camera would fill the frame.
        let mut faces = faces;
        if let (Some(c3), pz_world3d::ViewMode::ThirdPerson) = (&cam3, self.view3d.mode) {
            faces.retain(|f| {
                let vertical = (f.pos[0][1] - f.pos[2][1]).abs() > 1.0e-4;
                let cx = f.pos.iter().map(|p| p[0]).sum::<f32>() / 4.0;
                let cz = f.pos.iter().map(|p| p[2]).sum::<f32>() / 4.0;
                !(vertical && (cx - c3.eye[0]).hypot(cz - c3.eye[2]) < VIEW3D_NEAR_WALL)
            });
        }
        let first_person = p == 0 && self.view3d.mode == pz_world3d::ViewMode::FirstPerson;
        let aspect = v.width as f32 / v.height.max(1) as f32;
        // Port extension: under mouse-look the mouse acts where the
        // crosshair meets the world. Picking and context menus read the
        // isometric screen position, so hand them that point's.
        let look = cam3.is_some() && pz_input::with_input(|i| i.mouse_look);
        if let (true, Some(c3)) = (look, &cam3) {
            let hit = c3.pick(aspect, 0.0, 0.0, &faces).map(|m| {
                let [wx, wy, wz] = pz_world3d::from_model(m, [v.x, v.y, v.z]);
                let sx = pz_render::iso::x_to_screen(wx, wy) - cam.off_x as f32;
                let sy = pz_render::iso::y_to_screen(wx, wy, wz, 0) - cam.off_y as f32;
                ((sx / cam.zoom) as i32, (sy / cam.zoom) as i32)
            });
            pz_input::set_world_mouse(hit);
        }
        // TODO(port): world items and the remaining FrameExtras passes.
        let mut objects = FrameObjects::default();
        // `DeadBodyAtlas.render()`'s jobs, drawn before the world.
        let mut corpse_jobs = Vec::new();
        let things = if cam3.is_none() { Things::on_screen(view.cell, v, &cam) } else { Things::default() };
        if let Some(models) = models.as_deref_mut() {
            let camera = match &cam3 {
                Some(c3) => pz_iso_render::models::ModelCamera::perspective(
                    &cam,
                    c3.view(),
                    c3.projection(aspect),
                ),
                None => pz_iso_render::models::ModelCamera::new(
                    &cam,
                    v.width as f32 * v.zoom,
                    v.height as f32 * v.zoom,
                ),
            };
            let display_player = pz_lua_api::bind_core::shared_core()
                .borrow()
                .is_display_player_model();
            // The original draws the characters of the squares on screen.
            let frustum = camera.frustum();
            self.shows[p] = Some(frustum);
            let mut places = Vec::new();
            let place = |i: usize, z: *const LuaGameCharacter| {
                // SAFETY: plain values of each are read.
                let (x, y, z) = unsafe { ((*z).vars.x, (*z).vars.y, (*z).vars.z) };
                frustum.sees(x, y, z, CHARACTER_REACH).then(|| (i, (x.floor() as i32, y.floor() as i32, z.floor() as i32)))
            };
            // SAFETY: as [`place`] says.
            unsafe {
                match horde.may_show(zombies, &frustum, CHARACTER_REACH) {
                    Some(some) => pz_jobs::gather_some(zombies, &some, LuaGameCharacter::WHERE, &mut places, place),
                    None => pz_jobs::gather(zombies, LuaGameCharacter::WHERE, &mut places, place),
                }
            }
            let shown: Vec<usize> = places
                .into_iter()
                .flatten()
                .filter(|(_, square)| {
                    shows_who_is_on(self.lighting.square_light(p as i32, square.0, square.1, square.2), &self.drawn[p], *square) && view.cell.get_grid_square(square.0, square.1, square.2).is_some()
                })
                .map(|(i, _)| i)
                .collect();
            // The animals too, but for the ones inside a vehicle.
            let animals: Vec<LuaGameCharacterRef> = pz_lua_api::live_animals::current().map_or_else(Vec::new, |live| {
                let inside = live.vehicles.borrow();
                let mut list = live.list();
                list.retain(|a| {
                    let a = a.borrow();
                    !inside.contains_key(&a.id) && frustum.sees(a.vars.x, a.vars.y, a.vars.z, CHARACTER_REACH)
                });
                list
            });
            let mut posed: rustc_hash::FxHashSet<i32> = shown.iter().map(|&i| zombies[i].id).collect();
            posed.extend(animals.iter().map(|a| a.borrow().id));
            models.pose_characters(&posed);
            let mut draw = |chr: &LuaGameCharacter| {
                let (x, y, z) = (
                    chr.vars.x.floor() as i32,
                    chr.vars.y.floor() as i32,
                    chr.vars.z.floor() as i32,
                );
                let sq_owner = view.cell.get_grid_square(x, y, z)?;
                let sq = sq_owner.borrow();
                let light = self.lighting.square_light(p as i32, x, y, z);
                // Port extension: in first person the view is from inside
                // the camera character's head.
                let own_head = first_person
                    && chr.is_player()
                    && chr.player.player_index == v.player as i32;
                // Inside a car with a roof nobody is seen.
                let covered = chr.path.vehicle.is_some_and(|id| {
                    pz_vehicles::manager::vehicle_by_id(id).is_some_and(|v| !v.show_passenger(chr.path.vehicle_seat))
                });
                let hidden = own_head
                    || covered
                    || (chr.is_player() && !display_player)
                    || (!chr.is_player() && !shows_who_is_on(light, &self.drawn[p], (x, y, z)));
                if hidden {
                    return None;
                }
                let ambient = light.map(|l| {
                    pz_iso_render::models::interpolate_light(
                        &l.vert_light,
                        chr.vars.x - x as f32,
                        chr.vars.y - y as f32,
                    )
                });
                let color = ambient
                    .map(|c| [c.r, c.g, c.b])
                    .unwrap_or([v.climate.climate.ambient; 3]);
                let lighting = LightContext {
                    x: chr.vars.x,
                    y: chr.vars.y,
                    z: chr.vars.z,
                    result_lights: self.lighting.result_lights(p as i32, x, y, z).to_vec(),
                    target_ambient: color,
                    outside: sq.room_id == -1,
                    in_room: sq.room_id != -1,
                    // TODO(port): room-light ids.
                    room_light_ids: Vec::new(),
                    player_index: chr.is_player().then_some(chr.player.player_index),
                    torch_strength: player_torch_strength(chr),
                    forward: [chr.vars.forward_x, chr.vars.forward_y],
                    multiplier: v.multiplier,
                };
                let cv = CharacterView {
                    camera: &camera,
                    camera_index: p,
                    lighting: &lighting,
                    alpha: 1.0,
                    hidden,
                    height_above_floor: chr.vars.z - z as f32,
                    tick: v.tick,
                    thirty_fps_multiplier: v.multiplier / 1.6,
                };
                let mut object = models.render_character(chr, &cv)?;
                // `ModelSlotRenderData.init`: the outline when the
                // character is highlighted for this player, on the side of
                // the camera character it stands.
                let o = &chr.outline;
                object.outline = OutlineHighlight {
                    highlight: o.highlight,
                    attached: o.attached,
                    blink: o.blink,
                    col: o.col,
                }
                .character_request(p, chr.vars.x, chr.vars.y, chr.is_prone(), v.x, v.y);
                object.mover = Some(u64::from(chr.id as u32));
                Some(object)
            };
            self.drawn_players = [false; MAX_PLAYERS];
            self.drawn_zombies.clear();
            for n in 0..MAX_PLAYERS {
                // A player whose corpse was made is off the world: its
                // corpse draws instead.
                if let Some(player) = pz_lua_api::bind_players::player(n).filter(|p| !p.borrow().vars.died_body) {
                    if let Some(mut object) = draw(&player.borrow()) {
                        object.local_player = n == v.player;
                        objects.players.push(object);
                        self.drawn_players[n] = true;
                    }
                }
            }
            for i in shown {
                if let Some(object) = draw(&zombies[i]) {
                    objects.moving.push(object);
                    self.drawn_zombies.push(i);
                }
            }
            objects.moving.extend(animals.iter().filter_map(|a| draw(&a.borrow())));
            // Port extension: the 3D view draws no corpses, and its frame
            // does not carry the atlas jobs, so it must not make atlas
            // entries ready.
            if cam3.is_none() {
                self.render_corpses(view, v, &cam, &things.corpses, models, &mut objects, &mut corpse_jobs);
                self.render_world_items(view, v, &cam, &things.items, models, &mut objects, &mut corpse_jobs);
            }
        }
        if let Some((wv, fs, tm)) = vehicles {
            let vcam = match &cam3 {
                Some(c3) => pz_iso_render::models::ModelCamera::perspective(
                    &cam,
                    c3.view(),
                    c3.projection(aspect),
                ),
                None => pz_iso_render::models::ModelCamera::new(
                    &cam,
                    v.width as f32 * v.zoom,
                    v.height as f32 * v.zoom,
                ),
            };
            if let Ok(mut textures) = tm.try_borrow_mut() {
                wv.render_vehicles(
                    view,
                    p,
                    v.climate.climate.ambient,
                    &vcam,
                    &self.lighting,
                    fs,
                    &mut textures,
                    &mut objects,
                );
            }
        }
        // Port extension: the 3D view (pz-world3d) replaces the isometric
        // frame for player 0 when it is on.
        if let Some(c3) = &cam3 {
            let models: Vec<DrawCmd> = objects
                .players
                .iter()
                .chain(objects.moving.iter())
                .flat_map(|o| o.draws.iter().cloned())
                .collect();
            let scene = pz_world3d::frame::Scene {
                size,
                view_proj: c3.view_proj(aspect).0,
                sky: pz_world3d::frame::sky_colour(v.climate.climate.ambient),
                eye: c3.eye,
                faces: &faces,
                models: &models,
                screen: v.screen,
                crosshair: look,
            };
            out.extend(pz_world3d::frame::scene_frame(&scene));
            return;
        }
        // `checkNewlyOnScreenChunks`' order: x outer, y inner over the
        // player's chunk map.
        let (x0, y0, n) = v.chunk_map;
        let order: Vec<(i32, i32)> = (x0..x0 + n)
            .flat_map(|x| (y0..y0 + n).map(move |y| (x, y)))
            .collect();
        let level_on_screen =
            |wx: i32, wy: i32, z: i32| pz_iso_render::cache::level_on_screen(&cam, v.width, v.height, wx, wy, z);
        // The chunks on screen, and those around: a building's walls and
        // roof are cut by the squares next to them.
        self.world.on_screen = {
            let shown: Vec<(i32, i32)> = order
                .iter()
                .copied()
                .filter(|c| {
                    let levels = self.world.chunks.get(c).copied();
                    levels.is_some_and(|(min, max)| (min..=max).any(|z| level_on_screen(c.0, c.1, z)))
                })
                .collect();
            let around: std::collections::BTreeSet<(i32, i32)> = shown
                .into_iter()
                .flat_map(|(x, y)| (x - 1..=x + 1).flat_map(move |x| (y - 1..=y + 1).map(move |y| (x, y))))
                .collect();
            around.into_iter().filter(|c| self.world.chunks.contains_key(c)).collect()
        };
        let inputs = self.world.chunk_inputs_of(&order, level_on_screen);
        collect_object_outlines(&things.outlined, &self.world, p, &cam, &mut objects.object_outlines);
        // The world goes on top of what there is: some thousands of commands
        // that nobody copies.
        let mut cmds = std::mem::take(out);
        cmds.extend(corpse_jobs);
        let target = view.cell.snow_target;
        let winter = target > 0 && pz_lua_api::bind_world::snow::winter();
        let maps = pz_iso_render::seam::WorldDepthMaps {
            tiles: &self.depth,
            seams: self.seams.clone(),
            cutaways: self.cutaway_stencils.clone(),
        };
        let (dx, dy) = v.dir.delta();
        let len = ((dx * dx + dy * dy) as f32).sqrt().max(1.0);
        let player = CutawayPlayer {
            x: v.x,
            y: v.y,
            z: v.z,
            forward: [dx as f32 / len, dy as f32 / len],
            aiming: v.aiming,
            mouse_poi: v.mouse,
            peeking: peeked_into(view, &self.world, v),
            occlusion_bounds: Some(pz_iso_render::occlusion::grid_bounds(
                &cam,
                v.width as i32,
                v.height as i32,
            )),
        };
        let mut state = self.cutaways[p].update(&self.world, &player);
        let hiding = self.obscuring[p].update(&self.world, v.x, v.y, v.z);
        state.obscuring = self.obscuring[p].clone();
        let cv = pz_iso_render::alpha::CutawayView {
            state: &state,
            world: &self.world,
        };
        // Sample the previous sky targets before the end-of-frame sky pass.
        let (settings, world_age_hours) = surface_values();
        let perf_skybox = pz_lua_api::bind_core::shared_core().borrow().get_perf_skybox();
        let night = v.climate.climate.game_night;
        let now_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default().as_millis() as i64;
        let (water, puddles, sky) = {
            let shared = pz_lua_api::bind_puddles::shared_puddles();
            let state = shared.borrow();
            (state.water, state.state, state.sky.reflection(now_ms, settings.use_shaders, perf_skybox, night, &self.surface_textures))
        };
        let paused = pz_lua_api::bind_climate::is_game_paused();
        let realworld_seconds = pz_lua_api::bind_climate::shared_game_time()
            .try_borrow()
            .map_or(0.0, |t| t.realworld_seconds_since_last_update());
        self.splashes.advance_frame(v.tick, paused, realworld_seconds);
        let surfaces = Surfaces {
            settings,
            climate: crate::world_surfaces::surface_climate_inputs(target, winter),
            water,
            puddles,
            sky,
            world_age_hours,
            meta_grid_min_x: view.meta.min_x,
            world: &self.world,
            textures: &self.surface_textures,
            frame: self.splashes.frame,
            rain: Some(&self.splashes.rain),
            fish: Some(&self.splashes.fish),
        };
        let enable_snow = pz_lua_api::bind_sandbox::current_bool("EnableSnowOnGround").unwrap_or(true);
        let changed = self.surface_checks[p].run(&surfaces, enable_snow, now_ms);
        if changed.all || self.winter[p] != winter {
            self.caches[p].invalidate_all(dirty::REDRAW);
        } else if changed.level_zero {
            for &(wx, wy) in &order { self.caches[p].invalidate(wx, wy, 0, dirty::REDRAW); }
        }
        self.winter[p] = winter;
        for (wx, wy, z) in self.drawn[p].outdated(&state) {
            self.caches[p].invalidate(wx, wy, z, dirty::CUTAWAYS);
        }
        for (x, y, z) in hiding {
            self.caches[p].invalidate(x.div_euclid(8), y.div_euclid(8), z, dirty::OBSCURING);
        }
        let chunks = plan_chunks(&mut self.caches[p], &cam, size, &inputs, &mut cmds);
        for c in chunks.iter().filter(|c| c.dirty) {
            for &(z, _) in &c.levels {
                self.drawn[p].record(&state, (c.texture.wx, c.texture.wy, z));
            }
        }
        if let Some(models) = models {
            Self::render_mannequins(
                &self.lighting,
                &mut self.caches[p],
                &mut self.mannequin_error,
                view,
                v,
                &chunks,
                &things.mannequins,
                models,
                &mut objects,
            );
        }
        let r = ChunkRenderer::new(cam, &maps, (v.width, v.height))
            .with_cutaways(Some(cv))
            .with_render_infos(&self.infos, p)
            .with_surfaces(Some(surfaces));
        // `WeatherFxMask.initMask()` before the cell; `renderWeatherFX`
        // (`renderFxMask`) draws after it, in the world projection. The
        // mask's characters replay this frame's model draws.
        let fx_world = WorldFxMask {
            render: &self.world,
            cell: view.cell,
            regions,
        };
        let fx_chars = FxMaskCharacters {
            world: &fx_world,
            objects: &objects,
        };
        let (sx, sy, sz) = (v.x.floor() as i32, v.y.floor() as i32, v.z.floor() as i32);
        let building = self
            .world
            .squares
            .get(&(sx, sy, sz))
            .and_then(|sq| sq.cut.building);
        let mask = &mut self.fx_masks[p];
        mask.init_mask(
            &fx_chars,
            FxMaskPlayer {
                square: view.cell.get_grid_square(sx, sy, sz).map(|_| [sx, sy, sz]),
                building,
                z: v.z,
                master_region: master_region(view.cell, regions, sx, sy, sz),
            },
            weather_fx.is_some(),
        );
        self.fx_mask_to_draw[p] = mask.has_mask_to_draw;
        let fx_sprites = self
            .fx_sprites
            .clone()
            .unwrap_or_default()
            .with_depth_maps(&maps);
        let (render_precipitation, fog_quality) = {
            let core = pz_lua_api::bind_core::shared_core();
            let core = core.borrow();
            (core.get_option_render_precipitation(), core.performance.fog_quality)
        };
        let fx_view = WeatherFxView {
            render_precipitation,
            fog_quality,
            right_click_off_x: v.right_click_pan.0,
            right_click_off_y: v.right_click_pan.1,
            ..WeatherFxView::new(cam.off_x as f32, cam.off_y as f32, v.width as i32, v.height as i32, v.zoom)
        };
        let fx_frame = FxMaskFrame {
            cam_character_z: v.z,
            ..Default::default()
        };
        let mut late = |out: &mut Vec<DrawCmd>| {
            if v.player == 0 {
                crate::world_extras::draw_ghosts(&cam, out);
            }
            let iso_markers = pz_lua_api::hud::iso_markers::snapshot();
            if !iso_markers.is_empty() {
                let mut markers = pz_iso_render::markers::MarkersFrame {
                    iso_markers: iso_markers
                        .into_iter()
                        .map(|m| pz_iso_render::markers::IsoMarker {
                            x: m.x,
                            y: m.y,
                            z: m.z,
                            z_layer: m.z_layer,
                            rgba: m.rgba,
                            active: m.active,
                            circle_size: m.circle_size,
                            textures: m.textures,
                            item_model: None,
                        })
                        .collect(),
                    player_z: Some(v.z),
                    white: pz_render::get_shared_texture("media/white.png"),
                    ..Default::default()
                };
                let mut levels: Vec<i32> = markers.iso_markers.iter().map(|m| m.z_layer).collect();
                levels.sort_unstable();
                levels.dedup();
                for z in levels {
                    markers.render_iso_markers(&r, z, out);
                }
                if !markers.lines.is_empty() {
                    pz_iso_render::area_highlights::render_lines(&cam, &markers.lines, out);
                }
            }
            let Some(fx) = weather_fx else { return };
            let Ok(mut fx) = fx.try_borrow_mut() else { return };
            render_weather_fx(&mut fx, mask, &fx_chars, &fx_sprites, &fx_view, &fx_frame, out);
        };
        self.extras.drain_vispoly(&mut self.pending);
        let mut extras = self.extras.build_frame(
            view,
            &cam,
            v,
            &self.lighting,
            &order,
            designation_registry,
        );
        let cmds = world_frame_for_player_extras(
            &r,
            size,
            v.split_view,
            &chunks,
            &objects,
            self.drop_shadow.clone(),
            &mut extras,
            v.screen,
            cmds,
            &mut late,
        );
        *out = cmds;
        let effects = pz_lua_api::bind_puddles::shared_puddles();
        let draw = effects.borrow_mut().sky.render(now_ms, v.multiplier, settings.use_shaders, perf_skybox);
        out.extend(draw);
    }
}

/// The floor blood tiles by name.
struct GroundTextures(std::collections::HashMap<String, Texture>);

/// `FBORenderObjectOutline`: collects highlighted non-character sprite objects
/// of `squares` into `out` and runs `IsoObject.renderlast` cleanup
/// on their outline flags.
pub(crate) fn collect_object_outlines(
    squares: &[pz_world::SquareRef],
    world: &RenderWorld,
    player: usize,
    cam: &Camera,
    out: &mut Vec<pz_iso_render::object_outline::ObjectOutline>,
) {
    let render_hl = pz_lua_api::bind_character_sim::outline::RENDER_CONTAINER_HIGHLIGHT;
    let blink_alpha = pz_lua_api::bind_core::shared_core()
        .try_borrow()
        .map_or(1.0, |c| c.blink_alpha);
    let mut once = Vec::new();
    for cell_sq in squares.iter().filter_map(|s| s.try_borrow().ok()) {
        let Some(rsq) = world.squares.get(&(cell_sq.x, cell_sq.y, cell_sq.z)) else { continue };
        for ro in &rsq.objects {
            if ro.alpha <= 0.0
                || matches!(ro.kind, pz_iso_render::world::ObjectKind::Fire)
                || pz_iso_render::cell::render_layer(rsq, ro)
                    == pz_iso_render::cell::Layer::None
            {
                continue;
            }
            let Some(slot) = cell_sq.objects.iter().find(|s| {
                s.ref_handle().try_borrow().is_ok_and(|o| o.id == ro.id)
            }) else {
                continue;
            };
            let handle = slot.ref_handle();
            let Ok(obj) = handle.try_borrow() else {
                continue;
            };
            let Some(shown) = obj.outline.shown(player, render_hl) else { continue };
            if obj.outline.painted_once != 0 {
                once.push(handle.clone());
            }
            if obj.sprite_model_name.is_some() {
                continue;
            }
            let mut textures = Vec::new();
            if let Some(tex) = ro.sprite.as_ref().and_then(|s| s.texture.clone()) {
                textures.push(tex);
            }
            if obj.outline.is_attached(player) {
                if let Some(tex) = ro.overlay.as_ref().and_then(|ov| ov.sprite.texture.clone()) {
                    textures.push(tex);
                }
                for att in &ro.attached {
                    if let Some(tex) = att.sprite.texture.clone() {
                        textures.push(tex);
                    }
                }
            }
            if !textures.is_empty() {
                let color = pz_iso_render::object_outline::outline_color(
                    shown,
                    obj.outline.is_blink(player).then_some(blink_alpha),
                );
                out.push(pz_iso_render::object_outline::ObjectOutline::sprites(
                    &textures,
                    cam,
                    [rsq.x as f32, rsq.y as f32, rsq.z as f32],
                    [ro.offset_x, ro.offset_y],
                    ro.render_y_offset,
                    color,
                ));
            }
            // A static object keeps its outline: only
            // `IsoMovingObject.renderlast` clears one (`IsoObject`
            // inherits the empty `GameEntity.renderlast`), and
            // `FBORenderObjectOutline` keeps the object registered
            // until Lua unsets it.
        }
    }
    // `setHighlightRenderOnce`: seen, so gone.
    for object in once {
        if let Ok(mut object) = object.try_borrow_mut() {
            let outline = &mut object.outline;
            if outline.painted_once & (1 << player) != 0 {
                outline.set_painted(Some(player), false, false);
            }
        }
    }
}

impl SurfaceTextures for GroundTextures {
    fn texture(&self, name: &str) -> Option<Texture> {
        self.0.get(name).cloned()
    }
}

/// Snapshot the same Core options the native water, puddle and floor-blood
/// passes read. A borrowed owner draws no blood this frame.
fn surface_values() -> (SurfaceSettings, f32) {
    let settings = pz_lua_api::bind_core::shared_core().try_borrow().map_or_else(
        |_| SurfaceSettings { blood_decals: 0, ..Default::default() },
        |core| SurfaceSettings {
            water_quality: core.performance.water_quality,
            puddles_quality: core.performance.puddles_quality,
            perf_puddles: core.get_perf_puddles(),
            blood_decals: core.get_option_blood_decals(),
            lock_fps: core.performance.lock_fps,
            use_shaders: core.get_use_shaders(),
        },
    );
    let age = pz_lua_api::bind_climate::shared_game_time()
        .try_borrow()
        .map_or(0.0, |t| t.world_age_hours() as f32);
    (settings, age)
}

/// `IsoPlayer.getTorchStrength()` from primary/secondary hand active light items.
fn player_torch_strength(chr: &LuaGameCharacter) -> f32 {
    if !chr.is_player() {
        return 0.0;
    }
    [chr.items.primary_hand_item(), chr.items.secondary_hand_item()]
        .into_iter()
        .flatten()
        .find(|i| i.borrow().is_emitting_light())
        .map_or(0.0, |i| i.borrow().get_light_strength())
}

/// Build `LightingJNI.updatePlayer` inputs (`PlayerInput` + `VisionConeInput`)
/// from the live `IsoPlayer` at `player_index`, falling back to `default_player`
/// when no player is bound or borrowed.
fn player_lighting_inputs(
    player_index: usize,
    view: &WorldView<'_>,
    v: &RenderView,
) -> (PlayerInput, VisionConeInput) {
    let dir = IsoDirection::ALL[v.dir as usize];
    let mut player = default_player(v.x, v.y, v.z, dir);
    let in_room = view
        .cell
        .get_grid_square(v.x.floor() as i32, v.y.floor() as i32, v.z.floor() as i32)
        .is_some_and(|sq| sq.borrow().room_id != -1);
    let mut cone = VisionConeInput {
        in_room,
        worn_items_vision_multiplier: 1.0,
        ..Default::default()
    };
    let Some(p_ref) = pz_lua_api::bind_players::player(player_index) else {
        return (player, cone);
    };
    let Ok(chr) = p_ref.try_borrow() else {
        return (player, cone);
    };

    let sm = pz_lua_api::bind_registry::shared_script_manager();
    let chars = pz_lua_api::bind_characters::shared_characters();
    let chars = chars.borrow();

    let (fatigue, fatigue_at_max) = chars
        .sim
        .character_stats
        .field("FATIGUE")
        .map(|s| (chr.stats.get(&s), chr.stats.is_at_maximum(&s)))
        .unwrap_or((0.0, false));
    let intoxication = chars
        .sim
        .character_stats
        .field("INTOXICATION")
        .map(|s| chr.stats.get(&s))
        .unwrap_or(0.0);
    let drunk_level = chr.moodles.moodle_level_of(&sm, "DRUNK").unwrap_or(0);
    let panic_level = chr.moodles.moodle_level_of(&sm, "PANIC").unwrap_or(0);

    let short_sighted = chr.has_trait(&sm, "SHORT_SIGHTED").unwrap_or(false);
    let eagle_eyed = chr.has_trait(&sm, "EAGLE_EYED").unwrap_or(false);
    let night_vision = chr.has_trait(&sm, "NIGHT_VISION").unwrap_or(false);
    let deaf = chr.has_trait(&sm, "DEAF").unwrap_or(false);
    let keen_hearing = chr.has_trait(&sm, "KEEN_HEARING").unwrap_or(false);
    let hard_of_hearing = chr.has_trait(&sm, "HARD_OF_HEARING").unwrap_or(false);

    let hearing_mult = chr.worn_items_hearing_multiplier();
    let vision_mult = chr.worn_items_vision_multiplier();
    let (fx, fy) = (chr.vars.forward_x, chr.vars.forward_y);
    let flen = fx.hypot(fy);
    if flen > 1e-4 {
        player.look_x = fx / flen;
        player.look_y = fy / flen;
    }
    player.short_sighted = short_sighted;
    player.effective_fatigue = effective_fatigue(fatigue);
    player.detection_range = detection_range(
        deaf,
        keen_hearing,
        hard_of_hearing,
        hearing_mult,
        fatigue,
        intoxication,
    );

    cone.fatigue = fatigue;
    cone.fatigue_at_max = fatigue_at_max;
    cone.drunk_level = drunk_level;
    cone.intoxication = intoxication;
    cone.panic_level = panic_level;
    cone.eagle_eyed = eagle_eyed;
    cone.night_vision = night_vision;
    cone.worn_items_vision_multiplier = vision_mult;

    // Check if the player is currently seated in a vehicle with headlights on.
    if let Some(vid) = chr.path.vehicle {
        cone.in_vehicle = true;
        if let Some(veh) = pz_vehicles::manager::cell_vehicles()
            .into_iter()
            .find(|v| v.id() == vid)
        {
            cone.headlights = veh.headlights_on();
        }
    }

    (player, cone)
}

/// Active emitting hand flashlights/torches for all local players.
fn player_hand_torches() -> Vec<TorchInfo> {
    let mut out = Vec::new();
    let num = pz_lua_api::bind_players::num_players().max(0) as usize;
    for pi in 0..num.min(MAX_PLAYERS) {
        let Some(p_ref) = pz_lua_api::bind_players::player(pi) else {
            continue;
        };
        let Ok(chr) = p_ref.try_borrow() else {
            continue;
        };
        let (fx, fy) = (chr.vars.forward_x, chr.vars.forward_y);
        let flen = fx.hypot(fy);
        let (ax, ay) = if flen > 1e-4 {
            (fx / flen, fy / flen)
        } else {
            (0.0, 1.0)
        };
        let mut slot = 0i32;
        for hand in [chr.items.primary_hand_item(), chr.items.secondary_hand_item()]
            .into_iter()
            .flatten()
        {
            let Ok(item) = hand.try_borrow() else {
                continue;
            };
            if !item.is_emitting_light() {
                continue;
            }
            let dist = item.get_light_distance() as f32;
            let strength = item.get_light_strength();
            if dist <= 0.0 || strength <= 0.0 {
                continue;
            }
            out.push(TorchInfo {
                id: player_torch_id(pi as i32, slot),
                x: chr.vars.x,
                y: chr.vars.y,
                z: chr.vars.z,
                r: 1.0,
                g: 1.0,
                b: 1.0,
                angle_x: ax,
                angle_y: ay,
                dist,
                strength,
                cone: item.is_torch_cone(),
                dot: item.get_torch_dot(),
                focusing: 0,
            });
            slot += 1;
        }
    }
    out
}

/// `WorldHooks` forwarding active vehicle headlights and local players'
/// equipped flashlights/torches into `LightingJNI.checkLights`.
struct VehicleTorchesHooks;

impl pz_world::SquareHooks for VehicleTorchesHooks {}

impl pz_world_render::WorldHooks for VehicleTorchesHooks {
    fn torches(&self) -> Vec<TorchInfo> {
        let mut torches = crate::world_vehicles::cell_torches();
        torches.extend(player_hand_torches());
        torches
    }
}

#[cfg(test)]
mod player_lighting_tests {
    use super::*;
    use pz_characters::CharacterKind;
    use pz_inventory::item::InventoryItem;
    use pz_inventory::template::{ItemClass, ItemTemplate};
    use pz_lua_api::bind_character_sim::LuaGameCharacter;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[test]
    fn active_hand_torch_emits_torch_info_and_strength() {
        pz_lua_api::bind_players::reset();
        let sm = pz_lua_api::bind_registry::shared_script_manager();
        let mut chr = LuaGameCharacter::new(&sm, CharacterKind::Player);
        chr.set_x(12.5);
        chr.set_y(34.5);
        chr.set_z(0.0);
        chr.vars.forward_x = 1.0;
        chr.vars.forward_y = 0.0;

        let mut tpl = ItemTemplate::new(ItemClass::Normal, "Base", "Torch");
        tpl.light_distance = 12;
        tpl.light_strength = 0.85;
        tpl.torch_cone = true;
        tpl.torch_dot = 0.7;
        let mut item = InventoryItem::create(Rc::new(tpl), 1);
        item.activated = true;
        let item_ref = Rc::new(RefCell::new(item));
        chr.items.inventory.borrow_mut().items.push(item_ref.clone());
        chr.items.primary_hand_item = Some(item_ref.borrow().id);

        assert!((player_torch_strength(&chr) - 0.85).abs() < 1e-5);

        let chr_ref = Rc::new(RefCell::new(chr));
        pz_lua_api::bind_players::set_player(0, Some(chr_ref));
        let torches = player_hand_torches();
        assert_eq!(torches.len(), 1);
        assert_eq!(torches[0].id, player_torch_id(0, 0));
        assert!((torches[0].dist - 12.0).abs() < 1e-5);
        assert!((torches[0].strength - 0.85).abs() < 1e-5);
        assert!(torches[0].cone);
        assert!((torches[0].angle_x - 1.0).abs() < 1e-5);
        pz_lua_api::bind_players::reset();
    }
}

/// The world renderer of a map just loaded.
fn new_renderer(
    game_dir: &std::path::Path,
    fs: &mut GameFs,
    tm: &std::cell::RefCell<TextureManager>,
) -> HostResult<WorldRender> {
    let mut textures = tm
        .try_borrow_mut()
        .map_err(|_| RuntimeHostError::Borrowed("actual render texture manager"))?;
    let mut fresh = WorldRender::new(game_dir, fs, &mut textures);
    drop(textures);
    pz_lua_api::bind_world::try_with_world(|world| {
        let meta = world
            .meta_grid
            .as_ref()
            .ok_or(RuntimeHostError::Unsupported {
                operation: "actual render meta grid",
                kind: None,
            })?;
        fresh.world.set_buildings(meta);
        Ok(())
    })?;
    // Tests follow the light frame by frame.
    if !cfg!(test) {
        fresh.lighting.run_in_thread();
    }
    Ok(fresh)
}

impl IsoWorld {
    /// Has the world renderer ready before the first frame, so that its
    /// tables are read behind the loading screen.
    pub fn prepare_renderer(&self, fs: &mut GameFs, tm: &std::cell::RefCell<TextureManager>) -> HostResult<()> {
        let mut render = self
            .render
            .try_borrow_mut()
            .map_err(|_| RuntimeHostError::Borrowed("actual world renderer"))?;
        if render.is_none() {
            *render = Some(new_renderer(&self.game_dir, fs, tm)?);
        }
        Ok(())
    }

    /// `IsoWorld.render()` for `view.player` (the camera character is
    /// `IsoPlayer.players[view.player]`), appended to `out`.
    pub fn render(
        &mut self,
        view: &mut RenderView,
        fs: &mut GameFs,
        tm: &std::rc::Rc<std::cell::RefCell<TextureManager>>,
        out: &mut Vec<DrawCmd>,
    ) -> HostResult<()> {
        // TODO(port): `drawWorld`; `sceneCullZombies`/`sceneCullAnimals`,
        // `WeatherFxMask.initMask`, `DeadBodyAtlas`/`WorldItemAtlas.render`.
        // Each local player's chunk map for the lighting's cell lights
        // (`chunkMap[n].ignore` or no player: none).
        let maps: [Option<(i32, i32, i32)>; MAX_PLAYERS] = std::array::from_fn(|n| {
            let s = self.streamer.as_ref().filter(|s| n < s.num_players())?;
            let m = s.chunk_map(n);
            (!m.ignore && pz_lua_api::bind_players::player(n).is_some())
                .then(|| (m.world_x - s.width / 2, m.world_y - s.width / 2, s.width))
        });
        let num_players = pz_lua_api::bind_players::num_players();
        let IsoWorld {
            render,
            render_chunks,
            states_runtime,
            render_effects,
            sprites,
            game_dir,
            regions,
            models,
            zombies,
            horde,
            vehicles_runtime,
            meta_world,
            ..
        } = self;
        let designation_registry = meta_world.designation_zones.live_slot().cloned();
        let regions_owner = regions.as_ref().ok_or(RuntimeHostError::Unsupported {
            operation: "actual render regions owner",
            kind: None,
        })?;
        let regions_guard = regions_owner
            .try_borrow()
            .map_err(|_| RuntimeHostError::Borrowed("actual render regions"))?;
        let regions = &*regions_guard;
        let sprites = sprites.as_ref().ok_or(RuntimeHostError::Unsupported {
            operation: "actual render sprite owner",
            kind: None,
        })?;
        let mut render = render
            .try_borrow_mut()
            .map_err(|_| RuntimeHostError::Borrowed("actual world renderer"))?;
        if render.is_none() {
            *render = Some(new_renderer(game_dir, fs, tm)?);
        }
        let r = render.as_mut().ok_or(RuntimeHostError::InvalidHostState(
            "initialized world renderer",
        ))?;
        pz_lua_api::bind_world::try_with_world(|w| {
            let meta = w.meta_grid.as_ref().ok_or(RuntimeHostError::Unsupported {
                operation: "actual render meta grid",
                kind: None,
            })?;
            let cell = w.cell.as_ref().ok_or(RuntimeHostError::Unsupported {
                operation: "actual render cell",
                kind: None,
            })?;
            let sprites = sprites
                .try_borrow()
                .map_err(|_| RuntimeHostError::Borrowed("actual render sprite manager"))?;
            let wv = WorldView {
                cell,
                meta,
                sprites: &sprites,
            };
            {
                let mut textures = tm
                    .try_borrow_mut()
                    .map_err(|_| RuntimeHostError::Borrowed("actual render texture manager"))?;
                r.sync_chunks(&wv, render_chunks, fs, &mut textures)?;
                let mut invalidation = r.invalidation(sprites.tables.flag.water, num_players);
                for pos in w.geometry.take_render_changes() {
                    invalidation.object_geometry_changed(pos);
                }
                drop(invalidation);
                for (wx, wy, z, flags) in
                    pz_lua_api::bind_fbo_anim_debug::take_render_chunk_invalidations()
                {
                    for cache in r.caches.iter_mut().take(num_players.clamp(0, 4) as usize) {
                        cache.invalidate(wx, wy, z, flags);
                    }
                }
                r.apply_pending(&wv, regions, fs, &mut textures)?;
                {
                    let re = render_effects
                        .try_borrow()
                        .map_err(|_| RuntimeHostError::Borrowed("actual render effects"))?;
                    r.update_door_hits(states_runtime, &re, cell)?;
                }
                r.init_fx_sprites(&wv, fs, &mut textures);
            }
            // Character resources may lazily load hair or equipped-item
            // file textures. Release the shared texture owner first.
            for (n, m) in maps.iter().enumerate() {
                r.lighting.set_chunk_map(n as i32, *m);
            }
            r.lighting.lighting_fps = pz_lua_api::bind_core::shared_core()
                .try_borrow()
                .map_or(r.lighting.lighting_fps, |c| c.performance.lighting_fps);
            r.lighting.begin_frame();
            // `currentCell.render()`.
            if view.player == 0 {
                r.update_view3d(view.dir.delta());
            }
            let weather_fx = w.weather_fx.clone();
            r.render_player_inner(
                &wv,
                view,
                models.as_mut(),
                zombies,
                horde,
                vehicles_runtime.as_ref().map(|v| (v, &*fs, tm)),
                regions,
                weather_fx.as_deref(),
                designation_registry.as_ref(),
                out,
            );
            let playing = maps.iter().enumerate().filter(|(_, m)| m.is_some());
            r.lighting.end_frame(playing.fold(0, |mask, (n, _)| mask | 1 << n));
            check_changed_buildings(&mut r.lighting, &mut r.caches, &mut r.pending, num_players);
            Ok(())
        })?;
        // `renderlast()` of each character the frame drew: an outline
        // highlight not set during this UI frame ends with the frame, and
        // each drawn player's chat element queues its world-anchored lines.
        {
            if let Some(r) = render.as_ref() {
                use pz_lua_api::bind_character_sim::outline::{ui_frame_times, RENDER_CONTAINER_HIGHLIGHT};
                let now = ui_frame_times();
                let p = view.player;
                let cam = Camera::player(
                    view.x,
                    view.y,
                    view.z,
                    view.width as i32,
                    view.height as i32,
                    view.zoom,
                );
                for (n, drawn) in r.drawn_players.iter().enumerate() {
                    let player = pz_lua_api::bind_players::player(n).filter(|_| *drawn);
                    if let Some(player) = player {
                        let coords = if let Ok(mut c) = player.try_borrow_mut() {
                            c.outline.render_last(p, RENDER_CONTAINER_HIGHLIGHT, now);
                            let sx = (pz_render::iso::x_to_screen(c.vars.x, c.vars.y)
                                - cam.off_x as f32)
                                / cam.zoom;
                            let sy = (pz_render::iso::y_to_screen(c.vars.x, c.vars.y, c.vars.z, 0)
                                - cam.off_y as f32
                                - 140.0)
                                / cam.zoom;
                            Some((sx as i32, sy as i32))
                        } else {
                            None
                        };
                        if let Some((sx, sy)) = coords {
                            pz_lua_api::chat::characters::render_last(&player, sx, sy, false, n == p);
                        }
                    }
                }
                for &i in &r.drawn_zombies {
                    if let Some(z) = zombies.get_mut(i) {
                        z.outline.render_last(p, RENDER_CONTAINER_HIGHLIGHT, now);
                    }
                }
            }
        }
        // TODO(port): `Gizmos.render`, `DrawIsoCursorHelper`, the
        // pathfinding/sound/vocals debug renders, `LineDrawer.render`.
        Ok(())
    }

    /// Consumes the valid `(x, y, z)` tile selected for
    /// `RenderOpaqueObjectsInWorld` during the last [`Self::render`] call.
    pub fn take_opaque_event_square(&self) -> Option<(i32, i32, i32)> {
        self.render
            .try_borrow_mut()
            .ok()?
            .as_mut()?
            .extras
            .pending_opaque_square
            .take()
    }
}
