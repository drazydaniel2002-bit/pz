//! `ReCalculateAll` for a whole chunk: the collide, path and vision bits
//! between every square and its neighbours.
//!
//! Each pair of squares takes [`IsoGridSquare::calculate_collide`] twice
//! and [`IsoGridSquare::calculate_vision_blocked`] once per way, and those
//! look at five or six squares more: through the cell it was over half of
//! what loading the map costs. Here the flags they read are laid out in a
//! box around the chunk, each square's looked up once, and each way between
//! two squares is worked out once (the original's walk meets it up to four
//! times, always with the same result: only the squares' properties count).

use std::cell::{Cell, OnceCell};

use super::{IsoCell, IsoDirections, IsoGridSquare};
use crate::chunk::{IsoChunk, MAX_LEVEL, MIN_LEVEL};
use crate::meta_grid::IsoMetaGrid;
use crate::sprite::{IsoFlagType, IsoObjectType, IsoSpriteManager};
use crate::SquareRef;

/// What the matrices depend on of a square.
#[derive(Clone, Copy, Debug)]
struct Look {
    x: i32,
    y: i32,
    z: i32,
    flags: [u64; 2],
    types: u64,
    /// `TreatAsSolidFloor()`.
    solid_floor: bool,
    /// The sloped surface's direction, and its lowest and highest height.
    slope: Option<(IsoDirections, i32, i32)>,
    /// `getStairs()`.
    stairs: Option<IsoObjectType>,
    /// An opaque floor with nothing on it that counts, as most squares are:
    /// see [`Area::way`].
    plain: bool,
}

impl Look {
    fn at(sq: &IsoGridSquare, m: &IsoSpriteManager) -> Look {
        // The square's properties may have changed (`ReCalculateAll` clears
        // it too).
        sq.solid_floor_cache.set(None);
        let mut look = Look {
            x: sq.x,
            y: sq.y,
            z: sq.z,
            flags: sq.properties.flags().into(),
            types: sq.has_types,
            solid_floor: sq.treat_as_solid_floor(m),
            slope: sq.sloped_surface_direction.map(|d| {
                (
                    d,
                    sq.surface.sloped_surface_height_min,
                    sq.surface.sloped_surface_height_max,
                )
            }),
            stairs: sq.get_stairs(m),
            plain: false,
        };
        let f = &m.tables.flag;
        let counts = [
            f.solid,
            f.solidtrans,
            f.water,
            f.trans,
            f.transparentFloor,
            f.noStart,
            f.blocksight,
            f.collideN,
            f.collideW,
            f.windowN,
            f.windowW,
        ];
        look.plain = look.has(f.solidfloor)
            && look.slope.is_none()
            && look.stairs.is_none()
            && !counts.into_iter().any(|flag| look.has(flag));
        look
    }

    fn has(&self, flag: IsoFlagType) -> bool {
        let i = flag.index();
        self.flags[usize::from(i >= 64)] & (1 << (i & 63)) != 0
    }

    fn has_type(&self, ty: IsoObjectType) -> bool {
        self.types & (1 << (ty.index() & 63)) != 0
    }

    /// `getSlopedSurfaceHeight(edge)`.
    fn slope_height(&self, edge: IsoDirections) -> f32 {
        match self.slope {
            None => 0.0,
            Some((d, _, max)) if d == edge => max as f32 / 100.0,
            Some((d, min, _)) if d.rot180() == edge => min as f32 / 100.0,
            Some(_) => -1.0,
        }
    }

    /// `hasSlopedSurfaceToLevelAbove(dir)`.
    fn slopes_up(&self, dir: IsoDirections) -> bool {
        self.slope.is_some() && self.slope_height(dir) == 1.0
    }
}

/// The bits worked out of a square's matrices, which ones, and which of
/// them are to be written.
#[derive(Clone, Copy, Default)]
struct Bits {
    known: i32,
    wanted: i32,
    collide: i32,
    path: i32,
    vision: i32,
}

