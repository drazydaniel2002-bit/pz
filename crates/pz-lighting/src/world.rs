//! The lighting world: chunks of levels of 64 squares, and the grid of
//! chunks a state covers (`LightingSquare`, `LightingChunk`/`ChunkLevel`,
//! `LightingChunkMap`).
//!
//! What the library keeps per square lies here per level, a mask of 64 bits
//! for each yes-or-no and an array for each value: most of the passes of an
//! update then look at whole levels instead of squares, and levels where
//! nothing changed are not looked at at all.

use crate::model::{flags, ObjectKind, ResultLights, Transmission, NUM_LEVELS};

/// A level in its state's slab. 0 is no level: an empty one that is never
/// written, so that looking past the edge needs no question.
pub(crate) type LevelId = u32;
pub(crate) const NONE: LevelId = 0;

/// A square: its level times 64, plus `x + y * 8` within it.
pub(crate) type SqId = u32;

#[inline]
pub(crate) fn sq_id(level: LevelId, i: usize) -> SqId {
    level * 64 + i as u32
}

#[inline]
pub(crate) fn split(id: SqId) -> (usize, usize) {
    ((id >> 6) as usize, (id & 63) as usize)
}

/// Neighbour slots, in the order of the native neighbour pointers.
pub(crate) mod nb {
    pub const W: usize = 0;
    pub const NW: usize = 1;
    pub const N: usize = 2;
    pub const NE: usize = 3;
    pub const E: usize = 4;
    pub const SE: usize = 5;
    pub const S: usize = 6;
    pub const SW: usize = 7;
    pub const UP: usize = 8;
    pub const DOWN: usize = 9;

    /// `(dx, dy, dz)` of each slot.
    pub const STEP: [(i32, i32, i32); 10] =
        [(-1, 0, 0), (-1, -1, 0), (0, -1, 0), (1, -1, 0), (1, 0, 0), (1, 1, 0), (0, 1, 0), (-1, 1, 0), (0, 0, 1), (0, 0, -1)];
}

/// Edge slots of [`Shape::trans`] and [`Level::open`].
pub(crate) mod edge {
    pub const W: usize = 0;
    pub const N: usize = 1;
    pub const E: usize = 2;
    pub const S: usize = 3;
}

/// Bit of [`Shape::flags`] of a square that is there.
pub(crate) const THERE: u16 = 1 << 15;

const COL0: u64 = 0x0101_0101_0101_0101;
const COL7: u64 = COL0 << 7;

/// For each square of a level the bit of its west neighbour: `m` is the
/// level's mask and `other` that of the level to the west.
#[inline]
pub(crate) fn west(m: u64, other: u64) -> u64 {
    (m << 1) & !COL0 | (other >> 7) & COL0
}
#[inline]
pub(crate) fn east(m: u64, other: u64) -> u64 {
    (m >> 1) & !COL7 | (other << 7) & COL7
}
#[inline]
pub(crate) fn north(m: u64, other: u64) -> u64 {
    m << 8 | other >> 56
}
#[inline]
pub(crate) fn south(m: u64, other: u64) -> u64 {
    m >> 8 | other << 56
}

/// The set bits of a mask.
pub(crate) fn bits(mut m: u64) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        (m != 0).then(|| {
            let i = m.trailing_zeros() as usize;
            m &= m - 1;
            i
        })
    })
}

/// A light-blocking object of a level (`squareAdd*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Object {
    /// The square it is attached to.
    pub at: u8,
    pub kind: ObjectKind,
    pub flags: u16,
}

/// What the main thread told about the squares of a level.
#[derive(Clone, Debug)]
pub(crate) struct Shape {
    /// Of one on its way from the main thread: the squares it says nothing
    /// about, which stay as they are.
    pub keep: u64,
    /// The packed flags of each square, with [`THERE`].
    pub flags: [u16; 64],
    pub vision: [u32; 64],
    /// The room of each square, -1 for none. Without the array there is no
    /// room at all.
    pub rooms: Option<Box<[i64; 64]>>,
    /// W, N, E, S of each square. Without the array no edge lets any
    /// light through.
    pub trans: Option<Box<[[Transmission; 4]; 64]>>,
    /// In the order they were added.
    pub objects: Vec<Object>,
}

impl Shape {
    pub fn new() -> Shape {
        Shape { keep: 0, flags: [0; 64], vision: [0; 64], rooms: None, trans: None, objects: Vec::new() }
    }

    pub fn clear(&mut self) {
        self.keep = 0;
        self.flags = [0; 64];
        self.vision = [0; 64];
        self.rooms = None;
        self.trans = None;
        self.objects.clear();
    }

    /// The mask of the squares with a flag.
    pub fn with(&self, flag: u16) -> u64 {
        let bit = flag.trailing_zeros();
        self.flags.iter().enumerate().fold(0, |m, (i, f)| m | u64::from(f >> bit & 1) << i)
    }

