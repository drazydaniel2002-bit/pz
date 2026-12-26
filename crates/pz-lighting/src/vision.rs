//! Line of sight and visibility: `LightingObject::TestVision`,
//! `LightingSquare::testVisionAdjacent`, `LightingState::lineClearCached`
//! and `LightingSquare::CalcVisibility`.

use crate::model::{fastfloor, Character, ObjectKind, VisionResult};
use crate::state::LightingState;
use crate::world::{bits, nb, split, LevelId, Object, NONE};

const CLEAR: u8 = 0;
const BLOCKED: u8 = 3;

/// `x` and `y` of one of two squares of the same level.
#[derive(Clone, Copy)]
struct Place {
    x: i32,
    y: i32,
}

/// `LightingObject::TestVision(from, to)`. `owned`: the object is attached
/// to `from`, not to `to`.
fn test_vision(obj: &Object, owned: bool, a: Place, b: Place) -> VisionResult {
    use VisionResult::*;
    let f = obj.flags;
    // Doors and thumpables swing: when open, the blocking edge flips.
    let swung = if f & 1 == 0 { (f & 2) >> 1 } else { u16::from(f & 2 == 0) };
    match obj.kind {
        ObjectKind::Curtain => {
            let m = if owned { f & 0xc } else { f & 0x30 };
            let no = if m == 0 {
                if f & 2 == 0 {
                    b.x <= a.x
                } else {
                    b.y <= a.y
                }
            } else if f & 2 == 0 {
                a.x <= b.x
            } else {
                a.y <= b.y
            };
            if no || f & 1 != 0 {
                NoEffect
            } else {
                Blocked
            }
        }
        ObjectKind::Door => {
            let r = if f & 4 != 0 { Unblocked } else { Blocked };
            let hit = if owned {
                if swung == 0 {
                    b.x < a.x
                } else {
                    b.y < a.y
                }
            } else if swung == 0 {
                a.x < b.x
            } else {
                a.y < b.y
            };
            if hit {
                r
            } else {
                NoEffect
            }
        }
        ObjectKind::Thumpable => {
            if f & 8 != 0 {
                return NoEffect;
            }
            let hit = if owned {
                if swung == 0 {
                    b.x < a.x
                } else {
                    b.y < a.y
                }
            } else if swung == 0 {
                a.x < b.x
            } else {
                a.y < b.y
            };
            if hit {
                Blocked
            } else {
                NoEffect
            }
        }
        ObjectKind::Window => {
            let r = if f & 4 == 0 { Unblocked } else { Blocked };
            let hit = if owned {
                if f & 2 != 0 {
                    b.y < a.y
                } else {
                    b.x < a.x
                }
            } else if f & 2 != 0 {
                a.y < b.y
            } else {
                a.x < b.x
            };
            if hit {
                r
            } else {
                NoEffect
            }
        }
    }
}

/// The line-of-sight cache, relative to the character's square: 200 x 200
/// squares x 32 levels, level by level. 0 is not known, 1 clear, 4 blocked.
#[derive(Default)]
pub(crate) struct Sight {
    cells: Vec<u8>,
    /// The levels with something in them.
    used: u32,
}

const PLANE: usize = 200 * 200;

impl Sight {
    fn clear(&mut self) {
        if self.cells.is_empty() {
            self.cells = vec![0; PLANE * 32];
        }
        for z in bits(u64::from(std::mem::take(&mut self.used))) {
            self.cells[z * PLANE..][..PLANE].fill(0);
        }
    }
}

/// How the character looks, for [`cone`].
struct Gaze {
    x: f32,
    y: f32,
    look: (f32, f32),
    /// Squares nearer than this are seen all around.
    near: f32,
    cone: f32,
}

/// Which of the squares in line of sight are in the cone. `x` and `y` are
/// the level's first square.
#[inline(always)]
fn cone(could: u64, x: i32, y: i32, g: &Gaze) -> u64 {
    let mut can = 0;
    for i in bits(could) {
        let dx = g.x - ((x + (i & 7) as i32) as f32 + 0.5);
        let dy = g.y - ((y + (i >> 3) as i32) as f32 + 0.5);
        let len = dx.mul_add(dx, dy * dy).sqrt();
        let (dirx, diry) = if len != 0.0 { (dx / len, dy / len) } else { (0.0, 0.0) };
        let dot = if len < g.near { -1.0 } else { dirx.mul_add(g.look.0, diry * g.look.1) };
        can |= u64::from(dot <= g.cone) << i;
    }
    can
}

/// [`cone`] on a processor that fuses multiply and add, instead of a call
/// to a function for each.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "fma")]
fn cone_fma(could: u64, x: i32, y: i32, g: &Gaze) -> u64 {
    cone(could, x, y, g)
}

