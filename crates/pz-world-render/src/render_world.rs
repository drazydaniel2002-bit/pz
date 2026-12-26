//! pz-world squares as pz-iso-render [`RenderSquare`]s: objects with their
//! sprites, seam neighbours, cutaway and occlusion inputs, plus a
//! [`CutawayWorld`] over the result.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};

use pz_iso_render::cell::LevelSquares;
use pz_iso_render::cutaways::BuildingDef;
use pz_iso_render::frame::ChunkInput;
use pz_iso_render::grid::{ChunkTable, SquareGrid};
use pz_iso_render::puddles::{puddles_dir, PuddleSquare, PuddlesGeometry};
use pz_iso_render::world::{
    AttachedSprite, BuildingId, SeamNeighbours, SlopeDir, SquareCutawayInfo,
};
use pz_iso_render::blood::{ChunkBlood, FloorBloodSplat};
use pz_iso_render::{CutawayWorld, ObjectKind, RenderObject, RenderSquare};
use pz_world::isoregion::IsoRegions;
use pz_world::sprite::IsoFlagType;
use rustc_hash::FxHashMap;
use pz_world::square::IsoDirections;
use pz_world::{BuildingIdx, GetSquare, IsoCell, IsoGridSquare, IsoMetaGrid, IsoSpriteManager};

use crate::sprites::{SpriteCache, SpriteTextures};
use crate::{HostResult, RuntimeHostError};
use pz_world::sprite::runtime::ObjectSprite;

/// The world data the builders read.
pub struct WorldView<'a> {
    pub cell: &'a IsoCell,
    pub meta: &'a IsoMetaGrid,
    pub sprites: &'a IsoSpriteManager,
}

/// `BuildingDef` index to the renderer's id.
pub fn building_id(b: BuildingIdx) -> BuildingId {
    BuildingId(b.0)
}

/// The render squares of the loaded chunks.
#[derive(Default)]
pub struct RenderWorld {
    pub squares: SquareGrid<RenderSquare>,
    /// Loaded chunks and their `(minLevel, maxLevel)`.
    pub chunks: ChunkTable<(i32, i32)>,
    pub buildings: HashMap<BuildingId, BuildingDef>,
    /// `perPlayerData.onScreenChunks` for cutaways; every loaded chunk
    /// when empty.
    pub on_screen: Vec<(i32, i32)>,
    /// Squares built here whose puddle geometry was never initialised: a
    /// new square's `getPuddles()` starts with `recalc = true`, and
    /// `recalcIfNeeded` inits it on first use. Resolved by
    /// [`crate::PendingRender::apply`] (via [`RenderWorld::init_puddles`])
    /// before the frame draws.
    pub puddles_recalc: BTreeSet<(i32, i32, i32)>,
    pub(crate) water_chunks: BTreeSet<(i32, i32)>,
    pub(crate) water_settings: Option<(u64, bool)>,
    /// The loaded chunks' `floorBloodSplats` and `floorBloodSplatsFade`
    /// (the chunk file's splats when the chunk was built, then
    /// [`RenderWorld::add_blood_splat`]).
    pub blood: ChunkTable<ChunkBlood>,
    /// [`CutawayWorld::revision`]: when each chunk was last built or one of
    /// its squares rebuilt, counted in changes.
    revisions: ChunkTable<u64>,
    /// The last change, the last one to every chunk and the last to take a
    /// chunk away.
    changes: u64,
    all_changed: u64,
    removed: u64,
}

