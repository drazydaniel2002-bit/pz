//! `LightingState`: one player's lighting world, its queued map changes,
//! and the per-update pipeline (`applyMapChanges`,
//! `LightingState::DoLightingUpdateNew`).
//!
//! The native update works every square out again each time, several times
//! over. This one keeps what it knew and follows what changed:
//!
//! 1. squares whose line of sight is not known are looked at, and the ones
//!    in line of sight are put against the cone when the player moved,
//! 2. sun and lights flood again when a light or the map changed,
//! 3. levels with a square seen, lit or shaped differently are coloured,
//! 4. where a colour changed the maxima of the levels above and below, and
//!    then the vertices around, are made again.
//!
//! What comes out is what the native passes over everything give.

use std::collections::{BTreeSet, VecDeque};

use crate::model::{fastfloor, Character, NUM_LEVELS};
use crate::session::Globals;
use crate::vision::Sight;
use crate::world::{nb, sq_id, Chunk, ChunkMap, ChunkUpdate, Level, LevelId, Shape, SqId, NONE};

/// Parameters of `stateEndFrame`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct EndFrame {
    pub rmod: f32,
    pub gmod: f32,
    pub bmod: f32,
    pub ambient: f32,
    pub night: f32,
    pub view_dist: f32,
    pub view_dist_max: f32,
    pub cache_cleared: bool,
    pub light_source_update: f32,
    /// Number of `stateEndFrame` calls merged into this change.
    pub frames: i32,
    pub sky: u32,
    /// Highest player index that had a state when the change was made.
    pub max_player: i32,
}

/// A queued main-thread change (`MapChange`).
#[derive(Debug)]
pub(crate) enum MapChange {
    Left,
    Right,
    Up,
    Down,
    Chunk { chunk: Box<ChunkUpdate>, updated: [bool; NUM_LEVELS] },
    Player(Box<Character>),
    /// Light ids (indices into the global light slab).
    Lights { add: Vec<usize>, remove: Vec<usize> },
    Teleport { x: i32, y: i32 },
    EndFrame(EndFrame),
}

impl MapChange {
    /// Whether the grid goes somewhere else.
    pub fn moves(&self) -> bool {
        matches!(self, MapChange::Left | MapChange::Right | MapChange::Up | MapChange::Down | MapChange::Teleport { .. })
    }
}

/// Per-square torch accumulation (`TorchLight`).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct TorchCell {
    pub torch: Option<usize>,
    pub dist: f32,
    pub rgb: [u8; 3],
}

pub(crate) struct LightingState {
    pub player: i32,
    /// World square coordinates of the first square of the grid.
    pub ox: i32,
    pub oy: i32,
    /// Size in squares.
    pub w: i32,
    pub h: i32,
    pub chr: Option<Box<Character>>,
    pub chr_square: Option<SqId>,
    /// The character of the last visibility pass.
    pub looked: Option<Character>,
    pub sky: u32,
    /// The sky the squares were coloured with.
    pub coloured_sky: Option<u32>,
    pub map: ChunkMap,
    pub dirty_global: bool,
    /// Point lights handed to this state (global light ids).
    pub lights: Vec<usize>,
    pub room_lights: Vec<usize>,
    pub torches: Vec<usize>,
    pub lights_changed: bool,
    /// Changes queued by the main thread.
    pub queue: Vec<MapChange>,
    /// Changes handed to the update.
    pub pending: Vec<MapChange>,
    /// The update finished and waits for the main thread.
    pub done: bool,
    /// Work has been handed to the update at least once.
    pub work: bool,
    pub sight: Sight,
    pub cache_cleared: bool,
    pub last_square: [i32; 3],
    pub light_source_update: f32,
    pub temp_lights_changed: bool,
    pub frames: i32,
    /// World square coordinates of the grid the getters read.
    pub front_o: (i32, i32),
    /// Which of [`Level::lit`] the update writes.
    pub back: usize,
    /// Some of the levels are [`Level::moved`].
    pub moved: bool,
    pub torch_cells: Vec<TorchCell>,
    /// The cells some torch reached in the last update, and their levels.
    pub torch_touched: Vec<u32>,
    pub torch_levels: Vec<LevelId>,
    pub visible_rooms: BTreeSet<u64>,
    pub visible_rooms_work: BTreeSet<u64>,
    pub update_counter: i32,
    /// The levels by id. The first one is empty, see [`NONE`].
    #[allow(clippy::vec_box)]
    pub levels: Vec<Box<Level>>,
    pub free_levels: Vec<LevelId>,
    /// All the levels there are, in the order of the passes.
    pub all: Vec<LevelId>,
    #[allow(clippy::vec_box)] // They go in and out of levels as boxes.
    pub spare_shapes: Vec<Box<Shape>>,
    /// The queue of the floods.
    pub flood: VecDeque<SqId>,
    /// Sky-seed flood order for the next full relight (see
    /// `LightingSession::debug_set_sky_seed_order`).
    pub seed_order: Option<Vec<(i32, i32, i32)>>,
}