/// The bits of one way between two squares.
#[derive(Clone, Copy)]
struct Blocked {
    collide: bool,
    path: bool,
    vision: bool,
}

/// The squares of a chunk, and those around it unless `alone`.
pub(super) struct Area<'a> {
    m: &'a IsoSpriteManager,
    chunks: [Option<&'a IsoChunk>; 9],
    /// The least coordinates of the box, and its size.
    min: (i32, i32, i32),
    size: (i32, i32, i32),
    /// The chunk's own least coordinates.
    origin: (i32, i32),
    looks: Vec<OnceCell<Option<Look>>>,
    bits: Vec<Cell<Bits>>,
}

type Pos = (i32, i32, i32);

impl<'a> Area<'a> {
    /// The chunk by itself (`IsoChunk.ChunkGetter`).
    pub fn alone(chunk: &'a IsoChunk, m: &'a IsoSpriteManager) -> Self {
        let mut chunks = [None; 9];
        chunks[4] = Some(chunk);
        Self::new(chunk, chunks, 0, chunk.min_level, chunk.max_level, m)
    }

    /// The chunk at `(wx, wy)` in its cell, from level `min` to `max`.
    pub fn in_cell(
        cell: &'a IsoCell,
        wx: i32,
        wy: i32,
        min: i32,
        max: i32,
        m: &'a IsoSpriteManager,
    ) -> Self {
        let chunks = std::array::from_fn(|i| {
            cell.chunks
                .get(&(wx + i as i32 % 3 - 1, wy + i as i32 / 3 - 1))
        });
        // The pairs reach two squares and a level away, and look one more.
        Self::new(&cell.chunks[&(wx, wy)], chunks, 3, min - 2, max + 1, m)
    }

