//! `zombie.gameStates.IngameState`: the game itself. `update` is
//! `updateInternal` (the quit save, `IsoWorld.update`, `UpdateStuff`,
//! `onTick`), `render` is `renderInternal` (`renderframe` per player, then
//! `renderframetext` and `renderframeui`).

use crate::iso_world::IsoWorld;
use crate::game_state::{state, GameState, StateAction, StateCx, StateRef};
use crate::iso_world::{opt_bool, opt_f64, opt_int, sandbox};
use crate::sim::FrameSim;
use crate::world_render::RenderView;
use pz_characters::character::player::PlayerRenderInputs;
use pz_iso_render::frame::PlayerView;
use pz_kahlua::Value;
use pz_lua_api::LuaManager;
use pz_render::{DrawList, Rgba, ScreenParams, ScreenTimer};
use pz_world_render::{ClimateInput, ClimateSettings, PlayerRenderInput, SharedCameraFrame};

/// `IsoPlayer.MAX`.
const MAX_PLAYERS: usize = 4;

/// `zombie.gameStates.IngameState`.
#[derive(Default)]
pub struct IngameState {
    /// `loading` (static).
    pub loading: bool,
    /// `numberTicks`: frames updated, the `OnTick` argument.
    pub number_ticks: u64,
    /// `tickCount`.
    pub tick_count: u64,
    /// `saveDelay`.
    pub save_delay: f32,
    /// `paused` (a server with nobody on it).
    pub paused: bool,
    /// `redirectState`.
    redirect: Option<StateRef>,
    /// `RenderSettings.PlayerRenderSettings`' player inputs, per slot.
    render_inputs: [PlayerRenderInputs; MAX_PLAYERS],
    /// `WeatherShader`'s timer uniforms (one per session).
    screen_timer: ScreenTimer,
    /// `IsoCamera.cameras` as the HUD reads them.
    cameras: SharedCameraFrame,
    /// `PlayerCamera.rightClickX/Y`: per-player aiming / right-click pan.
    right_click_pan: [(f32, f32); MAX_PLAYERS],
    /// When each pan last moved: it eases by time, not by frames drawn.
    pan_updated_at: [Option<std::time::Instant>; MAX_PLAYERS],
    ui: KeptUi,
}

/// The interface as it was last drawn. It has a rate of its own (the option
/// `uiRenderFPS`): the frames in between show it again, without asking every
/// window how it is.
#[derive(Default)]
struct KeptUi {
    cmds: Vec<pz_render::DrawCmd>,
    /// When it was drawn and when the last frame was, in milliseconds.
    drawn_at: i64,
    frame_at: i64,
    size: (i32, i32),
}

/// How often the interface is drawn while the processor does not keep up.
const BUSY_UI_FPS: i32 = 30;

impl KeptUi {
    /// A new frame at `now`, on a window of `size`. Whether the interface is
    /// to be drawn, and whether the next frame may show it again.
    fn frame(&mut self, now: i64, fps: i32, size: (i32, i32), pressed: bool) -> (bool, bool) {
        let nearly = 900 / i64::from(fps.max(1));
        let often = (0..nearly).contains(&(now - self.frame_at));
        self.frame_at = now;
        let kept = often && !pressed && !self.cmds.is_empty() && self.size == size && (0..nearly).contains(&(now - self.drawn_at));
        if !kept {
            (self.drawn_at, self.size) = (now, size);
        }
        (!kept, often)
    }
}

/// `SoundManager.instance.setMusicState(name)`.
fn set_music_state(name: &str) {
    pz_lua_api::bind_audio::sound_system()
        .borrow_mut()
        .with(|m, _| m.set_music_state(name));
}

/// `LuaManager.call(name, null)`: the global function `name`, if there is
/// one, with its error logged.
fn call_global(lua: &mut LuaManager, name: &str) {
    let f = lua.thread.globals().get_str(name);
    if matches!(f, Value::Nil) {
        return;
    }
    if let Err((e, tr)) = lua.thread.pcall(&f, &[]) {
        eprintln!("{name}: {e:?}\n{tr}");
    }
}

/// Per-frame split-screen slot geometry (`MultiTextureFBO2.render` and
/// `IsoCamera.getScreenLeft/Top/Width/Height`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SplitLayout {
    pub num_players: u32,
    pub highest_active: Option<usize>,
    pub screen: (u32, u32),
}

impl SplitLayout {
    pub(crate) fn compute(
        active: [bool; MAX_PLAYERS],
        num_players_hint: usize,
        screen_w: u32,
        screen_h: u32,
    ) -> Self {
        let highest_active = active.iter().rposition(|&a| a);
        let num_players = num_players_hint
            .max(highest_active.map_or(1, |h| h + 1))
            .clamp(1, MAX_PLAYERS) as u32;
        Self {
            num_players,
            highest_active,
            screen: (screen_w.max(1), screen_h.max(1)),
        }
    }

    /// `PlayerView` for slot `n` when in split screen (`num_players > 1`);
    /// `None` for single player.
    pub(crate) fn player_view(&self, n: usize) -> Option<PlayerView> {
        (self.num_players > 1).then_some(PlayerView {
            player: n as u32,
            num_players: self.num_players,
            screen: self.screen,
        })
    }

    /// `IsoCamera.getScreenLeft/Top/Width/Height(n)` for slot `n`.
    pub(crate) fn screen_rect(&self, n: usize) -> [u32; 4] {
        PlayerView {
            player: n as u32,
            num_players: self.num_players,
            screen: self.screen,
        }
        .screen_rect()
    }

    /// `MultiTextureFBO2.render`: empty slots up to the highest active player
    /// index are covered with a black rectangle.
    pub(crate) fn is_empty_slot_to_fill(&self, n: usize, active: bool) -> bool {
        !active && self.highest_active.is_some_and(|highest| n <= highest)
    }
}

/// Populate `WeatherShader` (`screen.wgsl`) viewport parameters from the
/// effective split-screen layout rectangle.
///
/// `screen_rect` is top-down (`[left, top, view_w, view_h]`), whereas
/// `screen.wgsl` evaluates `frag.y` bottom-up (`g.flip - in.pos.y`), so
/// `offscreen_top` must be the bottom-up GL origin `screen_h - top - view_h`.
/// Dimensions are derived directly from `view_w * zoom` / `view_h * zoom`
/// so split views stay scaled to their actual viewport regardless of
/// `Core.num_players` timing.
pub(crate) fn apply_split_screen_params(
    params: &mut ScreenParams,
    screen_rect: [u32; 4],
    screen_h: u32,
    zoom: f32,
    tile_scale: i32,
) {
    let [left, top, view_w, view_h] = screen_rect;
    params.offscreen_left = left as f32;
    params.offscreen_top = screen_h.saturating_sub(top.saturating_add(view_h)) as f32;
    params.offscreen_width = view_w as f32 * zoom;
    params.offscreen_height = view_h as f32 * zoom;
    params.zoom = zoom;
    params.tile_width = if tile_scale == 2 { 64.0 } else { 32.0 };
}