/// The render square of world square `sq`: its objects and the cutaway
/// inputs. Seams are filled by [`RenderWorld::refresh_seams`].
pub fn render_square(
    w: &WorldView<'_>,
    sq: &IsoGridSquare,
    cache: &mut SpriteCache,
    tex: &mut dyn SpriteTextures,
) -> HostResult<RenderSquare> {
    let mut rs = RenderSquare::new(sq.x, sq.y, sq.z);
    rs.cut = cutaway_info(w, sq);
    rs.exterior = Some(sq.is_exterior(w.sprites));
    rs.flies = sq.has_flies;
    for o in &sq.objects {
        let o = o
            .try_borrow()
            .map_err(|_| RuntimeHostError::Borrowed("render object"))?;
        let kind = match &o.kind {
            pz_world::ObjectKind::Door(d) => ObjectKind::Door { open: d.open },
            pz_world::ObjectKind::Window(win) => ObjectKind::Window { north: win.north },
            pz_world::ObjectKind::Tree(_) => ObjectKind::Tree,
            pz_world::ObjectKind::WorldInventory(_) => ObjectKind::WorldInventory,
            _ => ObjectKind::Plain,
        };
        let world_item = kind == ObjectKind::WorldInventory;
        let sprite = if world_item {
            // `IsoWorldInventoryObject.render` draws its item, never the
            // object's sprite, and not into the chunk's texture: the
            // engine's item pass does it (`WorldRender=false` ones not).
            None
        } else {
            match &o.sprite {
                ObjectSprite::None => None,
                ObjectSprite::Tile(index) => {
                    w.sprites
                        .sprites
                        .get(*index)
                        .ok_or(RuntimeHostError::InvalidHostState(
                            "render tile sprite index",
                        ))?;
                    Some(cache.get(w.sprites, *index, tex))
                }
                ObjectSprite::Native(slot) => {
                    let sprite = slot.try_borrow().map_err(|_| RuntimeHostError::Borrowed("render runtime sprite"))?;
                    Some(cache.runtime(w.sprites, &sprite)?)
                }
                ObjectSprite::ArchiveUnmanaged(_) => {
                    return Err(RuntimeHostError::Unsupported {
                        operation: "archive unmanaged sprite render body",
                        kind: None,
                    })
                }
            }
        };
        let mut ro = RenderObject::new(kind, sprite);
        ro.id = o.id;
        ro.render_y_offset = o.render_y_offset;
        ro.tint = [o.tint_r, o.tint_g, o.tint_b];
        if let Some(custom) = o.custom_color {
            for (t, c) in ro.tint.iter_mut().zip(custom) {
                *t *= c;
            }
        }
        ro.container_count = o.container_count() as u32;
        if !world_item {
            for attached in o.attached_anim_sprite.iter().flatten() {
                w.sprites.sprites.get(attached.sprite).ok_or(
                    RuntimeHostError::InvalidHostState("render attached sprite index"),
                )?;
                ro.attached.push(AttachedSprite {
                    sprite: cache.get(w.sprites, attached.sprite, tex),
                    alpha: attached.alpha,
                });
            }
            // `overlaySprite`, by name. TODO(port): names saved as
            // `WorldDictionary` ids.
            if let Some(ov) = &o.overlay_sprite {
                if let pz_world::objects::SpriteName::Str(name) = &ov.name {
                    if let Some(&idx) = w.sprites.named_map.get(name.as_str()) {
                        ro.overlay = Some(pz_iso_render::world::Overlay {
                            sprite: cache.get(w.sprites, idx, tex),
                            color: ov.color.map(|[r, g, b, a]| pz_iso_render::color::ColorInfo { r, g, b, a }),
                        });
                    }
                }
            }
        }
        rs.objects.push(ro);
    }
    Ok(rs)
}

/// What cutaways and occlusion read from `sq` (lighting fields keep their
/// defaults until lighting writes them).
pub fn cutaway_info(w: &WorldView<'_>, sq: &IsoGridSquare) -> SquareCutawayInfo {
    let mut c = SquareCutawayInfo::default();
    if let Some(room) = sq.room_def(w.meta) {
        c.room = Some(sq.room_id);
        c.building = room.building.map(building_id);
    }
    c.roof_hide_building = sq.roof_hide_building.map(building_id);
    c.associated_building = sq.associated_building.map(building_id);
    c.has_stairs = sq.has_stairs(w.sprites);
    c.sloped = match sq.sloped_surface_direction {
        Some(IsoDirections::N) => Some(SlopeDir::N),
        Some(IsoDirections::S) => Some(SlopeDir::S),
        Some(IsoDirections::E) => Some(SlopeDir::E),
        Some(IsoDirections::W) => Some(SlopeDir::W),
        _ => None,
    };
    c.vision_blocked_below = sq.get_vision_matrix(0, 0, -1);
    // `getPlayerBuiltFloor()` and `getStairPillar()` need player
    // construction and stair geometry pz-world does not have: false.
    c
}