/// A square as the vision tests see it.
#[derive(Clone, Copy)]
struct Spot {
    level: LevelId,
    i: usize,
    x: i32,
    y: i32,
    z: i32,
}

impl LightingState {
    /// The square at a place, if there is one.
    fn spot(&self, x: i32, y: i32, z: i32) -> Option<Spot> {
        let (level, i) = self.at(x, y, z);
        (self.level(level).there >> i & 1 != 0).then_some(Spot { level, i, x, y, z })
    }

    fn is_elevated(&self, s: Spot) -> bool {
        self.level(s.level).elevated >> s.i & 1 != 0
    }

    /// `LightingSquare::testVisionAdjacent(dx, dy, dz, specialDiag,
    /// ignoreDoors)`, returning a `TestResult` ordinal.
    fn test_vision_adjacent(&self, mut this: Spot, mut dx: i32, mut dy: i32, mut dz: i32, mut special: bool) -> u8 {
        let unit = |v: i32| (-1..=1).contains(&v);
        loop {
            if !unit(dx) || !unit(dy) || !unit(dz) {
                return BLOCKED;
            }
            if dx != 0 || dy != 0 {
                if dz == 1 && self.is_elevated(this) {
                    if let Some(above) = self.spot(this.x, this.y, this.z + 1) {
                        this = above;
                        dz = 0;
                    }
                } else if dz == -1 {
                    if let Some(below) = self.spot(this.x + dx, this.y + dy, this.z - 1) {
                        if self.is_elevated(below) {
                            dz = 0;
                        }
                    }
                }
            }
            let diag = dx != 0 && dy != 0;
            if !(diag && special) {
                return self.test_vision_single(this, dx, dy, dz);
            }
            let r1 = self.test_vision_adjacent(this, dx, 0, dz, false);
            if r1 == BLOCKED {
                return BLOCKED;
            }
            let r2 = self.test_vision_adjacent(this, 0, dy, dz, false);
            if r2 == BLOCKED {
                return BLOCKED;
            }
            let mut res = 2;
            if r1 != 2 && r2 != 2 {
                res = self.test_vision_adjacent(this, dx, dy, dz, false);
                if res > 4 || (0x17u32 >> res) & 1 == 0 {
                    return res;
                }
            }
            let Some(next) = self.spot(this.x + dx, this.y + dy, this.z + dz) else {
                return res;
            };
            this = next;
            dx = -dx;
            dz = -dz;
            let r1 = self.test_vision_adjacent(this, dx, 0, dz, false);
            if r1 == BLOCKED {
                return BLOCKED;
            }
            dy = -dy;
            let r2 = self.test_vision_adjacent(this, 0, dy, dz, false);
            if r2 == BLOCKED {
                return BLOCKED;
            }
            if r1 == 2 {
                return 2;
            }
            special = false;
            if r2 == 2 {
                return 2;
            }
        }
    }

    /// The non-diagonal part of `testVisionAdjacent`.
    fn test_vision_single(&self, this: Spot, dx: i32, dy: i32, dz: i32) -> u8 {
        use VisionResult::*;
        let s = self.level(this.level);
        let mut res = CLEAR;
        // Objects only matter within a level.
        if dz == 0 {
            if let Some(other) = self.spot(this.x + dx, this.y + dy, this.z) {
                let (a, b) = (Place { x: this.x, y: this.y }, Place { x: other.x, y: other.y });
                for (at, owned) in [(this, true), (other, false)] {
                    let l = self.level(at.level);
                    if l.with_objects >> at.i & 1 == 0 {
                        continue;
                    }
                    for obj in l.shape.objects.iter().filter(|o| usize::from(o.at) == at.i) {
                        match test_vision(obj, owned, a, b) {
                            Blocked => match obj.kind {
                                ObjectKind::Curtain | ObjectKind::Window | ObjectKind::Door => return BLOCKED,
                                ObjectKind::Thumpable if obj.flags & 4 != 0 => return BLOCKED,
                                _ => {}
                            },
                            Unblocked => match obj.kind {
                                ObjectKind::Door => res = if obj.flags & 1 != 0 { 1 } else { 4 },
                                ObjectKind::Window => res = 2,
                                ObjectKind::Thumpable if obj.flags & 4 != 0 => res = 1,
                                _ => {}
                            },
                            NoEffect => {}
                        }
                    }
                }
            }
        }
        let bit = (dx + dy * 3 + dz * 9 + 13) as u32 & 31;
        if (s.shape.vision[this.i] >> bit) & 1 != 0 {
            res = BLOCKED;
        }
        res
    }