/// `IsoPlayer.players[n]`.
fn player(n: usize) -> Option<pz_lua_api::bind_character_sim::LuaGameCharacterRef> {
    pz_lua_api::bind_players::player(n)
}

/// Rebuilding Lua can retire shared hosts before a later step fails.
/// Record that failure so the state machine cannot enter the old menu.
pub(crate) fn rebuild_main_menu_with(
    cx: &mut StateCx<'_>,
    rebuild: impl FnOnce(&mut LuaManager, &crate::game_window::Launch) -> Result<(), String>,
) {
    if let Err(error) = rebuild(cx.lua, cx.launch) {
        crate::failure::record_first(cx.error, (format!("Unable to rebuild main menu: {error}")).into());
    }
}

/// The right button is held and it did not go down on a window, nor is the
/// mouse on the inventory's.
fn right_held_over_the_world() -> bool {
    pz_lua_api::bind_input::mouse_is_right_delay() && !pz_ui::UIManager::is_mouse_over_inventory()
}

impl IngameState {
    /// `PlayerCamera.update` right-click / aiming look-ahead pan for slot `n`:
    /// pans toward the mouse cursor when player 0 is aiming (or holding RMB)
    /// with `panCameraWhileAiming` enabled, but for the clicks
    /// some window took, and eases back to `(0, 0)` otherwise.
    #[allow(clippy::too_many_arguments)]
    fn update_right_click_pan(
        &mut self,
        n: usize,
        aiming: bool,
        pan_while_aiming: bool,
        width: u32,
        height: u32,
        zoom: f32,
        frames: f32,
    ) -> (f32, f32) {
        let (target_x, target_y) = if n == 0 && pan_while_aiming {
            let (mx, my) = pz_input::with_input(|i| (i.cursor_x as f32, i.cursor_y as f32));
            // Not for a right click on a window: that one is the menu's.
            if aiming || right_held_over_the_world() {
                let hw = (width as f32 * 0.5).max(1.0);
                let hh = (height as f32 * 0.5).max(1.0);
                let dx = ((mx - hw) / hw).clamp(-1.0, 1.0);
                let dy = ((my - hh) / hh).clamp(-1.0, 1.0);
                (dx * hw * 0.5 * zoom, dy * hh * 0.5 * zoom)
            } else {
                (0.0, 0.0)
            }
        } else {
            (0.0, 0.0)
        };
        let (cur_x, cur_y) = &mut self.right_click_pan[n];
        // 15% of the way every sixtieth of a second, whatever the frame rate.
        let alpha = 1.0 - 0.85f32.powf(frames.clamp(0.0, 60.0));
        *cur_x += (target_x - *cur_x) * alpha;
        *cur_y += (target_y - *cur_y) * alpha;
        if cur_x.abs() < 0.05 && target_x == 0.0 {
            *cur_x = 0.0;
        }
        if cur_y.abs() < 0.05 && target_y == 0.0 {
            *cur_y = 0.0;
        }
        (*cur_x, *cur_y)
    }

    /// `UpdateStuff()`.
    fn update_stuff(&mut self, cx: &mut StateCx<'_>) {
        let gt = pz_lua_api::bind_climate::shared_game_time();
        {
            let ctx = pz_lua_api::bind_climate::LuaClimateContext::new();
            let mut g = gt.borrow_mut();
            self.save_delay += g.get_multiplier(&ctx);
            if self.save_delay / 60.0 > 30.0 {
                self.save_delay = 0.0;
            }
            g.last_last_time_of_day = g.last_time_of_day;
            g.last_time_of_day = g.time_of_day;
        }
        // `GameTime.getInstance().update(IsoPlayer.allPlayersAsleep() &&
        // UIManager.getFadeAlpha() == 1)`, then `ClimateManager.update`.
        let sleep_ff = pz_lua_api::bind_players::all_players_asleep()
            && pz_ui::with_ui(|ui| ui.fade_alpha >= 1.0);
        pz_lua_api::bind_climate::set_all_players_asleep(sleep_ff);
        pz_lua_api::bind_climate::update_game_time(&mut cx.lua.thread);
        let snow = pz_lua_api::bind_climate::take_snow_effects();
        if let Some(w) = &cx.world { w.apply_snow_effects(snow); }
        let sim = FrameSim::capture();
        let (hearing, fire_spread, decaying_corpse_health_impact, zombie_health_impact) =
            match sandbox(cx.lua) {
                Some(sb) => {
                    let sb = sb.borrow();
                    (
                        opt_int(&sb, "ZombieLore.Hearing"),
                        opt_bool(&sb, "FireSpread"),
                        opt_int(&sb, "DecayingCorpseHealthImpact"),
                        opt_bool(&sb, "ZombieHealthImpact"),
                    )
                }
                None => (2, true, 3, false),
            };
        let raining = gt.borrow().climate.is_raining();
        let tutorial = pz_lua_api::bind_core::shared_core().borrow().tutorial;
        if !self.paused {
            // TODO(port): `ScriptManager.instance.update()`.
            if let Some(w) = cx.world.as_mut() {
                w.update_world_sounds(hearing);
                // `UpdateStuff` wraps `IsoFireManager.Update` in its own
                // `catch (Exception)`: an `Err` is logged (`update_fire`
                // does) and the frame goes on.
                let _ = w.update_fire(
                    cx.lua,
                    &sim,
                    pz_world::fire::FireSettings {
                        fire_spread,
                        raining,
                        tutorial,
                    },
                );
                w.update_hearths(&sim);
                // TODO(port): `RainManager.Update`, `Meta.instance.update`,
                w.update_meta(&sim);
                // TODO(port): `RainManager.Update`,
                // `VirtualZombieManager.instance.update`.
                // `MapCollisionData.updateMain` +
                // `ZombiePopulationManager.updateMain`, then
                // `PathfindNative.checkUseNativeCode` (the Java pathfinder:
                // `PolygonalMap2.instance.updateMain()`), in one
                // `try { .. } catch (Throwable)`: a population `Err` (logged)
                // skips the pathfinder's pass, `LootRespawn` and the rest go on.
                if w.update_population(&sim).is_ok() {
                    w.update_pathfinding();
                }
                w.update_flies_sound(
                    &sim,
                    decaying_corpse_health_impact,
                    zombie_health_impact,
                );
            }
            pz_lua_api::loot_respawn::update_from_sandbox(&mut cx.lua.thread);
            // TODO(port): the vehicle sound `Manager`, `AnimEventEmulator`,
            // `BodyDamageSync`, `VirtualVehicleManager.update`,
            // `LoopedRangedWeaponSounds`, `CorpseFlies`.
            pz_lua_api::item_sound::update();
            // `WorldMapVisited.update()`: its getInstance NPE (no meta grid)
            // propagates out of the update like the original's.
            if let Err(fault) = pz_lua_api::worldmap::visited::update() {
                crate::failure::play_on(cx.error, "WorldMapVisited.update", format!("{fault}").into());
            }
        }
        pz_lua_api::bind_search_mode::update(pz_lua_api::bind_climate::game_time_delta());
        // `RenderSettings.getInstance().update()`: the settings are
        // computed where the frame renders (`renderframe`).
    }