    fn new(
        chunk: &IsoChunk,
        chunks: [Option<&'a IsoChunk>; 9],
        margin: i32,
        min: i32,
        max: i32,
        m: &'a IsoSpriteManager,
    ) -> Self {
        let origin = (chunk.wx * 8, chunk.wy * 8);
        let size = (8 + 2 * margin, 8 + 2 * margin, (max - min + 1).max(0));
        let count = (size.0 * size.1 * size.2) as usize;
        Area {
            m,
            chunks,
            min: (origin.0 - margin, origin.1 - margin, min),
            size,
            origin,
            looks: vec![OnceCell::new(); count],
            bits: vec![Cell::default(); count],
        }
    }

    fn index(&self, (x, y, z): Pos) -> Option<usize> {
        let (x, y, z) = (x - self.min.0, y - self.min.1, z - self.min.2);
        let inside = (0..self.size.0).contains(&x)
            && (0..self.size.1).contains(&y)
            && (0..self.size.2).contains(&z);
        inside.then(|| ((z * self.size.1 + y) * self.size.0 + x) as usize)
    }

    fn square(&self, (x, y, z): Pos) -> Option<SquareRef> {
        let (x, y) = (x - self.origin.0, y - self.origin.1);
        let (cx, cy) = (x.div_euclid(8) + 1, y.div_euclid(8) + 1);
        if !(0..3).contains(&cx) || !(0..3).contains(&cy) {
            return None;
        }
        self.chunks[(cy * 3 + cx) as usize]?.get_grid_square(x.rem_euclid(8), y.rem_euclid(8), z)
    }

    fn get(&self, at: Pos) -> Option<&Look> {
        let Some(i) = self.index(at) else {
            debug_assert!(self.square(at).is_none(), "{at:?} is not in the box");
            return None;
        };
        self.looks[i]
            .get_or_init(|| self.square(at).map(|sq| Look::at(&sq.borrow(), self.m)))
            .as_ref()
    }

    /// Whether there is a square.
    pub fn has(&self, at: Pos) -> bool {
        self.get(at).is_some()
    }

    /// Both ways between two squares, if both are there.
    pub fn pair(&self, a: Pos, b: Pos) {
        if let (Some(a), Some(b)) = (self.get(a), self.get(b)) {
            self.both(a, b);
        }
    }

    fn both(&self, a: &Look, b: &Look) {
        self.way(a, b);
        self.way(b, a);
    }

    fn way(&self, a: &Look, b: &Look) {
        let bits = &self.bits[self.index((a.x, a.y, a.z)).expect("a square of the box")];
        let bit = Self::bit(a, b);
        let mut now = bits.get();
        if now.wanted & bit == 0 {
            now.wanted |= bit;
            bits.set(now);
            self.between(a, b);
        }
    }

    /// The matrices' bit of `a` for `b`.
    fn bit(a: &Look, b: &Look) -> i32 {
        1 << ((1 + b.x - a.x) + (1 + b.y - a.y) * 3 + (1 + b.z - a.z) * 9)
    }

    /// Whether `a` cannot walk, plan a path and see to `b`.
    fn between(&self, a: &Look, b: &Look) -> Blocked {
        let bits = &self.bits[self.index((a.x, a.y, a.z)).expect("a square of the box")];
        let bit = Self::bit(a, b);
        let was = bits.get();
        if was.known & bit != 0 {
            let on = |matrix: i32| matrix & bit != 0;
            return Blocked {
                collide: on(was.collide),
                path: on(was.path),
                vision: on(was.vision),
            };
        }
        let plain = |x, y| self.get((x, y, a.z)).is_some_and(|s| s.plain);
        let all = |on| Blocked {
            collide: on,
            path: on,
            vision: on,
        };
        let blocked = if a.plain && b.plain && a.z != b.z {
            // A floor between them.
            all(true)
        } else if a.plain
            && b.plain
            && (a.x == b.x || a.y == b.y || plain(a.x, b.y) && plain(b.x, a.y))
        {
            // Nothing between them.
            all(false)
        } else {
            Blocked {
                collide: self.collides(a, b, false),
                path: self.collides(a, b, true),
                vision: self.hides(a, b),
            }
        };
        let set = |on: bool| if on { bit } else { 0 };
        let mut now = bits.get();
        now.known |= bit;
        now.collide |= set(blocked.collide);
        now.path |= set(blocked.path);
        now.vision |= set(blocked.vision);
        bits.set(now);
        blocked
    }

    /// `RecalcAllWithNeighbours(true)` of every square of the chunk.
    pub fn whole(&self, meta: &IsoMetaGrid) {
        let (x0, y0) = self.origin;
        let squares = (self.min.2..self.min.2 + self.size.2)
            .flat_map(|z| (0..64).map(move |i| (x0 + i % 8, y0 + i / 8, z)));
        if !meta.is_valid_square(x0, y0) {
            squares.for_each(|at| self.neighbours(at, meta));
            return;
        }
        for (x, y, z) in squares {
            let Some(sq) = self.get((x, y, z)) else {
                continue;
            };
            // The other half of the neighbours are before this one, and had
            // their turn with it. So do the corner pairs.
            for to in 14..27 {
                if let Some(n) = self.get((x + to % 3 - 1, y + to / 3 % 3 - 1, z + to / 9 - 1)) {
                    self.both(sq, n);
                }
            }
        }
    }

    /// `RecalcAllWithNeighbours(true)`: the neighbourhood, then the four
    /// corner pairs through `nav`.
    pub fn neighbours(&self, at: Pos, meta: &IsoMetaGrid) {
        let Some(sq) = self.get(at) else { return };
        for x in at.0 - 1..=at.0 + 1 {
            for y in at.1 - 1..=at.1 + 1 {
                if !meta.is_valid_square(x, y) {
                    continue;
                }
                for z in (at.2 - 1).max(MIN_LEVEL)..=(at.2 + 1).min(MAX_LEVEL) {
                    if (x, y, z) == at {
                        continue;
                    }
                    if let Some(n) = self.get((x, y, z)) {
                        self.both(sq, n);
                    }
                }
            }
        }
        let (x, y, z) = at;
        for (dx, dy) in [(-1, -1), (1, -1), (-1, 1), (1, 1)] {
            self.pair((x, y + dy, z), (x + dx, y, z));
        }
    }

    /// Writes what was worked out in the squares.
    pub fn apply(self) {
        for (i, bits) in self.bits.iter().enumerate() {
            let b = bits.get();
            if b.wanted == 0 {
                continue;
            }
            let i = i as i32;
            let (w, h) = (self.size.0, self.size.1);
            let at = (
                self.min.0 + i % w,
                self.min.1 + i / w % h,
                self.min.2 + i / (w * h),
            );
            let Some(sq) = self.square(at) else { continue };
            let mut sq = sq.borrow_mut();
            sq.collide_matrix = sq.collide_matrix & !b.wanted | b.collide & b.wanted;
            sq.path_matrix = sq.path_matrix & !b.wanted | b.path & b.wanted;
            sq.vision_matrix = sq.vision_matrix & !b.wanted | b.vision & b.wanted;
        }
    }

    /// [`IsoGridSquare::is_wall_to`], but for the same square.
    fn wall_between(&self, a: &Look, b: &Look) -> bool {
        let f = &self.m.tables.flag;
        // `isWall` of the square's north and west edges.
        let north = |s: &Look| s.has(f.collideN) && !s.has(f.windowN);
        let west = |s: &Look| s.has(f.collideW) && !s.has(f.windowW);
        let south_of = |s: &Look| self.get((s.x, s.y + 1, s.z)).is_some_and(north);
        let east_of = |s: &Look| self.get((s.x + 1, s.y, s.z)).is_some_and(west);
        a.x > b.x && (west(a) || east_of(b))
            || a.x < b.x && (west(b) || east_of(a))
            || a.y > b.y && (north(a) || south_of(b))
            || a.y < b.y && (north(b) || south_of(a))
    }

    /// `isSlopedSurfaceEdgeBlocked(edge)`.
    fn slope_blocked(&self, s: &Look, edge: IsoDirections) -> bool {
        if s.slope.is_none() {
            return false;
        }
        let (dx, dy) = edge.delta();
        self.get((s.x + dx, s.y + dy, s.z))
            .is_none_or(|n| s.slope_height(edge) != n.slope_height(edge.rot180()))
    }

    /// [`IsoGridSquare::calculate_vision_blocked`].
    fn hides(&self, a: &Look, o: &Look) -> bool {
        let f = &self.m.tables.flag;
        if o.has(f.trans) || a.has(f.trans) {
            return false;
        }
        let opaque_floor = |s: &Look| s.has(f.solidfloor) && !s.has(f.transparentFloor);
        if a.z != o.z {
            let (upper, lower) = if o.z > a.z { (o, a) } else { (a, o) };
            if opaque_floor(upper) || a.has(f.noStart) {
                return true;
            }
            match self.get((lower.x, lower.y, upper.z)) {
                None => return false,
                Some(s) if opaque_floor(s) => return true,
                _ => {}
            }
        }
        let north = |s: &Look| s.has(f.collideN) && !s.has(f.transparentN) && !s.has(f.doorN);
        let west = |s: &Look| s.has(f.collideW) && !s.has(f.transparentW) && !s.has(f.doorW);
        if o.y < a.y && north(a)
            || o.x < a.x && west(a)
            || o.y > a.y && north(o)
            || o.x > a.x && west(o)
        {
            return true;
        }
        if o.has(f.solid) || o.has(f.blocksight) {
            return true;
        }
        if o.x != a.x && o.y != a.y {
            let c = self.get((a.x, o.y, a.z));
            let d = self.get((o.x, a.y, a.z));
            let hidden =
                |s: &Look, corner: Option<&Look>| corner.is_some_and(|c| self.between(s, c).vision);
            return hidden(a, c) || hidden(a, d) || hidden(o, c) || hidden(o, d);
        }
        false
    }

    /// [`IsoGridSquare::calculate_collide`], with neither solid objects nor
    /// `solidtrans` ones left out.
    fn collides(&self, a: &Look, o: &Look, path: bool) -> bool {
        use IsoDirections::*;
        let f = &self.m.tables.flag;
        let ty = &self.m.tables.ty;
        let deep = |s: &Look| s.has(f.water) && s.has(f.solidtrans);
        if deep(a) || deep(o) {
            return true;
        }
        let (dx, dy, dz) = (o.x - a.x, o.y - a.y, o.z - a.z);
        // Up a staircase, onto what stands at its top.
        let up_west = a.has_type(ty.stairsTW) && !path && dx < 0 && dy == 0 && dz == 0;
        let up_north = a.has_type(ty.stairsTN) && !path && dx == 0 && dy < 0 && dz == 0;
        if o.has(f.solid) {
            return !up_west && !up_north;
        }
        if o.has(f.solidtrans) {
            if up_west || up_north {
                return false;
            }
            let south = self.get((o.x, o.y + 1, a.z));
            let east = self.get((o.x + 1, o.y, a.z));
            let hop = |s: &Look| s.has(f.HoppableN) || s.has(f.HoppableW);
            let window_n = |s: &Look| s.has(f.windowN) || s.has(f.WindowN);
            let window_w = |s: &Look| s.has(f.windowW) || s.has(f.WindowW);
            let way_through = hop(o)
                || south.is_some_and(|s| hop(s) || window_n(s))
                || east.is_some_and(|s| hop(s) || window_w(s))
                || window_n(o)
                || window_w(o);
            if !way_through {
                return true;
            }
        }
        let same_level = dz == 0;
        let diagonal = dx != 0 && dy != 0;
        if diagonal && !same_level && path {
            return true;
        }
        if path && dz < 0 && !a.solid_floor {
            return o.has_type(ty.stairsTN) || o.has_type(ty.stairsTW);
        }
        if path
            && same_level
            && (dx > 0 && dy == 0 && o.has(f.windowW)
                || dy > 0 && dx == 0 && o.has(f.windowN)
                || dx < 0 && dy == 0 && a.has(f.windowW)
                || dy < 0 && dx == 0 && a.has(f.windowN))
        {
            return false;
        }
        if dx > 0 && dz < 0 && o.has_type(ty.stairsTW)
            || dy > 0 && dz < 0 && o.has_type(ty.stairsTN)
        {
            return false;
        }
        let (current, target) = (a.stairs, o.stairs);
        let top = |s: Option<IsoObjectType>| s == Some(ty.stairsTN) || s == Some(ty.stairsTW);
        let between_top_and_floor =
            top(current) && target.is_none() || current.is_none() && top(target);
        if same_level && !between_top_and_floor && self.wall_between(a, o) {
            return true;
        }
        if current.is_some() || target.is_some() {
            if let Some(result) = self.stairs_between(a, o, current, target, path) {
                return result;
            }
        }
        if same_level {
            let edge = |d: IsoDirections| {
                !a.slopes_up(d) && (self.slope_blocked(a, d) || self.slope_blocked(o, d.rot180()))
            };
            let towards = match (dx, dy) {
                (0, -1) => Some(N),
                (0, 1) => Some(S),
                (-1, 0) => Some(W),
                (1, 0) => Some(E),
                _ => None,
            };
            if towards.is_some_and(edge) {
                return true;
            }
        } else {
            // The lower square of the two slopes up to the other.
            let (low, dx, dy) = if dz > 0 { (a, dx, dy) } else { (o, -dx, -dy) };
            if dy < 0 && dx == 0 && low.slopes_up(N)
                || dy > 0 && dx == 0 && low.slopes_up(S)
                || dx < 0 && dy == 0 && low.slopes_up(W)
                || dx > 0 && dy == 0 && low.slopes_up(E)
            {
                return false;
            }
        }
        if same_level
            && !o.solid_floor
            && (path || o.z > 0 && self.get((o.x, o.y, o.z - 1)).is_none())
        {
            return true;
        }
        if !same_level {
            return dz >= 0 || dx != 0 || dy != 0 || a.solid_floor;
        }
        let north = |s: &Look| s.has(f.collideN) && !(path && s.has(f.canPathN));
        let west = |s: &Look| s.has(f.collideW) && !(path && s.has(f.canPathW));
        if dx < 0 && west(a) && (path || !a.has_type(ty.stairsTW))
            || dy < 0 && north(a) && (path || !a.has_type(ty.stairsTN))
            || dy > 0 && north(o)
            || dx > 0 && west(o)
        {
            return true;
        }
        if diagonal {
            let c = self.get((a.x, o.y, a.z));
            let d = self.get((o.x, a.y, a.z));
            // `a == b`, of two squares that are not there.
            if c.is_none() && d.is_none() {
                return true;
            }
            if let (Some(c), Some(d)) = (c, d) {
                if dx == 1 && dy == 1 && c.has(f.windowN) && d.has(f.windowW)
                    || dx == -1 && dy == -1 && c.has(f.windowW) && d.has(f.windowN)
                {
                    return true;
                }
            }
            let blocked = |s: &Look, corner: Option<&Look>| match corner {
                None => path,
                Some(c) if path => self.between(s, c).path,
                Some(c) => self.between(s, c).collide,
            };
            return blocked(a, c) || blocked(a, d) || blocked(o, c) || blocked(o, d);
        }
        false
    }

    /// The part of `CalculateCollide` between squares of which one at least
    /// has stairs. `None`: it goes on.
    fn stairs_between(
        &self,
        a: &Look,
        o: &Look,
        current: Option<IsoObjectType>,
        target: Option<IsoObjectType>,
        path: bool,
    ) -> Option<bool> {
        use IsoDirections::*;
        let ty = &self.m.tables.ty;
        let (dx, dy, dz) = (o.x - a.x, o.y - a.y, o.z - a.z);
        let same_level = dz == 0;
        let diagonal = dx != 0 && dy != 0;
        let north = |t: IsoObjectType| t == ty.stairsTN || t == ty.stairsMN || t == ty.stairsBN;
        if let (Some(c), Some(t)) = (current, target) {
            if same_level
                && c == t
                && if north(c) {
                    dx != 0 && dy == 0
                } else {
                    dx == 0 && dy != 0
                }
            {
                return Some(false);
            }
        }
        if diagonal {
            let (left, right) = if a.x < o.x {
                ((a, current), (o, target))
            } else {
                ((o, target), (a, current))
            };
            let (up, down) = if a.y < o.y {
                ((a, current), (o, target))
            } else {
                ((o, target), (a, current))
            };
            let follow = |first: Option<IsoObjectType>,
                          then: Option<IsoObjectType>,
                          t: IsoObjectType,
                          m: IsoObjectType,
                          b: IsoObjectType| {
                first == Some(t) && then == Some(m) || first == Some(m) && then == Some(b)
            };
            if same_level
                && (follow(up.1, down.1, ty.stairsTN, ty.stairsMN, ty.stairsBN)
                    || follow(right.1, left.1, ty.stairsTW, ty.stairsMW, ty.stairsBW))
            {
                return Some(false);
            }
            let beside = |s: &Look, d: IsoDirections, t: IsoObjectType| {
                let (dx, dy) = d.delta();
                self.get((s.x + dx, s.y + dy, s.z))
                    .is_some_and(|n| n.has_type(t))
            };
            if same_level
                && up.1 == Some(ty.stairsBN)
                && beside(up.0, if left.1 == up.1 { E } else { W }, ty.stairsBN)
                || same_level
                    && right.1 == Some(ty.stairsBW)
                    && beside(right.0, if left.1 == right.1 { S } else { N }, ty.stairsBW)
                || down.1 == Some(ty.stairsTN)
                    && down.0.z == up.0.z - 1
                    && beside(down.0, if left.1 == down.1 { E } else { W }, ty.stairsTN)
                || left.1 == Some(ty.stairsTW)
                    && left.0.z == up.0.z - 1
                    && beside(left.0, if left.1 == up.1 { S } else { N }, ty.stairsTW)
            {
                return Some(false);
            }
        }
        if same_level {
            let below_lacks = |t: IsoObjectType| {
                path || self.get((o.x, o.y, o.z - 1)).is_none_or(|b| !b.has_type(t))
            };
            if (dx != 0 || dy > 0) && o.has_type(ty.stairsTN) && below_lacks(ty.stairsTN)
                || (dy != 0 || dx > 0) && o.has_type(ty.stairsTW) && below_lacks(ty.stairsTW)
            {
                return Some(true);
            }
            let any = |s: &Look, types: [IsoObjectType; 2]| types.iter().any(|&t| s.has_type(t));
            if dx != 0
                && (any(o, [ty.stairsMN, ty.stairsBN])
                    || any(a, [ty.stairsMN, ty.stairsBN])
                    || a.has_type(ty.stairsTN))
                || dy != 0
                    && (any(o, [ty.stairsMW, ty.stairsBW])
                        || any(a, [ty.stairsMW, ty.stairsBW])
                        || a.has_type(ty.stairsTW))
            {
                return Some(true);
            }
        }
        if dy < 0 && dx == 0 && dz > 0 && a.has_type(ty.stairsTN)
            || dx < 0 && dy == 0 && dz > 0 && a.has_type(ty.stairsTW)
            || dy > 0 && dx == 0 && dz < 0 && o.has_type(ty.stairsTN)
            || dx > 0 && dy == 0 && dz < 0 && o.has_type(ty.stairsTW)
        {
            return Some(false);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta_grid::IsoMetaGrid;
    use crate::sprite::test_tables;
    use crate::square::{matrix_bits, recalc_all_with_neighbours, ChunkGetter};

    /// Steps of a linear congruential generator, so a failure repeats.
    struct Dice(u64);

    impl Dice {
        fn below(&mut self, n: u64) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (self.0 >> 33) % n
        }
    }

    /// Nine chunks of squares with every flag and type the matrices read,
    /// put at random: `crowd` in a hundred squares have each.
    fn cell(m: &IsoSpriteManager, dice: &mut Dice, crowd: u64) -> IsoCell {
        let (f, ty) = (&m.tables.flag, &m.tables.ty);
        let flags = [
            f.solid,
            f.solidtrans,
            f.water,
            f.trans,
            f.transparentFloor,
            f.noStart,
            f.blocksight,
            f.collideN,
            f.collideW,
            f.transparentN,
            f.transparentW,
            f.doorN,
            f.doorW,
            f.windowN,
            f.windowW,
            f.WindowN,
            f.WindowW,
            f.HoppableN,
            f.HoppableW,
            f.canPathN,
            f.canPathW,
        ];
        let types = [
            ty.stairsTN,
            ty.stairsMN,
            ty.stairsBN,
            ty.stairsTW,
            ty.stairsMW,
            ty.stairsBW,
        ];
        let mut cell = IsoCell::default();
        for i in 0..9 {
            let (wx, wy) = (i % 3 + 4, i / 3 + 4);
            let mut chunk = IsoChunk::new(wx, wy);
            for at in 0..8 * 8 * 4 {
                let (x, y, z) = (at % 8, at / 8 % 8, at / 64 - 1);
                if dice.below(100) < 15 {
                    continue;
                }
                let mut sq = IsoGridSquare::new(wx * 8 + x, wy * 8 + y, z);
                if dice.below(100) < 70 {
                    sq.properties.set_flag(f.solidfloor);
                }
                for flag in flags {
                    if dice.below(100) < crowd {
                        sq.properties.set_flag(flag);
                    }
                }
                for ty in types {
                    if dice.below(100) < crowd {
                        sq.has_types |= 1 << (ty.index() & 63);
                    }
                }
                if dice.below(100) < crowd * 2 {
                    sq.sloped_surface_direction = Some(IsoDirections::ALL[dice.below(8) as usize]);
                    sq.surface.sloped_surface_height_min = [0, 50][dice.below(2) as usize];
                    sq.surface.sloped_surface_height_max = [50, 100][dice.below(2) as usize];
                }
                chunk.set_square(x, y, z, Some(sq.into()));
            }
            cell.chunks.insert((wx, wy), chunk);
        }
        cell
    }

    /// Every pair gives what the original's own walk does, both ways, with
    /// few things around and with many.
    #[test]
    fn the_same_bits_as_square_by_square() {
        let m = IsoSpriteManager::new(test_tables());
        let mut dice = Dice(7);
        let mut on = [0; 3];
        for round in 0..24 {
            let cell = cell(&m, &mut dice, [1, 3, 8, 20][round % 4]);
            let area = Area::in_cell(&cell, 5, 5, -1, 2, &m);
            for at in 0..10 * 10 * 4 {
                let (x, y, z) = (39 + at % 10, 39 + at / 10 % 10, at / 100 - 1);
                let Some(a) = cell.get_grid_square(x, y, z) else {
                    continue;
                };
                for to in 0..27 {
                    let (dx, dy, dz) = (to % 3 - 1, to / 3 % 3 - 1, to / 9 - 1);
                    if to == 13 {
                        continue;
                    }
                    let Some(b) = cell.get_grid_square(x + dx, y + dy, z + dz) else {
                        continue;
                    };
                    area.pair((x, y, z), (x + dx, y + dy, z + dz));
                    let bits = area.bits[area.index((x, y, z)).unwrap()].get();
                    let got = [bits.collide, bits.path, bits.vision].map(|b| b >> to & 1 == 1);
                    let want = matrix_bits(&a.borrow(), &b.borrow(), &m, &cell);
                    let want = [want.collide, want.path, want.vision];
                    assert_eq!(
                        got,
                        want,
                        "round {round}: {:?} to {:?}",
                        a.borrow(),
                        b.borrow()
                    );
                    for (on, got) in on.iter_mut().zip(got) {
                        *on += usize::from(got);
                    }
                }
            }
        }
        // Neither all blocked nor all open.
        assert!(on.iter().all(|&n| n > 10_000), "{on:?}");
    }

    /// A chunk by itself ends up with the matrices of the original's walk.
    #[test]
    fn a_chunk_by_itself() {
        let m = IsoSpriteManager::new(test_tables());
        let mut meta = IsoMetaGrid::empty();
        (meta.max_x, meta.max_y) = (3, 3);
        let mut dice = Dice(11);
        for round in 0..8 {
            let mut cell = cell(&m, &mut dice, [1, 3, 8, 20][round % 4]);
            let squares: Vec<Pos> = (0..256)
                .map(|i| (40 + i % 8, 40 + i / 8 % 8, i / 64 - 1))
                .collect();
            let matrices = |cell: &IsoCell| -> Vec<_> {
                squares
                    .iter()
                    .map(|&(x, y, z)| {
                        cell.get_grid_square(x, y, z).map(|s| {
                            let s = s.borrow();
                            (s.collide_matrix, s.path_matrix, s.vision_matrix)
                        })
                    })
                    .collect()
            };
            let chunk = &cell.chunks[&(5, 5)];
            let area = Area::alone(chunk, &m);
            let mut bits = Vec::new();
            area.whole(&meta);
            for &(x, y, z) in &squares {
                if let Some(sq) = chunk.get_grid_square(x - 40, y - 40, z) {
                    recalc_all_with_neighbours(
                        &sq.borrow(),
                        &meta,
                        &m,
                        &ChunkGetter(chunk),
                        &mut bits,
                    );
                }
            }
            assert!(bits.len() > 1_000);
            let before = matrices(&cell);
            area.apply();
            let got = matrices(&cell);
            assert_ne!(before, got);
            for (&(x, y, z), was) in squares.iter().zip(before) {
                if let (Some(s), Some(was)) = (cell.get_grid_square(x, y, z), was) {
                    let mut s = s.borrow_mut();
                    (s.collide_matrix, s.path_matrix, s.vision_matrix) = was;
                }
            }
            cell.apply_matrix_bits(bits);
            assert_eq!(got, matrices(&cell), "round {round}");
        }
    }
}