impl LightingState {
    /// `LightingState::LightingState(player, chunkX, chunkY, w, h)`.
    pub fn new(player: i32, cx: i32, cy: i32, w: i32, h: i32) -> LightingState {
        let map = ChunkMap::new(cx, cy, w, h);
        let ox = map.x << 3;
        let oy = map.y << 3;
        let sw = w << 3;
        let sh = h << 3;
        LightingState {
            player,
            ox,
            oy,
            w: sw,
            h: sh,
            chr: None,
            chr_square: None,
            looked: None,
            sky: 0,
            coloured_sky: None,
            map,
            dirty_global: true,
            lights: Vec::new(),
            room_lights: Vec::new(),
            torches: Vec::new(),
            lights_changed: true,
            queue: Vec::new(),
            pending: Vec::new(),
            done: false,
            work: false,
            sight: Sight::default(),
            cache_cleared: false,
            last_square: [-1; 3],
            light_source_update: 100.0,
            temp_lights_changed: false,
            frames: 0,
            // The native constructor initialises the front buffers with the
            // x origin for both axes.
            front_o: (ox, ox),
            back: 1,
            moved: true,
            torch_cells: vec![TorchCell::default(); (sw.max(0) * sh.max(0)) as usize],
            torch_touched: Vec::new(),
            torch_levels: Vec::new(),
            visible_rooms: BTreeSet::new(),
            visible_rooms_work: BTreeSet::new(),
            update_counter: 0,
            levels: vec![Box::new(Level::new(Box::new(Shape::new()), 0, 0, 0))],
            free_levels: Vec::new(),
            all: Vec::new(),
            spare_shapes: Vec::new(),
            flood: VecDeque::new(),
            seed_order: None,
        }
    }

    // ---------------------------------------------------------------
    // Levels

    pub fn new_shape(&mut self) -> Box<Shape> {
        self.spare_shapes.pop().unwrap_or_else(|| Box::new(Shape::new()))
    }

    pub fn drop_shape(&mut self, mut s: Box<Shape>) {
        if self.spare_shapes.len() < 256 {
            s.clear();
            self.spare_shapes.push(s);
        }
    }

    fn new_level(&mut self, shape: Box<Shape>, wx: i32, wy: i32, z: i32) -> LevelId {
        let level = Level::new(shape, wx, wy, z);
        match self.free_levels.pop() {
            Some(id) => {
                *self.levels[id as usize] = level;
                id
            }
            None => {
                self.levels.push(Box::new(level));
                (self.levels.len() - 1) as LevelId
            }
        }
    }

    fn drop_level(&mut self, id: LevelId) {
        let none = self.new_shape();
        let shape = std::mem::replace(&mut self.levels[id as usize].shape, none);
        self.drop_shape(shape);
        self.free_levels.push(id);
    }

    #[inline]
    pub fn level(&self, id: LevelId) -> &Level {
        &self.levels[id as usize]
    }

    #[inline]
    pub fn level_mut(&mut self, id: LevelId) -> &mut Level {
        &mut self.levels[id as usize]
    }

    /// The level and square within it at a place of the grid, there or not.
    #[inline]
    pub fn at(&self, x: i32, y: i32, z: i32) -> (LevelId, usize) {
        let lx = x.wrapping_sub(self.ox);
        let ly = y.wrapping_sub(self.oy);
        (self.map.level(lx >> 3, ly >> 3, z), ((lx & 7) + (ly & 7) * 8) as usize)
    }

    /// `LightingState::getSquare`, world square coordinates.
    #[inline]
    pub fn get_square(&self, x: i32, y: i32, z: i32) -> Option<SqId> {
        let (l, i) = self.at(x, y, z);
        (self.level(l).there >> i & 1 != 0).then(|| sq_id(l, i))
    }

    /// World coordinates of a square.
    #[inline]
    pub fn place(&self, id: SqId) -> (i32, i32, i32) {
        let l = self.level(id >> 6);
        (l.wx * 8 + (id & 7) as i32, l.wy * 8 + (id >> 3 & 7) as i32, l.z)
    }

    // ---------------------------------------------------------------
    // Chunk map edits

    fn drop_chunk(&mut self, c: Chunk) {
        for id in c.levels {
            self.drop_level(id);
        }
    }

    /// The levels of a chunk and those around it are worked out again.
    fn mark_moved(&mut self, cx: i32, cy: i32) {
        for y in cy - 1..=cy + 1 {
            for x in cx - 1..=cx + 1 {
                let Some(Some(c)) = self.map.index(x, y).map(|k| &self.map.chunks[k]) else { continue };
                for &l in &c.levels {
                    self.levels[l as usize].moved = true;
                }
            }
        }
        self.moved = true;
    }