    /// `onTick()`.
    fn on_tick(&mut self, lua: &mut LuaManager) {
        lua.trigger_event("OnTick", &[Value::Num(self.number_ticks as f64)]);
    }

    /// `RenderSettings.applyRenderSettings(n)`'s inputs: the climate's
    /// render values, the sandbox night darkness and the player's
    /// `WeatherShader` inputs.
    fn render_settings(
        &mut self,
        lua: &mut LuaManager,
        n: usize,
        screen_rect: [u32; 4],
        screen_h: u32,
        zoom: f32,
    ) -> (ClimateSettings, ScreenParams) {
        let night_darkness = sandbox(lua).map_or(3, |sb| opt_int(&sb.borrow(), "NightDarkness"));
        let (last_stand, tile_scale) = {
            let c = pz_lua_api::bind_core::shared_core();
            let c = c.borrow();
            (c.is_last_stand(), c.tile_scale)
        };
        let gt = pz_lua_api::bind_climate::shared_game_time();
        let g = gt.borrow();
        // TODO(port): `SceneShaderStore.weatherShader` (the screen pass
        // runs, so it counts as present).
        let weather_shader = true;
        let v = g.climate.render_values(n, weather_shader);
        let climate = ClimateInput {
            global_light_exterior: v.cm_global_light.exterior,
            global_light_interior: v.cm_global_light.interior,
            ambient: v.cm_ambient,
            day_light_strength: v.cm_day_light_strength,
            night_strength: v.cm_night_strength,
            desaturation: v.cm_desaturation,
            view_distance: v.cm_view_distance,
            fog_intensity: v.cm_fog_intensity,
            moon_float: v.moon_float,
            game_night: g.get_night(),
            night_darkness,
            weather_shader,
            last_stand,
        };
        drop(g);
        if let Err(e) =
            pz_lua_api::bind_search_mode::update_render_inputs(n, &mut self.render_inputs[n])
        {
            eprintln!("RenderSettings.updateRenderSettings: {e}");
        }
        let mut players = [PlayerRenderInput::default(); MAX_PLAYERS];
        players[n].night_vision_goggles = self.render_inputs[n].night_vision_goggles;
        let settings = ClimateSettings { climate, players };
        let params = settings.screen_params(n, ScreenParams::default());
        let mut params =
            pz_lua_api::bind_search_mode::apply_screen_inputs(params, n, &self.render_inputs[n]);
        apply_split_screen_params(&mut params, screen_rect, screen_h, zoom, tile_scale);
        let lock_fps = pz_lua_api::bind_climate::climate_settings().lock_fps;
        (settings, self.screen_timer.apply(params, lock_fps))
    }

    /// `renderframe(nPlayer)`.
    fn renderframe(
        &mut self,
        cx: &mut StateCx<'_>,
        n: usize,
        layout: &SplitLayout,
        out: &mut DrawList,
    ) {
        let Some(p) = player(n) else { return };
        let screen_rect = layout.screen_rect(n);
        let [_, _, view_w, view_h] = screen_rect;
        let zoom = pz_lua_api::bind_core::shared_core()
            .borrow()
            .get_zoom(n as i32);
        let (climate, screen) = self.render_settings(cx.lua, n, screen_rect, layout.screen.1, zoom);
        pz_lua_api::hud::update_progress_bar(n);
        let Some(w) = cx.world.as_mut() else { return };
        // Skip the world draw while the player is asleep and fully faded out.
        let asleep_blackout = p.borrow().is_asleep()
            && pz_ui::with_ui(|ui| {
                ui.fade_alpha >= 1.0
                    || ui
                        .player_fade_info
                        .get(n)
                        .is_some_and(|f| f.fade_alpha >= 1.0)
            });
        if asleep_blackout || !pz_lua_api::ghost_tiles::draw_world() {
            return;
        }
        let (x, y, z, dir, aiming, joypad) = {
            let c = p.borrow();
            (c.vars.x, c.vars.y, c.vars.z, c.vars.dir, c.vars.is_aiming, c.player.input.joypad_bind != -1)
        };
        let Some(chunk_map) = w
            .streamer
            .as_ref()
            .filter(|s| n < s.num_players())
            .map(|s| {
                let m = s.chunk_map(n);
                (m.world_x - s.width / 2, m.world_y - s.width / 2, s.width)
            })
        else {
            return;
        };
        let pan_while_aiming = pz_lua_api::bind_core::shared_core()
            .borrow()
            .get_option_pan_camera_while_aiming();
        let (width, height) = (view_w.max(1), view_h.max(1));
        let now = std::time::Instant::now();
        let frames = self.pan_updated_at[n]
            .replace(now)
            .map_or(1.0, |at| (now - at).as_secs_f32() * 60.0);
        let (rx, ry) =
            self.update_right_click_pan(n, aiming, pan_while_aiming, width, height, zoom, frames);
        let mut view = RenderView {
            player: n,
            x,
            y,
            z,
            dir,
            chunk_map,
            width,
            height,
            split_view: layout.player_view(n),
            zoom,
            climate,
            screen,
            right_click_pan: (rx, ry),
            aiming,
            mouse: (aiming && n == 0 && !joypad).then(|| {
                let (mx, my) = pz_lua_api::bind_input::mouse_in_window();
                let (mx, my) = pz_lua_api::hud::screen_iso::screen_to_iso(n, mx as f32, my as f32, z.floor());
                [mx, my]
            }),
            tick: self.tick_count as i64,
            multiplier: FrameSim::capture().multiplier,
        };
        // `IsoCamera`: the player's camera, for the HUD and the player's
        // input (with `PlayerCamera`'s aiming / right-click pan offset).
        let cam = pz_iso_render::Camera::player_with_pan(
            x,
            y,
            z,
            view.width as i32,
            view.height as i32,
            zoom,
            rx,
            ry,
        );
        if n == 0 {
            crate::world_extras::note_camera(cam);
        }
        {
            let mut f = self.cameras.borrow_mut();
            f.cameras[n] = Some(cam);
            f.offsets[n].right_click = (rx, ry);
            f.offsets[n].t_off = Some((cam.off_x as f32 - rx, cam.off_y as f32 - ry));
            f.player_index = pz_lua_api::bind_players::player_index().max(0) as usize;
            f.frame_player_index = n;
        }
        pz_player_input::set_camera_info(
            n,
            // The offsets have the pan already: told again, the character
            // would aim twice as far aside as the cursor is.
            pz_player_input::CameraInfo {
                off_x: cam.off_x as f32,
                off_y: cam.off_y as f32,
                ..Default::default()
            },
        );
        // TODO(port): `ModelOutlines.startFrameMain`/`endFrameMain`,
        // `RenderSettings.legacyPostRender`.
        let fs = cx.lua.fs.clone();
        let tm = pz_lua_api::bind_render::textures();
        let result = {
            let fs = fs.try_borrow_mut().map_err(|_| {
                pz_entity::runtime_load::RuntimeHostError::Borrowed("world render file system")
            });
            match fs {
                Ok(mut fs) => w.render(&mut view, &mut fs, &tm, &mut out.cmds),
                Err(error) => Err(error),
            }
        };
        if let Err(error) = result {
            if cx.error.is_none() {
                crate::failure::play_on(cx.error, "IsoWorld.render", format!("IsoWorld.render: {error:?}").into());
            }
            return;
        }
        if let Some((ox, oy, oz)) = w.take_opaque_event_square() {
            if cx.lua.events.callbacks("RenderOpaqueObjectsInWorld") > 0 {
                let sq = pz_lua_api::bind_world::square_value(ox, oy, oz);
                cx.lua.trigger_event(
                    "RenderOpaqueObjectsInWorld",
                    &[
                        Value::Num(n as f64),
                        Value::Num(ox as f64),
                        Value::Num(oy as f64),
                        Value::Num(oz as f64),
                        sq,
                    ],
                );
            }
        }
        cx.lua.trigger_event("OnPostRender", &[]);
        pz_lua_api::bind_line_drawer::clear();
        // TODO(port): the animation debug key.
    }