    /// Leaves a square as if there was none.
    pub fn remove(&mut self, i: usize) {
        self.flags[i] = 0;
        self.vision[i] = 0;
        self.set_room(i, -1);
        self.set_trans(i, [Transmission::NONE; 4]);
        self.objects.retain(|o| usize::from(o.at) != i);
    }

    /// Takes the squares of another that it does not leave as they were.
    pub fn take_over(&mut self, new: &Shape) {
        for i in bits(!new.keep) {
            self.flags[i] = new.flags[i];
            self.vision[i] = new.vision[i];
            self.set_room(i, new.room(i));
            self.set_trans(i, new.trans.as_ref().map_or([Transmission::NONE; 4], |t| t[i]));
        }
        self.objects.retain(|o| new.keep >> o.at & 1 != 0);
        self.objects.extend(new.objects.iter().copied());
    }

    pub fn room(&self, i: usize) -> i64 {
        self.rooms.as_ref().map_or(-1, |r| r[i])
    }

    pub fn set_room(&mut self, i: usize, room: i64) {
        if let Some(r) = &mut self.rooms {
            r[i] = room;
        } else if room != -1 {
            let mut r = Box::new([-1; 64]);
            r[i] = room;
            self.rooms = Some(r);
        }
    }

    pub fn trans(&self, i: usize, edge: usize) -> Transmission {
        self.trans.as_ref().map_or(Transmission::NONE, |t| t[i][edge])
    }

    pub fn set_trans(&mut self, i: usize, t: [Transmission; 4]) {
        if let Some(own) = &mut self.trans {
            own[i] = t;
        } else if t != [Transmission::NONE; 4] {
            let mut own = Box::new([[Transmission::NONE; 4]; 64]);
            own[i] = t;
            self.trans = Some(own);
        }
    }
}

/// The light of a level: what the getters read. Each level has two, the
/// front one they read and the back one the update writes.
#[derive(Clone, Debug)]
pub(crate) struct Lit {
    /// Seen at some point; in the cone; in line of sight.
    pub seen: u64,
    pub can: u64,
    pub could: u64,
    /// Propagated sun/sky light, r, g, b, 0.
    pub sun: [[u8; 4]; 64],
    /// The square colour, r, g, b, 0.
    pub rgb: [[u8; 4]; 64],
    /// The darkness of each square, an index into [`crate::color::DARK`].
    pub dark: [u8; 64],
    /// Final vertex colours `0xFFbbggrr`.
    pub vert: [[u32; 8]; 64],
    pub statics: Lists,
    pub torches: Lists,
}

impl Lit {
    fn new() -> Lit {
        Lit {
            seen: 0,
            can: 0,
            could: 0,
            sun: [[0; 4]; 64],
            rgb: [[0; 4]; 64],
            dark: [0; 64],
            vert: [[0; 8]; 64],
            statics: Lists::default(),
            torches: Lists::default(),
        }
    }

    pub fn light_count(&self, i: usize) -> i32 {
        self.torches.count(i).wrapping_add(self.statics.count(i))
    }

    /// Takes over everything of another one.
    pub fn copy(&mut self, o: &Lit) {
        (self.seen, self.can, self.could) = (o.seen, o.can, o.could);
        self.sun = o.sun;
        self.rgb = o.rgb;
        self.dark = o.dark;
        self.vert = o.vert;
        self.statics.copy(&o.statics);
        self.torches.copy(&o.torches);
    }
}

/// The light lists of a level's squares. Most levels have none.
#[derive(Clone, Debug, Default)]
pub(crate) struct Lists {
    /// The squares with a light.
    pub any: u64,
    lists: Option<Box<[ResultLights; 64]>>,
}

impl Lists {
    pub fn get(&self, i: usize) -> Option<&ResultLights> {
        match &self.lists {
            Some(l) if self.any >> i & 1 != 0 => Some(&l[i]),
            _ => None,
        }
    }

    pub fn count(&self, i: usize) -> i32 {
        self.get(i).map_or(0, |l| l.count)
    }

    /// Lets `f` add to a list, which returns whether it did.
    pub fn add(&mut self, i: usize, f: impl FnOnce(&mut ResultLights) -> bool) -> bool {
        let l = &mut self.lists.get_or_insert_with(|| Box::new([ResultLights::default(); 64]))[i];
        if self.any >> i & 1 == 0 {
            l.count = 0;
        }
        let added = f(l);
        self.any |= u64::from(l.count > 0) << i;
        added
    }

    /// Empties every list, and forgets the room they took once they have
    /// been empty for a while.
    pub fn clear(&mut self) {
        if self.any == 0 {
            self.lists = None;
        }
        self.any = 0;
    }