    /// Whether [`Self::test_vision_adjacent`] says blocked, kept until the
    /// map around the square changes.
    fn is_blocked(&mut self, s: Spot, dx: i32, dy: i32, dz: i32) -> bool {
        if dx.abs() > 1 || dy.abs() > 1 || dz.abs() > 1 {
            return true;
        }
        let bit = 1u32 << (dx + dy * 3 + dz * 9 + 13);
        let l = self.level(s.level);
        if l.sight_known[s.i] & bit != 0 {
            return l.sight_blocked[s.i] & bit != 0;
        }
        let blocked = self.test_vision_adjacent(s, dx, dy, dz, true) == BLOCKED;
        let l = self.level_mut(s.level);
        l.sight_known[s.i] |= bit;
        if blocked {
            l.sight_blocked[s.i] |= bit;
        } else {
            l.sight_blocked[s.i] &= !bit;
        }
        blocked
    }

    /// `LightingState::lineClearCached(x1, y1, z1, x0, y0, z0, false)`: a
    /// line of sight from `(x0, y0, z0)` to `(x1, y1, z1)`, memoised in the
    /// per-state cache relative to the start square.
    fn line_clear_cached(&mut self, (x1, y1, mut z1): (i32, i32, i32), (x0, y0, z0): (i32, i32, i32), elevated: bool) -> bool {
        if z0.wrapping_sub(1) == z1 && elevated {
            z1 = z0;
        }
        let dx = x1.wrapping_sub(x0);
        let dy = y1.wrapping_sub(y0);
        let dz = z1.wrapping_sub(z0);
        if !(-100..=99).contains(&dx) || !(-100..=99).contains(&dy) || !(-16..=15).contains(&dz) {
            return false;
        }
        let index = |dx: i32, dy: i32, dz: i32| (dz + 16) as usize * PLANE + ((dy + 100) * 200 + dx + 100) as usize;
        let ci = index(dx, dy, dz);
        let cached = self.sight.cells[ci];
        if cached != 0 {
            return cached == 1;
        }
        let (ax, ay, az) = (dx.abs(), dy.abs(), dz.abs());
        // The axis the line goes along, a square at a time.
        let (long, along) = if ay < ax && ax > az {
            (dx, 0)
        } else if ax <= ay && ay > az {
            (dy, 1)
        } else {
            (dz, 2)
        };
        let step = if long < 0 { -1 } else { 1 };
        let slope = [dx, dy, dz].map(|d| d as f32 / long as f32 * step as f32);
        let mut at = [x0 as f32 + 0.5, y0 as f32 + 0.5, z0 as f32 + 0.5];
        let mut state = 1u8;
        let mut before = self.spot(x0, y0, z0);
        for k in 1..=long.abs() {
            let mut p = [x0, y0, z0];
            for a in 0..3 {
                if a == along {
                    p[a] += k * step;
                } else {
                    at[a] += slope[a];
                    p[a] = fastfloor(at[a]);
                }
            }
            if state != 4 {
                let here = self.spot(p[0], p[1], p[2]);
                if let (Some(a), Some(b)) = (here, before) {
                    if self.is_blocked(a, b.x - a.x, b.y - a.y, b.z - a.z) {
                        state = 4;
                    }
                }
                before = here;
            }
            let (px, py, pz) = (p[0] - x0, p[1] - y0, p[2] - z0);
            if let Some(c) = self.sight.cells.get_mut(index(px, py, pz)) {
                if *c == 0 {
                    *c = state;
                }
            }
            self.sight.used |= 1 << ((pz + 16) & 31);
        }
        self.sight.cells[ci] = state;
        self.sight.used |= 1 << (dz + 16);
        state == 1
    }

    /// Clears the line-of-sight cache.
    pub(crate) fn forget_sight(&mut self) {
        self.sight.clear();
        for &id in &self.all {
            self.levels[id as usize].resolved = 0;
        }
    }