/// What `IsoPuddlesGeometry` reads from world square `sq`: its
/// `exterior`, `water`, `collideW` and `collideN` flags,
/// `hasSlopedSurface()` and `getPuddlesDir()` (`isInARoom()` and the
/// attached sprites' names).
pub fn puddle_square(
    w: &WorldView<'_>,
    regions: &IsoRegions,
    sq: &IsoGridSquare,
) -> HostResult<PuddleSquare> {
    let f = &w.sprites.tables.flag;
    let in_room = sq.is_in_a_room(w.meta, regions);
    let mut dir = puddles_dir(in_room, None);
    for object in &sq.objects {
        let object = object
            .try_borrow()
            .map_err(|_| RuntimeHostError::Borrowed("puddle object"))?;
        for attached in object.attached_anim_sprite.iter().flatten() {
            let sprite = w.sprites.sprites.get(attached.sprite).ok_or(
                RuntimeHostError::InvalidHostState("puddle attached sprite index"),
            )?;
            // The last one that says a way.
            if let Some(name) = sprite.name.as_deref().filter(|_| !in_room) {
                let way = puddles_dir(false, [name]);
                if way != puddles_dir(false, None) {
                    dir = way;
                }
            }
        }
    }
    Ok(PuddleSquare {
        exterior: sq.has(f.exterior),
        water: sq.has(f.water),
        collide_w: sq.has(f.collideW),
        collide_n: sq.has(f.collideN),
        sloped: sq.has_sloped_surface(),
        puddles_dir: dir,
    })
}

/// [`puddle_square`] of the squares read so far: each is read for its own
/// puddles and for those of the eight around it.
#[derive(Default)]
pub struct PuddleSquares(RefCell<FxHashMap<(i32, i32, i32), PuddleSquare>>);

impl PuddleSquares {
    fn get(&self, w: &WorldView<'_>, regions: &IsoRegions, sq: &IsoGridSquare) -> HostResult<PuddleSquare> {
        let p = puddle_square(w, regions, sq)?;
        self.0.borrow_mut().insert((sq.x, sq.y, sq.z), p);
        Ok(p)
    }
}