    fn copy(&mut self, o: &Lists) {
        self.any = o.any;
        match (&mut self.lists, &o.lists) {
            (Some(a), Some(b)) => bits(o.any).for_each(|i| a[i] = b[i]),
            (a, b) => *a = if o.any == 0 { None } else { b.clone() },
        }
    }
}

/// One level of a chunk.
#[derive(Clone, Debug)]
pub(crate) struct Level {
    pub shape: Box<Shape>,
    /// World chunk coordinates and native level.
    pub wx: i32,
    pub wy: i32,
    pub z: i32,

    // Of the shape.
    pub there: u64,
    pub w: u64,
    pub n: u64,
    pub e: u64,
    pub s: u64,
    pub up: u64,
    pub down: u64,
    pub open_air: u64,
    pub elevated: u64,
    /// The seen flag the squares came with.
    pub came_seen: u64,
    pub in_room: u64,
    /// Squares with any [`Shape::objects`].
    pub with_objects: u64,
    /// Per edge, the squares that let some light through theirs.
    pub lets: [u64; 4],

    // Of the shapes around too: worked out again when one of them changes.
    pub links: [LevelId; 10],
    /// Per edge, the squares with a neighbour there and the edge open (an
    /// edge is open when either side sees through it).
    pub open: [u64; 4],
    /// Whose colours reach each corner of a square, see
    /// [`crate::color::corner_reach`].
    pub reach: [u16; 64],
    /// Per square a bit for each neighbour (as in the vision matrix):
    /// whether `testVisionAdjacent` is known, and says no.
    pub sight_known: [u32; 64],
    pub sight_blocked: [u32; 64],
    /// All of the above is to be worked out again.
    pub moved: bool,

    /// Squares whose line of sight is known since the last time the cache
    /// was cleared.
    pub resolved: u64,
    /// Squares that came since the last update.
    pub fresh: u64,

    pub lit: [Lit; 2],
    /// The colours maxed with those below and above (`CalcMaxLightInfo`),
    /// r, g, b, 0 each.
    pub max: [[u8; 8]; 64],

    // The update at work.
    /// The back light is still that of the update before the last.
    pub behind: bool,
    /// Something of the back light was written.
    pub written: bool,
    pub recolor: bool,
    /// Some torch reached it.
    pub torch: bool,
    /// The colour of some square changed.
    pub coloured: bool,
    /// Squares whose [`Self::max`] changed.
    pub max_changed: u64,
    /// Squares whose light changed in this update, and since they were read.
    pub changed: u64,
    pub dirty: u64,
    pub chunk_dirty: bool,
}

impl Level {
    pub fn new(shape: Box<Shape>, wx: i32, wy: i32, z: i32) -> Level {
        let mut l = Level {
            shape,
            wx,
            wy,
            z,
            there: 0,
            w: 0,
            n: 0,
            e: 0,
            s: 0,
            up: 0,
            down: 0,
            open_air: 0,
            elevated: 0,
            came_seen: 0,
            in_room: 0,
            with_objects: 0,
            lets: [0; 4],
            links: [NONE; 10],
            open: [0; 4],
            reach: [0; 64],
            sight_known: [0; 64],
            sight_blocked: [0; 64],
            moved: true,
            resolved: 0,
            fresh: 0,
            lit: [Lit::new(), Lit::new()],
            max: [[0; 8]; 64],
            behind: false,
            written: false,
            recolor: false,
            torch: false,
            coloured: false,
            max_changed: 0,
            changed: 0,
            // Arrays that were never written are dirty.
            dirty: !0,
            chunk_dirty: true,
        };
        l.reshaped();
        l
    }

    /// The masks of a new shape. All its squares are new.
    pub fn reshaped(&mut self) {
        let s = &self.shape;
        self.there = s.with(THERE);
        self.w = s.with(flags::W);
        self.n = s.with(flags::N);
        self.e = s.with(flags::E);
        self.s = s.with(flags::S);
        self.up = s.with(flags::UP);
        self.down = s.with(flags::DOWN);
        self.open_air = s.with(flags::OPEN_AIR);
        self.elevated = s.with(flags::ELEVATED);
        self.came_seen = s.with(flags::SEEN);
        self.in_room = s.rooms.as_ref().map_or(0, |r| r.iter().enumerate().fold(0, |m, (i, r)| m | u64::from(*r != -1) << i));
        self.with_objects = s.objects.iter().fold(0, |m, o| m | 1 << o.at);
        self.lets = std::array::from_fn(|e| {
            s.trans.as_ref().map_or(0, |t| t.iter().enumerate().fold(0, |m, (i, t)| m | u64::from(!(t[e].intensity <= 0.0)) << i))
        });
        self.fresh = self.there;
        self.resolved = 0;
    }