    /// `renderframetext(nPlayer)`.
    fn renderframetext(&mut self, cx: &mut StateCx<'_>, n: usize) {
        IsoWorld::with_zombies_at_hand(cx.world.as_mut(), || {
            pz_ui::UIManager::render_follow_game_world(&mut cx.lua.thread, n as i32);
        });
        pz_lua_api::hud::render_progress_bar(&mut cx.lua.thread, n);
        pz_lua_api::hud::world_markers::render(&mut cx.lua.thread);
        pz_lua_api::hud::iso_markers::update();
        pz_lua_api::hud::text_draw::render_batch(n as i32);
        if let Some(w) = cx.world.as_ref() {
            w.queue_radio_device_chat(n);
        }
        pz_lua_api::chat::element::ChatElement::render_batch(n);
        // TODO(port): `ParameterRoomTypeEx.renderRoomTones`,
        // `ThumpDamageRender`, `Core.EndFrameText`.
    }

    /// `renderframeui()`.
    fn renderframeui(&mut self, cx: &mut StateCx<'_>, out: &mut DrawList) {
        // The words over the heads move with the world.
        pz_lua_api::bind_text::draw_text_from_game_world();
        pz_ui::with_ui(|m| m.sprite.lower_into(out));
        pz_ui::with_ui(|m| m.sprite.clear());
        let (fps, size) = {
            let core = pz_lua_api::bind_core::shared_core();
            let core = core.borrow();
            (core.get_option_ui_render_fps(), (core.width, core.height))
        };
        let fps = if crate::effort::short_of_time() > 0.5 { fps.min(BUSY_UI_FPS) } else { fps };
        // While something is dragged or pressed it follows the mouse.
        let pressed = pz_input::with_input(|i| i.buttons_down.iter().any(|b| *b));
        let (due, often) = self.ui.frame(pz_ui::manager::now_ms(), fps, size, pressed);
        if !due {
            out.cmds.extend(self.ui.cmds.iter().cloned());
            return;
        }
        let from = out.cmds.len();
        self.draw_ui(cx, out);
        self.ui.cmds.clear();
        if often {
            self.ui.cmds.extend(out.cmds[from..].iter().cloned());
        }
    }

    fn draw_ui(&mut self, cx: &mut StateCx<'_>, out: &mut DrawList) {
        // Clear previous UI frame's area highlights before the new UI pass queues them.
        pz_lua_api::bind_area_highlights::clear();
        // TODO(port): `SkyBox.draw`.
        IsoWorld::with_zombies_at_hand(cx.world.as_mut(), || pz_ui::UIManager::render(&mut cx.lua.thread));
        let all_asleep = {
            let mut any = false;
            let mut all = true;
            for n in 0..MAX_PLAYERS {
                if let Some(p) = player(n) {
                    any = true;
                    if !p.borrow().asleep {
                        all = false;
                        break;
                    }
                }
            }
            any && all
        };
        if all_asleep {
            let player_index = pz_lua_api::bind_players::player_index();
            let time_of_day = pz_lua_api::bind_climate::shared_game_time()
                .borrow()
                .time_of_day;
            cx.lua.trigger_event(
                "OnSleepingTick",
                &[
                    Value::Num(f64::from(player_index)),
                    Value::Num(f64::from(time_of_day)),
                ],
            );
        }
        // TODO(port): `ZomboidRadio.render`, `drawDebugChunkMap`,
        // `DeadBodyAtlas`/`WorldItemAtlas.renderUI`, the FPS graph,
        // `ActiveMods.renderUI`, `JoypadManager.renderUI`.
        // `Core.EndFrameUI`.
        pz_ui::with_ui(|m| m.sprite.lower_into(out));
        pz_ui::with_ui(|m| m.sprite.clear());
    }
}