/// The same loaded-square corner masks used by drawing and ground interaction.
pub fn puddle_geometry(w: &WorldView<'_>, regions: &IsoRegions, sq: &IsoGridSquare, perf_puddles: i32)
    -> HostResult<PuddlesGeometry> {
    puddle_geometry_with(w, regions, sq, perf_puddles, &PuddleSquares::default())
}

/// [`puddle_geometry`], reading no square that `read` has.
fn puddle_geometry_with(w: &WorldView<'_>, regions: &IsoRegions, sq: &IsoGridSquare, perf_puddles: i32, read: &PuddleSquares)
    -> HostResult<PuddlesGeometry> {
    let (x, y, z) = (sq.x, sq.y, sq.z);
    let known = |p: (i32, i32, i32)| read.0.borrow().get(&p).copied();
    let input = match known((x, y, z)) {
        Some(p) => p,
        None => read.get(w, regions, sq)?,
    };
    // The pure geometry callback is infallible. Record the first host
    // fault and reject the whole uncommitted geometry after it returns.
    // No false-absence geometry is published and no later body is read.
    let fault = std::cell::RefCell::new(None);
    let at = |dx: i32, dy: i32| {
        if fault.borrow().is_some() {
            return None;
        }
        if let Some(p) = known((x + dx, y + dy, z)) {
            return Some(p);
        }
        let Some(n) = w.cell.get_grid_square(x + dx, y + dy, z) else {
            return None;
        };
        let value = (|| {
            let n = n
                .try_borrow()
                .map_err(|_| RuntimeHostError::Borrowed("puddle neighbour square"))?;
            read.get(w, regions, &n)
        })();
        match value {
            Ok(value) => Some(value),
            Err(error) => {
                *fault.borrow_mut() = Some(error);
                None
            }
        }
    };
    let geometry = PuddlesGeometry::init(&input, perf_puddles, at);
    if let Some(error) = fault.into_inner() {
        return Err(error);
    }
    Ok(geometry)
}

/// `getWallType()`: 1 north wall, 4 west wall (5 for `WallNW`), 8 the east
/// neighbour has a west wall, 2 the south neighbour has a north wall.
pub fn wall_type(w: &WorldView<'_>, sq: &IsoGridSquare) -> HostResult<i32> {
    let [n, west, nw] = w.sprites.tables.walls;
    let flag = |s: &IsoGridSquare, f: Option<IsoFlagType>| f.is_some_and(|f| s.has(f));
    let mut ty = 0;
    if flag(sq, n) {
        ty |= 1;
    }
    if flag(sq, west) {
        ty |= 4;
    }
    if flag(sq, nw) {
        ty |= 5;
    }
    if let Some(e) = sq.get_adjacent_square(IsoDirections::E, w.cell) {
        let e = e
            .try_borrow()
            .map_err(|_| RuntimeHostError::Borrowed("wall east square"))?;
        if flag(&e, west) || flag(&e, nw) {
            ty |= 8;
        }
    }
    if let Some(s) = sq.get_adjacent_square(IsoDirections::S, w.cell) {
        let s = s
            .try_borrow()
            .map_err(|_| RuntimeHostError::Borrowed("wall south square"))?;
        if flag(&s, n) || flag(&s, nw) {
            ty |= 2;
        }
    }
    Ok(ty)
}

/// `getWindowFrame(GridSquareEdgeFacingDirection)`: an `IsoWindowFrame` in
/// `objects` on the north (`north`) or west edge.
pub fn has_window_frame(sq: &IsoGridSquare, north: bool) -> HostResult<bool> {
    for object in &sq.objects {
        let object = object
            .try_borrow()
            .map_err(|_| RuntimeHostError::Borrowed("window frame object"))?;
        if matches!(object.kind, pz_world::ObjectKind::WindowFrame { north:n } if n==north) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The live seam reads retain faults from actual neighbour/sprite bodies.
pub fn seam_neighbours(w: &WorldView<'_>, sq: &IsoGridSquare) -> HostResult<SeamNeighbours> {
    let t = &w.sprites.tables;
    let [door_n, door_w] = t.door_walls;
    let flag = |s: &IsoGridSquare, f: Option<IsoFlagType>| f.is_some_and(|f| s.has(f));
    let s_owner = sq.get_adjacent_square(IsoDirections::S, w.cell);
    let e_owner = sq.get_adjacent_square(IsoDirections::E, w.cell);
    let s_guard = s_owner
        .as_ref()
        .map(|s| {
            s.try_borrow()
                .map_err(|_| RuntimeHostError::Borrowed("seam south square"))
        })
        .transpose()?;
    let e_guard = e_owner
        .as_ref()
        .map(|s| {
            s.try_borrow()
                .map_err(|_| RuntimeHostError::Borrowed("seam east square"))
        })
        .transpose()?;
    let s = s_guard.as_deref();
    let e = e_guard.as_deref();
    Ok(SeamNeighbours {
        s_floor: match s {
            Some(s) => s.try_floor_index(w.sprites)?.is_some(),
            None => false,
        },
        e_floor: match e {
            Some(e) => e.try_floor_index(w.sprites)?.is_some(),
            None => false,
        },
        s_water: s.is_some_and(|s| s.has(t.flag.water)),
        e_water: e.is_some_and(|e| e.has(t.flag.water)),
        s_wall_w: match s {
            Some(s) => {
                wall_type(w, s)? & 4 != 0 || has_window_frame(s, false)? || flag(s, door_w)
            }
            None => false,
        },
        e_wall_n: match e {
            Some(e) => {
                wall_type(w, e)? & 1 != 0 || has_window_frame(e, true)? || flag(e, door_n)
            }
            None => false,
        },
    })
}

impl RenderWorld {
    pub fn new() -> Self {
        RenderWorld::default()
    }

    fn changed(&mut self, wx: i32, wy: i32) {
        self.changes += 1;
        self.revisions.insert((wx, wy), self.changes);
    }

    /// Copies the meta grid's building bounds (`isEntirelyEmptyOutside`
    /// is not tracked by pz-world: false).
    pub fn set_buildings(&mut self, meta: &IsoMetaGrid) {
        self.changes += 1;
        self.all_changed = self.changes;
        self.buildings = meta
            .building_defs
            .iter()
            .enumerate()
            .map(|(i, b)| {
                (
                    BuildingId(i as u32),
                    BuildingDef {
                        x: b.x,
                        y: b.y,
                        x2: b.x2,
                        y2: b.y2,
                        entirely_empty_outside: false,
                    },
                )
            })
            .collect();
    }

    /// Builds (or rebuilds) the render squares of loaded chunk `(wx, wy)`
    /// and refreshes the seams of its squares and of the neighbours whose
    /// south/east square is in it. Run `IsoCell::recalc_chunk_squares` on
    /// the chunk first. Returns the chunk's levels to invalidate.
    pub fn build_chunk(
        &mut self,
        w: &WorldView<'_>,
        wx: i32,
        wy: i32,
        cache: &mut SpriteCache,
        tex: &mut dyn SpriteTextures,
    ) -> HostResult<Vec<(i32, i32, i32)>> {
        self.remove_chunk(wx, wy);
        self.water_changed(wx, wy);
        self.changed(wx, wy);
        let Some(ch) = w.cell.chunks.get(&(wx, wy)) else {
            return Ok(Vec::new());
        };
        self.chunks.insert((wx, wy), (ch.min_level, ch.max_level));
        let saved = &ch.saved;
        self.blood.insert(
            (wx, wy),
            ChunkBlood {
                fade: Default::default(),
                splats: saved
                    .floor_blood_splats
                    .iter()
                    .map(|b| FloorBloodSplat {
                        x: b.x,
                        y: b.y,
                        z: b.z,
                        kind: i32::from(b.kind),
                        world_age: b.world_age,
                        index: i32::from(b.index),
                        fade: 0,
                    })
                    .collect(),
                next_splat_index: saved.next_splat_index,
            },
        );
        for sq_owner in ch.squares() {
            let sq = sq_owner
                .try_borrow()
                .map_err(|_| RuntimeHostError::Borrowed("render chunk square"))?;
            self.squares
                .insert((sq.x, sq.y, sq.z), render_square(w, &sq, cache, tex)?);
            self.puddles_recalc.insert((sq.x, sq.y, sq.z));
        }
        self.refresh_seams(w, wx, wy)?;
        Ok((ch.min_level..=ch.max_level).map(|z| (wx, wy, z)).collect())
    }

    /// Rebuilds the render square at `(x, y, z)` from the world after its
    /// objects or properties changed, keeping what lighting wrote
    /// (`light_info`, `vert_lights`, `light_level`, the cutaway visibility
    /// fields) and its water and puddle geometry, and refreshes the seams
    /// of it and of its north and west neighbours. A square gone from the
    /// world is dropped. Does nothing for a chunk not built here.
    pub fn rebuild_square(
        &mut self,
        w: &WorldView<'_>,
        (x, y, z): (i32, i32, i32),
        cache: &mut SpriteCache,
        tex: &mut dyn SpriteTextures,
    ) -> HostResult<()> {
        let (wx, wy) = (x.div_euclid(8), y.div_euclid(8));
        if !self.chunks.contains_key(&(wx, wy)) {
            return Ok(());
        }
        if let Some(ch) = w.cell.chunks.get(&(wx, wy)) {
            self.chunks.insert((wx, wy), (ch.min_level, ch.max_level));
        }
        self.water_changed(wx, wy);
        self.changed(wx, wy);
        let Some(sq_owner) = w.cell.get_grid_square(x, y, z) else {
            self.squares.remove(&(x, y, z));
            return Ok(());
        };
        let sq = sq_owner
            .try_borrow()
            .map_err(|_| RuntimeHostError::Borrowed("render rebuild square"))?;
        let mut rs = render_square(w, &sq, cache, tex)?;
        if let Some(old) = self.squares.get(&(x, y, z)) {
            rs.light_info = old.light_info;
            rs.vert_lights = old.vert_lights;
            rs.light_level = old.light_level;
            rs.cut.seen = old.cut.seen;
            rs.cut.can_see = old.cut.can_see;
            rs.cut.could_see = old.cut.could_see;
            rs.cut.dark_multi = old.cut.dark_multi;
            rs.water = old.water;
            rs.puddles = old.puddles;
        } else {
            self.puddles_recalc.insert((x, y, z));
        }
        rs.seam = seam_neighbours(w, &sq)?;
        self.squares.insert((x, y, z), rs);
        for p in [(x - 1, y, z), (x, y - 1, z)] {
            if let (Some(sq), Some(rs)) = (
                w.cell.get_grid_square(p.0, p.1, p.2),
                self.squares.get_mut(&p),
            ) {
                let sq = sq
                    .try_borrow()
                    .map_err(|_| RuntimeHostError::Borrowed("seam square"))?;
                rs.seam = seam_neighbours(w, &sq)?;
            }
        }
        Ok(())
    }

    /// `IsoPuddlesGeometry.recalcIfNeeded()` for the render square at
    /// `(x, y, z)`: its puddle geometry re-initialised from the world
    /// square and its eight neighbours on the level (`init`, then
    /// `shouldRender`'s puddles leaking into rooms). `perf_puddles` is
    /// `Core.getPerfPuddles()`. Does nothing without both squares. `read`
    /// goes from square to square while the world stays the same.
    pub fn init_puddles(
        &mut self,
        w: &WorldView<'_>,
        regions: &IsoRegions,
        (x, y, z): (i32, i32, i32),
        perf_puddles: i32,
        read: &PuddleSquares,
    ) -> HostResult<()> {
        let (Some(sq), Some(rs)) = (
            w.cell.get_grid_square(x, y, z),
            self.squares.get_mut(&(x, y, z)),
        ) else {
            return Ok(());
        };
        let sq = sq
            .try_borrow()
            .map_err(|_| RuntimeHostError::Borrowed("puddle square"))?;
        rs.puddles = Some(puddle_geometry_with(w, regions, &sq, perf_puddles, read)?);
        Ok(())
    }

    /// Drops chunk `(wx, wy)`'s squares.
    pub fn remove_chunk(&mut self, wx: i32, wy: i32) {
        if self.chunks.remove(&(wx, wy)).is_none() {
            return;
        }
        self.water_changed(wx, wy);
        self.changes += 1;
        self.removed = self.changes;
        self.revisions.remove(&(wx, wy));
        self.blood.remove(&(wx, wy));
        self.squares.remove_chunk(wx, wy);
        self.puddles_recalc
            .retain(|&(x, y, _)| (x.div_euclid(8), y.div_euclid(8)) != (wx, wy));
    }

    /// Recomputes [`SeamNeighbours`] for chunk `(wx, wy)` and for the
    /// squares west and north of it whose east/south neighbour is in it.
    pub fn refresh_seams(&mut self, w: &WorldView<'_>, wx: i32, wy: i32) -> HostResult<()> {
        let mut targets = Vec::new();
        if let Some(ch) = w.cell.chunks.get(&(wx, wy)) {
            for sq in ch.squares() {
                let sq = sq
                    .try_borrow()
                    .map_err(|_| RuntimeHostError::Borrowed("seam chunk square"))?;
                targets.push((sq.x, sq.y, sq.z));
            }
        }
        let (x0, y0) = (wx * 8, wy * 8);
        for (_, &(min, max)) in self
            .chunks
            .iter()
            .filter(|(&(cx, cy), _)| (cx, cy) == (wx - 1, wy) || (cx, cy) == (wx, wy - 1))
        {
            for z in min..=max {
                for i in 0..8 {
                    targets.push((x0 - 1, y0 + i, z));
                    targets.push((x0 + i, y0 - 1, z));
                }
            }
        }
        for p in targets {
            let (Some(sq), Some(rs)) = (
                w.cell.get_grid_square(p.0, p.1, p.2),
                self.squares.get_mut(&p),
            ) else {
                continue;
            };
            let sq = sq
                .try_borrow()
                .map_err(|_| RuntimeHostError::Borrowed("seam square"))?;
            rs.seam = seam_neighbours(w, &sq)?;
        }
        Ok(())
    }

    /// The squares of chunk `(wx, wy)` at level `z`, index `x + y * 8`.
    pub fn level_squares(&self, wx: i32, wy: i32, z: i32) -> LevelSquares<'_> {
        self.squares.level(wx, wy, z).map_or([None; 64], |l| l.squares())
    }

    /// The renderer's chunk inputs for `chunks` (in the order given, e.g.
    /// `checkNewlyOnScreenChunks`' x-outer, y-inner order); unloaded ones
    /// are skipped.
    pub fn chunk_inputs(&self, chunks: &[(i32, i32)]) -> Vec<ChunkInput<'_>> {
        self.chunk_inputs_of(chunks, |_, _, _| true)
    }

    /// [`Self::chunk_inputs`] with the squares of the levels `on_screen`
    /// says only: `plan_chunks` reads no others.
    pub fn chunk_inputs_of(
        &self,
        chunks: &[(i32, i32)],
        on_screen: impl Fn(i32, i32, i32) -> bool,
    ) -> Vec<ChunkInput<'_>> {
        chunks
            .iter()
            .filter_map(|&(wx, wy)| {
                let &(min, max) = self.chunks.get(&(wx, wy))?;
                let levels = (min..=max)
                    .filter(|&z| on_screen(wx, wy, z))
                    .map(|z| (z, self.level_squares(wx, wy, z)))
                    .collect();
                Some(ChunkInput {
                    wx,
                    wy,
                    min_level: min,
                    max_level: max,
                    levels,
                })
            })
            .collect()
    }
}

impl RenderWorld {
    /// `IsoChunk.addBloodSplat` on the renderer's copy of chunk `(wx, wy)`
    /// after the world chunk kept the splat (its square's solid floor was
    /// tested there): the splat pushed out of a full queue starts fading
    /// over `lock_fps * 5` frames. Returns the level to invalidate.
    #[allow(clippy::too_many_arguments)]
    pub fn add_blood_splat(&mut self, wx: i32, wy: i32, x: f32, y: f32, z: f32, kind: i32, world_age: f32, lock_fps: i32) -> Option<i32> {
        self.blood
            .get_mut(&(wx, wy))?
            .add_splat(wx, wy, x, y, z, kind, world_age, lock_fps, |_, _, _| true)
    }
}

impl pz_iso_render::weather::SurfaceWorld for RenderWorld {
    fn square(&self, x: i32, y: i32, z: i32) -> Option<&RenderSquare> {
        self.squares.get(&(x, y, z))
    }

    fn chunk_blood(&self, wx: i32, wy: i32) -> Option<&ChunkBlood> {
        self.blood.get(&(wx, wy))
    }
}

impl CutawayWorld for RenderWorld {
    fn square(&self, x: i32, y: i32, z: i32) -> Option<&RenderSquare> {
        self.squares.get(&(x, y, z))
    }

    fn top(&self) -> i32 {
        self.squares.top()
    }

    fn changes(&self) -> Option<u64> {
        Some(self.changes)
    }

    fn building(&self, id: BuildingId) -> Option<BuildingDef> {
        self.buildings.get(&id).copied()
    }

    fn chunk_levels(&self, wx: i32, wy: i32) -> Option<(i32, i32)> {
        self.chunks.get(&(wx, wy)).copied()
    }

    fn on_screen_chunks(&self) -> Vec<(i32, i32)> {
        if !self.on_screen.is_empty() {
            return self.on_screen.clone();
        }
        let mut c: Vec<_> = self.chunks.keys().copied().collect();
        c.sort();
        c
    }

    fn revision(&self, wx: i32, wy: i32) -> Option<u64> {
        let last = self.revisions.get(&(wx, wy)).copied().unwrap_or(self.removed);
        Some(last.max(self.all_changed))
    }
}

/// [`GetSquare`] through a [`WorldView`]'s cell.
impl GetSquare for WorldView<'_> {
    fn get_grid_square(&self, x: i32, y: i32, z: i32) -> Option<pz_world::SquareRef> {
        self.cell.get_grid_square(x, y, z)
    }
}