    /// The grid moves over the map: chunks left outside go.
    fn scroll(&mut self, dx: i32, dy: i32) {
        let (w, h) = (self.map.w, self.map.h);
        let mut old = std::mem::take(&mut self.map.chunks);
        let slot = |x: i32, y: i32| (x >= 0 && x < w && y >= 0 && y < h).then(|| (y * w + x) as usize);
        self.map.chunks = (0..h.max(0))
            .flat_map(|y| (0..w.max(0)).map(move |x| (x, y)))
            .map(|(x, y)| slot(x + dx, y + dy).and_then(|k| old[k].take()))
            .collect();
        self.map.x += dx;
        self.map.y += dy;
        for c in old.into_iter().flatten() {
            let (cx, cy) = (c.wx - self.map.x, c.wy - self.map.y);
            self.drop_chunk(c);
            self.mark_moved(cx, cy);
        }
        self.moved = true;
        self.map.full_dirty = true;
    }

    fn teleport(&mut self, x: i32, y: i32) {
        for i in 0..self.map.chunks.len() {
            if let Some(c) = self.map.chunks[i].take() {
                self.drop_chunk(c);
            }
        }
        self.map.x = x;
        self.map.y = y;
        self.moved = true;
        self.map.full_dirty = true;
    }

    /// `LightingChunkMap::setChunk`.
    fn set_chunk(&mut self, chunk: ChunkUpdate, updated: &[bool; NUM_LEVELS]) {
        let cx = chunk.wx.wrapping_sub(self.map.x);
        let cy = chunk.wy.wrapping_sub(self.map.y);
        let Some(k) = self.map.index(cx, cy) else {
            chunk.levels.into_iter().flatten().for_each(|s| self.drop_shape(s));
            return;
        };
        let mut old = self.map.chunks[k].take();
        let mut levels = Vec::with_capacity(chunk.levels.len());
        for (z, sent) in (chunk.min..).zip(chunk.levels) {
            let before = old.as_mut().filter(|o| o.min <= z && z <= o.max).map_or(NONE, |o| std::mem::replace(&mut o.levels[(z - o.min) as usize], NONE));
            if before == NONE {
                let shape = sent.unwrap_or_else(|| self.new_shape());
                levels.push(self.new_level(shape, chunk.wx, chunk.wy, z));
                continue;
            }
            levels.push(before);
            if !updated[z as usize & 63] {
                sent.into_iter().for_each(|s| self.drop_shape(s));
                continue;
            }
            let mut shape = sent.unwrap_or_else(|| self.new_shape());
            let back = self.back;
            let l = &mut self.levels[before as usize];
            if shape.keep == 0 {
                std::mem::swap(&mut l.shape, &mut shape);
            } else {
                l.shape.take_over(&shape);
            }
            l.reshaped();
            let there = l.there;
            let lit = &mut l.lit[back];
            // Where there was no square nothing was seen.
            lit.seen &= there;
            lit.can &= there;
            lit.could &= there;
            l.written = true;
            self.drop_shape(shape);
        }
        let done = old.as_ref().is_some_and(|o| o.done);
        for id in old.into_iter().flat_map(|o| o.levels).filter(|&l| l != NONE) {
            self.drop_level(id);
        }
        self.map.chunks[k] = Some(Chunk { wx: chunk.wx, wy: chunk.wy, min: chunk.min, max: chunk.max, levels, done });
        self.mark_moved(cx, cy);
    }

    // ---------------------------------------------------------------
    // applyMapChanges

    /// `LightingState::applyMapChanges`: applies the handed-over queue.
    pub fn apply_map_changes(&mut self, g: &mut Globals) {
        self.map.full_dirty = false;
        self.frames = 0;
        self.catch_up();
        let mut any_chunk = false;
        let mut lights_change: Option<(Vec<usize>, Vec<usize>)> = None;
        let pending = std::mem::take(&mut self.pending);
        for change in pending {
            match change {
                MapChange::Left => self.scroll(-1, 0),
                MapChange::Right => self.scroll(1, 0),
                MapChange::Up => self.scroll(0, -1),
                MapChange::Down => self.scroll(0, 1),
                MapChange::Teleport { x, y } => self.teleport(x, y),
                MapChange::Lights { add, remove } => lights_change = Some((add, remove)),
                MapChange::EndFrame(ef) => {
                    self.sky = ef.sky;
                    g.rgb_mod = [ef.rmod, ef.gmod, ef.bmod];
                    if !self.cache_cleared {
                        self.cache_cleared = ef.cache_cleared;
                    }
                    if ef.light_source_update > 30.0 {
                        self.light_source_update = ef.light_source_update;
                    }
                    if ef.max_player == self.player {
                        self.frames = ef.frames;
                    }
                }
                MapChange::Player(c) => {
                    self.chr = Some(c);
                }
                MapChange::Chunk { chunk, updated } => {
                    self.set_chunk(*chunk, &updated);
                    any_chunk = true;
                }
            }
        }
        self.ox = self.map.x << 3;
        self.oy = self.map.y << 3;
        if self.map.full_dirty {
            self.cache_cleared = true;
        }
        if let Some((add, remove)) = lights_change {
            for l in remove {
                self.lights.retain(|&x| x != l);
                g.lights[l].added[self.player as usize] = false;
                self.light_source_update = 100.0;
            }
            for l in add {
                self.lights.push(l);
                self.light_source_update = 100.0;
            }
        }
        let any_temp = self.lights.iter().any(|&l| g.lights[l].life_max > 0 && g.lights[l].life > 0);
        self.lights_changed =
            self.temp_lights_changed || any_temp || !(self.light_source_update <= 30.0) || any_chunk;
        if self.moved {
            self.lay_out();
        }
        self.chr_square = self.chr.as_ref().and_then(|c| {
            let (x, y, z) = (c.x as i32, c.y as i32, c.z as i32);
            self.get_square(x, y, z)
        });
    }