impl GameState for IngameState {
    fn class_name(&self) -> &'static str {
        "zombie.gameStates.IngameState"
    }

    fn enter(&mut self, cx: &mut StateCx<'_>) {
        self.loading = true;
        pz_lua_api::bind_misc::set_ingame_state(true);
        // TODO(port): `UIManager.useUiFbo`, `SceneShaderStore.weatherShader`,
        // `GameSounds.fix3DListenerPosition(false)`; the player's
        // `updateUsername`, `setSceneCulled(false)`;
        // `ZombieSpawnRecorder.instance.init()`.
        if let Some(player) = pz_lua_api::bind_players::player_instance() {
            let inventory = player.borrow().items.inventory.clone();
            if let Err(e) = pz_lua_api::bind_process_items::add_container_items(&inventory) {
                eprintln!("[IngameState.enter] addItemsToProcessItems: {e}");
            }
        }
        if let Some(w) = cx.world.as_mut() {
            // `chunkMap[0].processAllLoadGridSquare()` then `chunkMap[0].update()`.
            w.with_stream(|s, cell, ctx| {
                s.process_all_load_grid_square(cell, ctx);
                s.chunk_map_update(0, cell, ctx);
            });
            if let Err(error) = w.activate_streamed_chunks(cx.lua) {
                w.errors.push(error);
            }
            w.fill_new_chunks(cx.lua, None);
            w.hand_off_events();
            w.process_pending_vehicle_chunks(cx.lua);
            w.load_vehicles_in_meta(cx.lua);
            // TODO(port): `LightingThread.instance.GameLoadingUpdate()`.
        }
        self.loading = false;
        if let Some(w) = cx.world.as_mut() {
            w.key_spawn_chance_d100 = sandbox(cx.lua).map_or(0.0, |sb| {
                (opt_f64(&sb.borrow(), "KeyLootNew") * 50.0).min(90.0) as f32
            });
            // `MapCollisionData.instance.startGame()`.
            crate::guard::part("la poblacion al empezar", || w.start_population(&FrameSim::capture()));
        }
        // TODO(port): `currentCell.putInVehicle(player)`.
        let tutorial = match pz_lua_api::bind_core::shared_core().borrow().is_tutorial() {
            Ok(value) => value,
            Err(error) => {
                crate::failure::record_first(cx.error, format!("IngameState tutorial mode: {error}").into());
                return;
            }
        };
        set_music_state(if tutorial { "Tutorial" } else { "InGame" });
        pz_lua_api::bind_climate::update_climate_only(&mut cx.lua.thread);
        // TODO(port): `AmbientStreamManager.instance.checkHaveElectricity()`.
        // `WorldMarkers.instance.init()` with the game.
        pz_lua_api::hud::world_markers::with_markers(|m| m.init());
        // The HUD reads the iso cameras (`IsoCamera.cameras`).
        crate::world_hud::install_hud_camera(self.cameras.clone());
        // The object picker behind the mouse: `UIManager.update`'s context
        // pick and `IsoObjectPicker.Instance`.
        if let Some(world) = cx.world.as_ref() {
            if let Some(sprites) = world.sprites.clone() {
                crate::world_pick::install(world.render.clone(), sprites, self.cameras.clone());
            }
        }
        IsoWorld::with_zombies_at_hand(cx.world.as_mut(), || {
            cx.lua.trigger_event("OnGameStart", &[]);
            cx.lua.trigger_event("OnLoad", &[]);
        });
        // TODO(port): `PoolCaps.onLoadingFinished()`,
        // `FBORenderOcclusion.getInstance().init()`,
        // the display focus listeners.
        // `IngameState.enter` clears fade-before-UI and starts the fade-in
        // whether or not the player is asleep.
        pz_ui::with_ui(|m| {
            m.fade_before_ui = false;
            m.fade(0.35, false);
        });
    }

    fn exit(&mut self, cx: &mut StateCx<'_>) {
        // TODO(port): the display focus listeners, Steam rich presence,
        // `UIManager.useUiFbo`, the FPS graph, `UIManager.updateBeforeFadeOut`.
        set_music_state("MainMenu");
        crate::world_pick::uninstall();
        // TODO(port): the `ScreenFader` fade to black, rendering the world
        // until it ends; `RenderThread.setWaitForRenderState(false)`.
        if let Some(w) = cx.world.as_mut() {
            w.reset_hearths();
            w.reset_ragdolls();
            if let Some(models) = w.models.take() {
                cx.retired_models.push(models);
            }
            w.reset_animals();
            w.reset_vehicles();
            w.stop();
        }
        // TODO(port): `ModelManager.Reset`, `ZombieSpawnRecorder.quit`,
        // `Core.offscreenBuffer.destroy`, `WeatherFxMask.destroy`.
        pz_lua_api::bind_players::reset();
        pz_lua_api::bind_core::shared_core()
            .borrow_mut()
            .num_players = 1;
        // TODO(port): `Temperature.reset` (stateless today), `IsoMarkers.instance.reset()`.
        pz_lua_api::bind_climate::reset_rain_manager();
        pz_lua_api::bind_map_objects::reset();
        if let Err(e) = pz_lua_api::hud::world_markers::with_markers(|m| m.reset()) {
            eprintln!("WorldMarkers.reset: {e:?}");
        }
        pz_lua_api::hud::iso_markers::reset();
        pz_lua_api::bind_search_mode::reset();
        pz_lua_api::bind_global_moddata::reset();
        pz_lua_api::bind_randomized_world::reset_unique_rds_spawned();
        pz_lua_api::bind_world::reset_water_splashes();
        pz_lua_api::bind_world::lua_world::shared_water_flow()
            .borrow_mut()
            .reset();
        pz_lua_api::bind_area_highlights::clear();
        pz_lua_api::bind_ambient_audio::reset_object_emitters();
        // `ZomboidRadio.getInstance().Reset()` and `IsoWaveSignal.Reset()`.
        if let Some(w) = cx.world.as_mut() {
            w.reset_radio();
            w.reset_render_effects();
        }
        pz_lua_api::bind_stash::reset();
        pz_lua_api::loot_respawn::reset();
        pz_lua_api::bind_halo_text::reset();
        // `VehicleCache.Reset()`, `VehicleIDMap.instance.Reset()`.
        pz_lua_api::bind_vehicle_manager::reset_vehicle_cache();
        pz_lua_api::bind_vehicle_manager::reset_vehicle_id_map();
        // TODO(port): `GameEntityManager.Reset`, `SpriteConfigManager.Reset`,
        // `Fluid`/`Energy`/`CraftRecipeManager`/`ErosionGlobals.Reset`,
        // `IsoGenerator`, `StashSystem`, `VehicleCache`,
        // `VehicleIDMap`, `IsoChunk`, `ChunkChecksum`,
        // the atlases and `FBORenderChunkManager.Reset`.
        // `IsoWorld.instance.KillCell()`: the cell and the world's state go.
        pz_lua_api::bind_zombie::shared_world_sounds().borrow_mut().dispose_cell();
        pz_lua_api::bind_world::set_cell(None);
        pz_lua_api::bind_sprites::install_sprite_manager(None);
        pz_lua_api::bind_world::square_queries::install_square_light(None);
        // Native KillCell precedes DesignationZone.Reset/Animal.Reset. The
        // permanent class lists retain identity; reset only their contents.
        if let Some(world) = cx.world.as_mut() {
            if world.meta_world.designation_zones.live_slot().is_some() {
                if let Err(error) = world.reset_designation_registry() {
                    crate::failure::record_first(cx.error, (format!("designation exit reset host failure: {error:?}")).into());
                    return;
                }
            }
        }
        *cx.world = None;
        let retired_emitters = pz_lua_api::bind_audio::sound_system()
            .borrow_mut()
            .with_world_emitters(|pool, ctx| pool.stop_and_reset(ctx));
        drop(retired_emitters);
        pz_lua_api::item_sound::reset();
        pz_lua_api::bind_eat::reset_emitters();
        // `WorldMap.Reset()`: the map-files cache and the visited instance
        // do not carry into the next world.
        pz_lua_api::worldmap::reset();
        // `BaseSoundManager.stop`, before the new menu environment starts.
        pz_lua_api::bind_audio::sound_system()
            .borrow_mut()
            .with(|manager, ctx| manager.stop(ctx));
        pz_lua_api::bind_misc::set_ingame_state(false);
        // The original rebuilds scripts and Lua before redirecting to the
        // menu. Registry ids cannot carry across worlds whose dictionary
        // assigns a different id to the same type. Native shutdown skips
        // the menu rebuild, retaining the just-completed save events.
        // Exact RegistryReset.resetAll phase before rebuilding scripts.
        // The older fresh-manager reconstruction is still a separate
        // ScriptManager.Reset/retained-manager parity boundary.
        let manager = pz_lua_api::bind_registry::shared_script_manager();
        if manager.native_item_key_statics().is_some() {
            if let Err(error) = manager.try_reset_native_item_key_registries() {
                crate::failure::record_first(cx.error, (format!("native item key reset: {error:?}")).into());
                return;
            }
        }
        if !cx.shutdown {
            rebuild_main_menu_with(cx, crate::boot::reload_main_menu_environment);
        }
    }

    fn redirect_state(&mut self, _cx: &mut StateCx<'_>) -> Option<StateRef> {
        Some(
            self.redirect
                .take()
                .unwrap_or_else(|| state(crate::main_screen::MainScreenState::default())),
        )
    }

    fn reenter(&mut self, _cx: &mut StateCx<'_>) {
        set_music_state("InGame");
    }

    fn update(&mut self, cx: &mut StateCx<'_>) -> StateAction {
        self.tick_count += 1;
        if self.tick_count <= 60 {
            for n in 0..MAX_PLAYERS {
                if let Some(p) = player(n) {
                    p.borrow_mut().player.dirty_recalc_grid_stack_time = 20.0;
                }
            }
        }
        IsoWorld::with_zombies_at_hand(cx.world.as_mut(), || {
            cx.lua.trigger_event("OnTickEvenPaused", &[Value::Num(self.number_ticks as f64)]);
        });
        // TODO(port): `DebugFileWatcher.instance.update()`,
        // `AdvancedAnimator.checkModifiedFiles()`.
        let exiting = {
            let core = pz_lua_api::bind_core::shared_core();
            let mut c = core.borrow_mut();
            std::mem::replace(&mut c.exiting, false)
        };
        if exiting {
            println!("IngameState Exiting...");
            // `PlayerDB.saveLocalPlayersForce()`, `GameWindow.save(true)`,
            // `OnPostSave`.
            if let Some(w) = cx.world.as_mut() {
                let (screen_w, screen_h) = (cx.screen_w, cx.screen_h);
                let mut capture = |player: usize| {
                    let gpu = cx.gpu.as_deref_mut()?;
                    let num_players = pz_lua_api::bind_players::num_players().max(1) as usize;
                    crate::save_thumbnail::capture_for_player(gpu, player, num_players, screen_w, screen_h)
                };
                if let Err(error) = w.save_on_quit_with_thumbnail(cx.lua, Some(&mut capture)) {
                    crate::failure::play_on(cx.error, "guardar al salir", format!("PlayerDB save host failure: {error}").into());
                    if cx.error.is_some() {
                        return StateAction::Remain;
                    }
                }
            }
            println!("IngameState Exiting done.");
            return StateAction::Continue;
        }
        // TODO(network): `GameWindow.serverDisconnected`.
        // TODO(port): the debug states (`DebugChunkState`, the editors).
        let all_dead = pz_lua_api::bind_players::player_instance().is_some()
            && pz_lua_api::bind_players::all_players_dead();
        if all_dead {
            if let Some(el) = pz_ui::with_ui(|ui| ui.speed_controls.clone()) {
                if let Some(sc) = el.ext::<pz_lua_api::hud::speed_controls::SpeedControls>() {
                    if sc.get_current_game_speed() != 1 {
                        sc.set_current_game_speed(&el, 1);
                    }
                }
            }
            // TODO(port): `IsoCamera.update()`.
        }
        let speed_paused = pz_ui::with_ui(|ui| ui.speed_controls.clone())
            .and_then(|el| {
                el.ext::<pz_lua_api::hud::speed_controls::SpeedControls>()
                    .map(|sc| sc.is_paused())
            })
            .unwrap_or(false);
        if !self.paused && !speed_paused {
            if let Some(w) = cx.world.as_mut() {
                // `chunkMap[n].ProcessChunkPos(player)`
                // (`IsoWorld.doChunkMapUpdate`).
                crate::guard::part("cargar el mapa", || w.process_chunk_pos(cx.lua));
                let sim = FrameSim::capture();
                pz_lua_api::bind_character_sim::install_sim_context(std::rc::Rc::new(
                    FrameSim::capture(),
                ));
                if let Err(error) = w.update(cx.lua, &sim) {
                    // A typed character host fault is not an ordinary script
                    // update error. Stop this frame before later callbacks.
                    crate::failure::play_on(cx.error, "IsoWorld.update", crate::failure::EngineError::state("IsoWorld.update", error));
                    w.call_back_lent();
                    if cx.error.is_some() {
                        return StateAction::Remain;
                    }
                }
                // `ZomboidRadio.getInstance().update()`.
                crate::guard::part("la radio", || w.update_radio(cx.lua));
            }
            // TODO(port): `GameEntityManager.Update`, `AnimalController.update`.
            if crate::guard::part("el tiempo y los sonidos", || self.update_stuff(cx)).is_none() {
                if let Some(w) = cx.world.as_mut() {
                    w.call_back_lent();
                }
            }
            crate::guard::part("OnTick", || {
                IsoWorld::with_zombies_at_hand(cx.world.as_mut(), || self.on_tick(cx.lua));
            });
            crate::guard::part("el sonido del ambiente", || {
                pz_lua_api::bind_ambient_audio::update_ambient_walls();
                // `TickMusicDirector`.
                call_global(cx.lua, "SadisticMusicDirectorTick");
                pz_lua_api::bind_ambient_audio::update_object_emitters();
            });
            self.number_ticks += 1;
            pz_lua_api::bind_misc::set_ingame_tick(self.number_ticks);
        }
        // `GameWindow.save` that Lua (`save`) or `SleepingEvent.wakeUp`
        // asked for during this update.
        if pz_lua_api::bind_game_window::take_save_request() {
            if let Some(w) = cx.world.as_mut() {
                let (screen_w, screen_h) = (cx.screen_w, cx.screen_h);
                let mut capture = |player: usize| {
                    let gpu = cx.gpu.as_deref_mut()?;
                    let num_players = pz_lua_api::bind_players::num_players().max(1) as usize;
                    crate::save_thumbnail::capture_for_player(gpu, player, num_players, screen_w, screen_h)
                };
                if let Err(error) = w.save_during_play_with_thumbnail(cx.lua, Some(&mut capture)) {
                    crate::failure::play_on(cx.error, "guardar", format!("GameWindow.save host failure: {error}").into());
                    if cx.error.is_some() {
                        return StateAction::Remain;
                    }
                }
            }
        }
        // Live character animation advances from postupdate. TODO(port):
        // the remaining `ModelManager.instance.update()` work, `FPSGraph`.
        StateAction::Remain
    }

    fn render(&mut self, cx: &mut StateCx<'_>, out: &mut DrawList) {
        // `renderInternal`: each local player's world frame (the first
        // clears), then their text, then the UI.
        out.renderi(
            None,
            0,
            0,
            cx.screen_w,
            cx.screen_h,
            Rgba(0.0, 0.0, 0.0, 1.0),
        );
        let active: [bool; MAX_PLAYERS] = std::array::from_fn(|n| player(n).is_some());
        let core_players = pz_lua_api::bind_core::shared_core()
            .borrow()
            .num_players
            .max(1) as usize;
        let num_players_hint = (pz_lua_api::bind_players::num_players().max(1) as usize).max(core_players);
        let layout = SplitLayout::compute(
            active,
            num_players_hint,
            cx.screen_w.max(1) as u32,
            cx.screen_h.max(1) as u32,
        );
        // Keep `Core.num_players` aligned with the active split layout so
        // `Core:getOffscreenWidth/Height(n)` and Lua queries match the rendered
        // viewport divisions.
        if let Ok(mut core) = pz_lua_api::bind_core::shared_core().try_borrow_mut() {
            core.num_players = layout.num_players as i32;
        }
        for n in 0..MAX_PLAYERS {
            let Some(p) = player(n) else {
                // `MultiTextureFBO2.render`: fill empty slots up to the highest
                // active player index with black.
                if layout.is_empty_slot_to_fill(n, false) {
                    let [sx, sy, sw, sh] = layout.screen_rect(n);
                    out.renderi(
                        None,
                        sx as i32,
                        sy as i32,
                        sw as i32,
                        sh as i32,
                        Rgba(0.0, 0.0, 0.0, 1.0),
                    );
                }
                // TODO(port): `SpriteRenderer.prePopulating` for slot 0.
                continue;
            };
            // `IsoPlayer.setInstance`, `IsoCamera.setCameraCharacter`,
            // `Core.StartFrame(n, clear)`, `IsoCamera.frameState.set(n)`.
            pz_lua_api::bind_players::set_player_instance(Some(p.clone()));
            pz_lua_api::bind_players::set_camera_character(Some(p));
            crate::guard::part("dibujar el mundo", || self.renderframe(cx, n, &layout, out));
            if cx.error.is_some() {
                return;
            }
        }
        // TODO(port): `FBORenderObjectHighlight.clearHighlightOnceFlag`.
        for n in 0..MAX_PLAYERS {
            if player(n).is_some() {
                crate::guard::part("los textos del mundo", || self.renderframetext(cx, n));
            }
        }
        // The clock's visibility, digits and alarm come from the players'
        // alarm clocks here, then the moodles and speed controls follow it.
        pz_ui::UIManager::resize();
        crate::guard::part("dibujar la interfaz", || self.renderframeui(cx, out));
    }
}