    /// Squares that are open to the sky and outdoors.
    pub fn outdoors(&self) -> u64 {
        self.there & self.open_air & !self.in_room
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Chunk {
    pub wx: i32,
    pub wy: i32,
    pub min: i32,
    pub max: i32,
    /// `levels[z - min]`.
    pub levels: Vec<LevelId>,
    /// Lighting has been computed at least once.
    pub done: bool,
}

/// A chunk on its way from the main thread.
#[derive(Debug)]
pub(crate) struct ChunkUpdate {
    pub wx: i32,
    pub wy: i32,
    pub min: i32,
    pub max: i32,
    /// `levels[z - min]`, those that were sent.
    pub levels: Vec<Option<Box<Shape>>>,
}

impl ChunkUpdate {
    pub fn new(wx: i32, wy: i32) -> ChunkUpdate {
        ChunkUpdate { wx, wy, min: 32, max: 32, levels: vec![None] }
    }

    pub fn has(&self, z: i32) -> bool {
        self.min <= z && z <= self.max
    }

    pub fn slot(&mut self, z: i32) -> &mut Option<Box<Shape>> {
        &mut self.levels[(z - self.min) as usize]
    }

    /// `LightingChunk::setMinMaxLevel`: keeps the levels inside the new
    /// range and returns the others.
    #[allow(clippy::vec_box)]
    pub fn set_range(&mut self, min: i32, max: i32) -> Vec<Box<Shape>> {
        if (self.min, self.max) == (min, max) {
            return Vec::new();
        }
        let mut old = std::mem::take(&mut self.levels);
        let first = self.min;
        self.levels = (min..=max).map(|z| old.get_mut((z.wrapping_sub(first)) as usize).and_then(Option::take)).collect();
        (self.min, self.max) = (min, max);
        old.into_iter().flatten().collect()
    }
}

/// The grid of chunks a state covers (`LightingChunkMap`).
#[derive(Clone, Debug)]
pub(crate) struct ChunkMap {
    /// World chunk coordinates of the top-left chunk.
    pub x: i32,
    pub y: i32,
    /// Size in chunks.
    pub w: i32,
    pub h: i32,
    /// `chunks[cy * w + cx]`.
    pub chunks: Vec<Option<Chunk>>,
    /// Per chunk `done` flags as of the last hand-off, `[cy * w + cx]`.
    pub done: Vec<u8>,
    /// Set by scrolling or teleporting: every square may have changed.
    pub full_dirty: bool,
    /// Levels `first..first + tall`, all chunks of a level together.
    grid: Vec<LevelId>,
    pub first: i32,
    pub tall: i32,
}

impl ChunkMap {
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> ChunkMap {
        let n = (w.max(0) * h.max(0)) as usize;
        ChunkMap {
            x,
            y,
            w,
            h,
            chunks: (0..n).map(|_| None).collect(),
            done: vec![0; n],
            full_dirty: false,
            grid: Vec::new(),
            first: NUM_LEVELS as i32 / 2,
            tall: 0,
        }
    }

    /// The slot of a chunk of the grid.
    pub fn index(&self, cx: i32, cy: i32) -> Option<usize> {
        (cx >= 0 && cx < self.w && cy >= 0 && cy < self.h).then(|| (cy * self.w + cx) as usize)
    }

    /// Lays the grid of levels out again.
    pub fn lay_out(&mut self) {
        let chunks = self.chunks.iter().flatten().filter(|c| c.min <= c.max);
        // Level 32 is always counted, as the native update does.
        let ground = NUM_LEVELS as i32 / 2;
        let (lo, hi) = chunks.fold((ground, ground), |(lo, hi), c| (lo.min(c.min), hi.max(c.max)));
        (self.first, self.tall) = (lo, hi - lo + 1);
        self.grid.clear();
        self.grid.resize(self.chunks.len() * self.tall as usize, NONE);
        let n = self.chunks.len();
        for (k, c) in self.chunks.iter().enumerate() {
            let Some(c) = c else { continue };
            for (z, &l) in (c.min..).zip(&c.levels) {
                self.grid[(z - lo) as usize * n + k] = l;
            }
        }
    }

    /// The levels at `z` of every chunk, `[cy * w + cx]`.
    pub fn plane(&self, z: i32) -> &[LevelId] {
        let n = self.chunks.len();
        let k = z.wrapping_sub(self.first);
        if k < 0 || k >= self.tall {
            return &[];
        }
        &self.grid[k as usize * n..][..n]
    }

    /// The level at `z` of a chunk of the grid.
    #[inline]
    pub fn level(&self, cx: i32, cy: i32, z: i32) -> LevelId {
        let k = z.wrapping_sub(self.first);
        if cx < 0 || cx >= self.w || cy < 0 || cy >= self.h || k < 0 || k >= self.tall {
            return NONE;
        }
        self.grid[k as usize * self.chunks.len() + (cy * self.w + cx) as usize]
    }
}