    /// The back light becomes the front one where that one is newer.
    fn catch_up(&mut self) {
        let back = self.back;
        for &id in &self.all {
            let l = &mut self.levels[id as usize];
            if l.behind {
                l.behind = false;
                let [a, b] = &mut l.lit;
                if back == 0 {
                    a.copy(b);
                } else {
                    b.copy(a);
                }
            }
        }
    }

    /// Lays the levels out again after the map changed, and works out what
    /// they get from those around them.
    fn lay_out(&mut self) {
        self.moved = false;
        self.map.lay_out();
        self.all.clear();
        self.all.extend(self.map.chunks.iter().flatten().flat_map(|c| &c.levels));
        for k in 0..self.all.len() {
            let id = self.all[k];
            let l = &self.levels[id as usize];
            if !l.moved {
                continue;
            }
            let (cx, cy, z) = (l.wx - self.map.x, l.wy - self.map.y, l.z);
            let links = nb::STEP.map(|(dx, dy, dz)| self.map.level(cx + dx, cy + dy, z + dz));
            self.levels[id as usize].links = links;
            self.link(id);
        }
    }

    // ---------------------------------------------------------------
    // The update

    /// `LightingState::DoLightingUpdateNew`. Returns whether there was a
    /// character to compute for.
    pub fn do_lighting_update(&mut self, g: &mut Globals) -> bool {
        let Some(chr) = self.chr.as_deref().copied() else { return false };
        let pos = [fastfloor(chr.x), fastfloor(chr.y), fastfloor(chr.z)];
        if self.cache_cleared || self.last_square != pos {
            self.last_square = pos;
            self.forget_sight();
            self.cache_cleared = false;
        }
        self.look(&chr);

        if self.lights_changed {
            self.update_light_source(g);
            self.light_source_update = 0.0;
        }
        for &l in &self.lights {
            let light = &mut g.lights[l];
            if light.life_max > 0 && light.life > 0 {
                let v = light.life.wrapping_sub(self.frames);
                light.life = v.max(0);
                self.temp_lights_changed = true;
            }
        }
        if self.dirty_global || self.temp_lights_changed || self.lights_changed {
            self.calculate_full_lighting();
        }
        self.add_torch_lighting(g);
        self.colour(&chr);
        for c in self.map.chunks.iter_mut().flatten() {
            c.done = true;
        }
        true
    }

    /// `ResultLevel::swap` for the computed levels and the chunk `done`
    /// bytes, done when the main thread picks up a finished update.
    pub fn swap_results(&mut self) {
        let full = self.map.full_dirty;
        let back = self.back;
        for &id in &self.all {
            let l = &mut self.levels[id as usize];
            l.behind = std::mem::take(&mut l.written);
            let changed = std::mem::take(&mut l.changed);
            l.dirty |= changed;
            l.chunk_dirty |= full || changed != 0;
            if full {
                // Everything is read again. Of what reading gives only the
                // squares just ahead of the player, which count as visible
                // when they are in line of sight, and the light lists can
                // be other than when they last changed.
                let lit = &l.lit[back];
                l.dirty |= lit.could & !lit.can | lit.statics.any | lit.torches.any;
            }
        }
        self.back ^= 1;
        self.front_o = (self.ox, self.oy);
        for (done, c) in self.map.done.iter_mut().zip(&self.map.chunks) {
            *done = c.as_ref().map_or(0, |c| u8::from(c.done));
        }
        self.visible_rooms.clone_from(&self.visible_rooms_work);
        self.update_counter = if self.update_counter >= -1 { self.update_counter.wrapping_add(1) } else { 0 };
        self.done = false;
    }
}