#[cfg(test)]
mod process_items_tests;

#[cfg(test)]
mod split_screen_tests {
    use super::*;

    #[test]
    fn split_layout_computes_single_dual_and_quad_rects_and_empty_slot_fills() {
        // Single player: full screen, `player_view` is None, no empty fills.
        let single = SplitLayout::compute([true, false, false, false], 1, 1920, 1080);
        assert_eq!(single.num_players, 1);
        assert_eq!(single.player_view(0), None);
        assert_eq!(single.screen_rect(0), [0, 0, 1920, 1080]);
        assert!(!single.is_empty_slot_to_fill(1, false));

        // Two players: left/right halves.
        let dual = SplitLayout::compute([true, true, false, false], 2, 1920, 1080);
        assert_eq!(dual.num_players, 2);
        assert_eq!(dual.screen_rect(0), [0, 0, 960, 1080]);
        assert_eq!(dual.screen_rect(1), [960, 0, 960, 1080]);
        assert_eq!(
            dual.player_view(1),
            Some(PlayerView { player: 1, num_players: 2, screen: (1920, 1080) })
        );

        // Players 0 and 2 active (slot 1 empty): 3-player quarter layout, slot 1
        // filled black, slot 3 beyond highest active so not filled.
        let sparse = SplitLayout::compute([true, false, true, false], 2, 1920, 1080);
        assert_eq!(sparse.num_players, 3);
        assert_eq!(sparse.highest_active, Some(2));
        assert_eq!(sparse.screen_rect(0), [0, 0, 960, 540]);
        assert_eq!(sparse.screen_rect(1), [960, 0, 960, 540]);
        assert_eq!(sparse.screen_rect(2), [0, 540, 960, 540]);
        assert!(sparse.is_empty_slot_to_fill(1, false));
        assert!(!sparse.is_empty_slot_to_fill(0, true));
        assert!(!sparse.is_empty_slot_to_fill(3, false));
    }