    /// `LightingSquare::CalcVisibility` of every square: which ones the
    /// character sees, could see, and has seen.
    pub(crate) fn look(&mut self, chr: &Character) {
        let back = self.back;
        for c in self.map.chunks.iter().flatten().filter(|c| !c.done) {
            // Never looked at: seen as the squares came.
            for &id in &c.levels {
                let l = &mut self.levels[id as usize];
                let lit = &mut l.lit[back];
                (lit.seen, lit.can, lit.could) = (l.came_seen & l.there, 0, 0);
                l.written = true;
            }
        }
        if chr.see_all && !chr.reanimated {
            self.visible_rooms_work.clear();
            for k in 0..self.all.len() {
                let l = &mut self.levels[self.all[k] as usize];
                let there = l.there;
                let lit = &mut l.lit[back];
                (lit.seen, lit.can, lit.could) = (there, there, there);
                l.resolved = 0;
                self.looked_at(k);
            }
            self.looked = None;
            return;
        }
        let Some(own) = self.chr_square else {
            self.visible_rooms_work.clear();
            for k in 0..self.all.len() {
                self.looked_at(k);
            }
            self.looked = None;
            return;
        };
        let any_new = self.all.iter().any(|&id| {
            let l = self.level(id);
            l.there & !l.resolved | l.fresh != 0
        });
        if any_new {
            self.resolve(chr);
        } else if self.looked == Some(*chr) {
            return;
        }
        self.looked = Some(*chr);

        let ll = chr.look_x.mul_add(chr.look_x, chr.look_y * chr.look_y).sqrt();
        let look = if ll == 0.0 { (0.0, 0.0) } else { (chr.look_x / ll, chr.look_y / ll) };
        let gaze = Gaze { x: chr.x, y: chr.y, look, near: chr.perception * (1.0 - chr.fatigue), cone: chr.cone };
        #[cfg(target_arch = "x86_64")]
        let fused = is_x86_feature_detected!("fma");
        let (own_level, own_i) = split(own);
        for k in 0..self.all.len() {
            let id = self.all[k] as usize;
            let l = &mut self.levels[id];
            let lit = &mut l.lit[back];
            let could = lit.could;
            let (x, y) = (l.wx * 8, l.wy * 8);
            let mut can = match could {
                0 => 0,
                #[cfg(target_arch = "x86_64")]
                // SAFETY: the processor has it.
                _ if fused => unsafe { cone_fma(could, x, y, &gaze) },
                _ => cone(could, x, y, &gaze),
            };
            // The character's own square is always near enough.
            if id == own_level && could >> own_i & 1 != 0 {
                can = can & !(1 << own_i) | u64::from(-1.0 <= chr.cone) << own_i;
            }
            lit.can = can;
            lit.seen |= can;
            self.looked_at(k);
        }
        if any_new {
            self.visible_rooms_work.clear();
            for &id in &self.all {
                let l = &self.levels[id as usize];
                let mut last = -1;
                for i in bits(l.lit[back].could & l.in_room) {
                    let room = l.shape.room(i);
                    if room != last {
                        self.visible_rooms_work.insert(room as u64);
                        last = room;
                    }
                }
            }
        }
    }

    /// Notes what changed in the visibility of a level.
    fn looked_at(&mut self, k: usize) {
        let back = self.back;
        let l = &mut self.levels[self.all[k] as usize];
        let (lit, was) = (&l.lit[back], &l.lit[1 - back]);
        let seen = (lit.seen ^ was.seen) & l.there;
        let changed = seen | (lit.can ^ was.can | lit.could ^ was.could) & l.there;
        if changed == 0 {
            return;
        }
        l.changed |= changed;
        l.written = true;
        if seen == 0 {
            return;
        }
        // Squares are darker next to one that was not seen.
        l.recolor = true;
        const WEST: u64 = 0x0101_0101_0101_0101;
        let links = l.links;
        for (side, border) in [(nb::W, WEST), (nb::E, WEST << 7), (nb::N, 0xff), (nb::S, 0xff << 56)] {
            if seen & border != 0 && links[side] != NONE {
                self.level_mut(links[side]).recolor = true;
            }
        }
    }

    /// Works out the line of sight to the squares it is not known of. The
    /// lines leave what they pass in the cache for the others, so which
    /// comes first matters: level by level, from the first and the last
    /// row to those in the middle.
    fn resolve(&mut self, chr: &Character) {
        let back = self.back;
        let from = (fastfloor(chr.x), fastfloor(chr.y), fastfloor(chr.z));
        if self.sight.cells.is_empty() {
            self.sight.clear();
        }
        let wide = self.map.w as usize;
        for z in self.map.first..self.map.first + self.map.tall {
            let plane = self.map.plane(z).to_vec();
            let todo: Vec<u64> = plane.iter().map(|&id| self.level(id)).map(|l| l.there & !l.resolved).collect();
            if todo.iter().all(|&t| t == 0) {
                continue;
            }
            let mut clear = vec![0u64; plane.len()];
            let rows = self.h as usize;
            for y in (0..rows / 2).chain((rows / 2..rows).rev()) {
                let first = (y >> 3) * wide;
                for cx in 0..wide {
                    let k = first + cx;
                    for x in bits(todo[k] >> ((y & 7) * 8) & 0xff) {
                        let i = x + (y & 7) * 8;
                        let to = (self.ox + (cx * 8 + x) as i32, self.oy + y as i32, z);
                        let elevated = self.level(plane[k]).elevated >> i & 1 != 0;
                        clear[k] |= u64::from(self.line_clear_cached(to, from, elevated)) << i;
                    }
                }
            }
            for ((&id, &todo), &clear) in plane.iter().zip(&todo).zip(&clear) {
                if todo != 0 {
                    let l = self.level_mut(id);
                    l.resolved |= todo;
                    let lit = &mut l.lit[back];
                    lit.could = lit.could & !todo | clear;
                }
            }
        }
    }
}