    #[test]
    fn split_screen_params_use_viewport_dimensions_and_bottom_up_origin() {
        // Two-player split (1920x1080) at zoom 1.5: each half is 960x1080.
        let dual = SplitLayout::compute([true, true, false, false], 1, 1920, 1080);
        let mut p1 = ScreenParams::default();
        apply_split_screen_params(&mut p1, dual.screen_rect(1), dual.screen.1, 1.5, 2);
        assert_eq!(p1.offscreen_left, 960.0);
        assert_eq!(p1.offscreen_top, 0.0);
        assert_eq!(p1.offscreen_width, 960.0 * 1.5);
        assert_eq!(p1.offscreen_height, 1080.0 * 1.5);
        assert_eq!(p1.zoom, 1.5);
        assert_eq!(p1.tile_width, 64.0);

        // Four-player split (1920x1080): top row occupies bottom-up y=[540, 1080],
        // bottom row occupies bottom-up y=[0, 540].
        let quad = SplitLayout::compute([true, true, true, true], 1, 1920, 1080);
        let mut top_right = ScreenParams::default();
        apply_split_screen_params(&mut top_right, quad.screen_rect(1), quad.screen.1, 2.0, 2);
        assert_eq!(top_right.offscreen_left, 960.0);
        assert_eq!(top_right.offscreen_top, 540.0);
        assert_eq!(top_right.offscreen_width, 960.0 * 2.0);
        assert_eq!(top_right.offscreen_height, 540.0 * 2.0);

        let mut bottom_left = ScreenParams::default();
        apply_split_screen_params(&mut bottom_left, quad.screen_rect(2), quad.screen.1, 1.0, 1);
        assert_eq!(bottom_left.offscreen_left, 0.0);
        assert_eq!(bottom_left.offscreen_top, 0.0);
        assert_eq!(bottom_left.offscreen_width, 960.0);
        assert_eq!(bottom_left.offscreen_height, 540.0);
        assert_eq!(bottom_left.tile_width, 32.0);
    }
}

#[cfg(test)]
mod ui_resets_tests {
    use super::*;
    use crate::game_window::{Launch, Start};
    use pz_core::core::Core;
    use pz_kahlua::{NativeFunction, TableRef, Value};
    use pz_lua_api::LuaManager;
    use pz_ui::UIElement;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn render_follow_game_world_filters_by_visibility_flag_and_player_index() {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "pz-engine-ingame-ui-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let fs = Rc::new(RefCell::new(pz_fs::GameFs::new(&dir)));
        fs.borrow_mut().set_cache_dir(&dir);
        let mut lua = LuaManager::init(fs).unwrap();

        let rendered: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let make_el = |name: &'static str, follow: bool, visible: bool, player_only: i32| {
            let tbl = TableRef::new();
            let log = rendered.clone();
            tbl.set_str(
                "render",
                Value::Native(NativeFunction::new("render", move |_| {
                    log.borrow_mut().push(name.to_string());
                    Ok(0)
                })),
            );
            let el = UIElement::new(Some(tbl));
            el.set_follow_game_world(follow);
            el.set_visible(visible);
            el.set_render_this_player_only(player_only);
            el
        };

        let saved_ui = pz_ui::with_ui(|m| std::mem::take(&mut m.ui));
        pz_ui::with_ui(|m| {
            m.ui.push(make_el("world_all", true, true, -1));
            m.ui.push(make_el("world_p0", true, true, 0));
            m.ui.push(make_el("world_p1", true, true, 1));
            m.ui.push(make_el("world_hidden", true, false, -1));
            m.ui.push(make_el("screen_only", false, true, -1));
        });

        pz_ui::UIManager::render_follow_game_world(&mut lua.thread, 0);
        assert_eq!(*rendered.borrow(), vec!["world_all", "world_p0"]);

        rendered.borrow_mut().clear();
        pz_ui::UIManager::render_follow_game_world(&mut lua.thread, 1);
        assert_eq!(*rendered.borrow(), vec!["world_all", "world_p1"]);

        pz_ui::with_ui(|m| m.ui = saved_ui);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ingame_enter_starts_fade_in_and_exit_resets_rain_and_map_objects() {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "pz-engine-ingame-lifecycle-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let old_core = pz_lua_api::bind_core::shared_core();
        let mut core = Core::default();
        let initializers = [("SANDBOX", "Sandbox"), ("TUTORIAL", "Tutorial"), ("TEST_LAST_STAND", "LastStand")]
            .map(|(field, id)| pz_classfile::StaticInit {
                class: "zombie/core/GameMode".into(),
                field: field.into(),
                value: pz_classfile::Value::Call {
                    class: "zombie/core/GameMode".into(),
                    name: "registerBase".into(),
                    descriptor: "(Ljava/lang/String;)Lzombie/core/GameMode;".into(),
                    args: vec![pz_classfile::Value::Str(id.into())],
                },
            });
        let modes = Rc::new(
            pz_scripts::native_game_modes::NativeGameModeStatics::from_class_initializers(&initializers).unwrap(),
        );
        core.install_game_mode_statics(modes).unwrap();
        core.set_game_mode("Sandbox").unwrap();
        pz_lua_api::bind_core::install_core(Rc::new(RefCell::new(core)));
        pz_lua_api::bind_players::reset();

        let fs = Rc::new(RefCell::new(pz_fs::GameFs::new(&dir)));
        fs.borrow_mut().set_cache_dir(&dir);
        let mut lua = LuaManager::init(fs).unwrap();

        let climate_ticks = Rc::new(Cell::new(0));
        let ticks_in = climate_ticks.clone();
        lua.thread.globals().set_str(
            "countClimateTick",
            Value::Native(NativeFunction::new("countClimateTick", move |_| {
                ticks_in.set(ticks_in.get() + 1);
                Ok(0)
            })),
        );
        let f = pz_kahlua::stdlib::load_string(
            "Events.OnClimateTick.Add(function() countClimateTick() end); \
             RainManager.stopRaining(); \
             MapObjects.OnNewWithSprite('test_sprite_reset', function() end, 5)",
            Some("test"),
            lua.thread.globals().clone(),
        )
        .unwrap();
        lua.thread.pcall(&f, &[]).unwrap();
        assert!(pz_lua_api::bind_climate::rain_statics().stop_rain);

        pz_ui::with_ui(|m| {
            m.fade_before_ui = true;
            m.fading_out = true;
        });

        let launch = Launch {
            game_dir: dir.clone(),
            cache_dir: dir.clone(),
            start: Start::MainMenu,
        };
        let mut world = None;
        let mut error = None;
        let mut retired_models = Vec::new();
        let mut state = IngameState::default();

        {
            let mut cx = StateCx {
                lua: &mut lua,
                launch: &launch,
                screen_w: 1280,
                screen_h: 720,
                multiplier: 1.0,
                time_delta: 0.016,
                world: &mut world,
                shutdown: false,
                error: &mut error,
                retired_models: &mut retired_models,
                gpu: None,
            };
            state.enter(&mut cx);
        }
        assert!(error.is_none());
        assert!(climate_ticks.get() >= 1, "enter must run standalone ClimateManager.update");
        assert!(!pz_ui::with_ui(|m| m.fade_before_ui));
        assert!(!pz_ui::with_ui(|m| m.fading_out));
        assert!(pz_ui::with_ui(|m| m.fade_in_time_max > 0));

        {
            let mut cx = StateCx {
                lua: &mut lua,
                launch: &launch,
                screen_w: 1280,
                screen_h: 720,
                multiplier: 1.0,
                time_delta: 0.016,
                world: &mut world,
                shutdown: true,
                error: &mut error,
                retired_models: &mut retired_models,
                gpu: None,
            };
            state.exit(&mut cx);
        }
        assert!(!pz_lua_api::bind_climate::rain_statics().stop_rain);

        pz_lua_api::bind_core::install_core(old_core);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod camera_pan_tests {
    use super::*;

    #[test]
    fn aiming_pans_camera_toward_cursor_and_recovers_to_zero() {
        let mut state = IngameState::default();
        pz_input::with_input(|i| {
            i.cursor_x = 1280.0;
            i.cursor_y = 0.0;
            i.buttons_down[1] = false;
        });
        let (rx, ry) = state.update_right_click_pan(0, true, true, 1280, 720, 1.0, 1.0);
        assert!(rx > 0.0, "expected positive right-pan, got {rx}");
        assert!(ry < 0.0, "expected negative up-pan, got {ry}");
        // Non-aiming with RMB released eases back to (0, 0).
        for _ in 0..80 {
            state.update_right_click_pan(0, false, true, 1280, 720, 1.0, 1.0);
        }
        assert_eq!(state.right_click_pan[0], (0.0, 0.0));
    }

    #[test]
    fn the_pan_moves_as_far_in_a_second_at_any_frame_rate() {
        let pan = |fps: i32| {
            let mut state = IngameState::default();
            state.right_click_pan[0] = (400.0, -200.0);
            pz_input::with_input(|i| i.buttons_down[1] = false);
            for _ in 0..fps / 10 {
                state.update_right_click_pan(0, false, true, 1280, 720, 1.0, 60.0 / fps as f32);
            }
            state.right_click_pan[0]
        };
        let (slow, fast) = (pan(30), pan(240));
        assert!((slow.0 - fast.0).abs() < 0.5 && (slow.1 - fast.1).abs() < 0.5, "{slow:?} {fast:?}");
    }
}
