//! Per-square colours: `LightingSquare::CalcLightInfo`,
//! `CalcMaxLightInfo`, `LightingState::CalculateMaxVertLight1/2`,
//! `CalculateVertColoursForTile` and `CalculateColor`.

use crate::model::{fastfloor, flags, Character};
use crate::state::LightingState;
use crate::world::{bits, east, edge, nb, north, south, west, LevelId, THERE};

/// The darkness of a square: 1 once it was seen. Until then its own 0 and
/// the 1 of each of its up to four seen neighbours, averaged.
pub(crate) const DARK: [f32; 6] = [0.0, 1.0 / 2.0, 2.0 / 3.0, 3.0 / 4.0, 4.0 / 5.0, 1.0];
const SEEN: u8 = 5;

/// The colour byte each channel ends up as, for each darkness.
static TONES: [[u8; 256]; 6] = tones();

const fn tones() -> [[u8; 256]; 6] {
    let mut out = [[0; 256]; 6];
    let mut d = 0;
    while d < 6 {
        let mut c = 0;
        while c < 256 {
            let v = DARK[d] * (c as u32 as f32 / 255.0);
            let v = if v > 1.0 { 1.0 } else { v };
            out[d][c] = (v * 255.0) as i32 as u8;
            c += 1;
        }
        d += 1;
    }
    out
}

/// The squares of a level and a ring of one around it, ten a row.
fn padded<T: Copy>(links: &[LevelId; 10], own: LevelId, get: impl Fn(LevelId, usize) -> T) -> [T; 100] {
    std::array::from_fn(|k| {
        let (x, y) = (k % 10, k / 10);
        let i = (x + 7) % 8 + (y + 7) % 8 * 8;
        let level = match (x, y) {
            (0, 0) => links[nb::NW],
            (9, 0) => links[nb::NE],
            (_, 0) => links[nb::N],
            (0, 9) => links[nb::SW],
            (9, 9) => links[nb::SE],
            (_, 9) => links[nb::S],
            (0, _) => links[nb::W],
            (9, _) => links[nb::E],
            _ => own,
        };
        get(level, i)
    })
}

/// Whose colours each corner of the four squares around a point gets, a
/// bit for each of them. In order and in numbering: the square north-west
/// of the point, north-east, south-east and south-west.
///
/// The native code makes the maximum of what each of the four sees
/// directly (`CalculateMaxVertLight1`), blends that with what those have
/// got, one after the other and in place (`CalculateMaxVertLight2`), and
/// once more (`CalculateColor`). Which squares end up in a corner depends
/// on the edges between the four and the order alone, not on the colours,
/// so the three passes are one maximum over these.
/// `east_later`: the two squares to the east are in the next chunk of the
/// row, whose turn comes after both to the west.
fn corner_reach(f: [u16; 4], east_later: bool) -> [u8; 4] {
    let there = |k: usize| f[k] & THERE != 0;
    let beside = |w: usize, e: usize| there(w) && there(e) && (f[w] & flags::E != 0 || f[e] & flags::W != 0);
    let above = |n: usize, s: usize| there(n) && there(s) && (f[n] & flags::S != 0 || f[s] & flags::N != 0);
    let across = |k: usize, flag: u16, o: usize| there(k) && there(o) && f[k] & flag != 0;
    let (top, bottom, left, right) = (beside(0, 1), beside(3, 2), above(0, 3), above(1, 2));
    let set = |own: usize, others: [(bool, usize); 3]| {
        others.iter().fold(u8::from(there(own)) << own, |m, &(sees, k)| m | u8::from(sees) << k)
    };
    let sees = [
        set(0, [(across(0, flags::SE, 2), 2), (top, 1), (left, 3)]),
        set(1, [(across(1, flags::SW, 3), 3), (top, 0), (right, 2)]),
        set(2, [(across(2, flags::NW, 0), 0), (right, 1), (bottom, 3)]),
        set(3, [(across(3, flags::NE, 1), 1), (bottom, 2), (left, 0)]),
    ];
    if sees == [15; 4] {
        return sees;
    }
    let blend = |from: &[u8; 4], k: usize| bits(u64::from(sees[k])).fold(from[k], |m, o| m | from[o]);
    let mut got = sees;
    for k in if east_later { [0, 3, 1, 2] } else { [0, 1, 3, 2] } {
        got[k] = blend(&got, k);
    }
    std::array::from_fn(|k| blend(&got, k))
}

/// Channel-wise maximum.
#[inline]
fn max8(a: [u8; 8], b: [u8; 8]) -> [u8; 8] {
    std::array::from_fn(|i| a[i].max(b[i]))
}

impl LightingState {
    /// `LightingSquare::fromSquare2`: what a level gets from the shapes
    /// around it.
    pub(crate) fn link(&mut self, id: LevelId) {
        let l = &self.levels[id as usize];
        let links = l.links;
        let side = |s: usize| self.level(links[s]);
        let (w, n, e, s) = (side(nb::W), side(nb::N), side(nb::E), side(nb::S));
        let mut open = [0; 4];
        open[edge::W] = l.there & west(l.there, w.there) & (l.w | west(l.e, w.e));
        open[edge::N] = l.there & north(l.there, n.there) & (l.n | north(l.s, n.s));
        open[edge::E] = l.there & east(l.there, e.there) & (l.e | east(l.w, e.w));
        open[edge::S] = l.there & south(l.there, s.there) & (l.s | south(l.n, s.n));
        let f = padded(&links, id, |l, i| self.level(l).shape.flags[i]);
        let mut reach = [0u16; 64];
        for y in 0..9 {
            for x in 0..9 {
                let k = x + y * 10;
                let r = corner_reach([f[k], f[k + 1], f[k + 11], f[k + 10]], x % 8 == 0 && y % 8 != 0);
                // The point is the south-east corner of the first square,
                // the south-west one of the second, and so on.
                for (r, dx, dy, corner) in [(r[0], 1, 1, 2), (r[1], 0, 1, 3), (r[2], 0, 0, 0), (r[3], 1, 0, 1)] {
                    let (sx, sy) = (x.wrapping_sub(dx), y.wrapping_sub(dy));
                    if sx < 8 && sy < 8 {
                        reach[sx + sy * 8] |= u16::from(r) << (corner * 4);
                    }
                }
            }
        }
        let l = self.level_mut(id);
        l.open = open;
        l.reach = reach;
        l.sight_known = [0; 64];
    }

    /// The colours of everything that changed.
    pub(crate) fn colour(&mut self, chr: &Character) {
        let all = std::mem::take(&mut self.all);
        let new_sky = self.coloured_sky.replace(self.sky) != Some(self.sky);
        let mut coloured = false;
        for &id in &all {
            let l = &self.levels[id as usize];
            if l.recolor || l.moved || l.fresh != 0 || new_sky && l.open_air != 0 {
                self.calc_light_info(id, chr);
                let l = &self.levels[id as usize];
                coloured |= l.coloured || l.moved;
            }
        }
        if coloured {
            for &id in &all {
                let l = &self.levels[id as usize];
                if l.coloured || l.moved || self.level(l.links[nb::UP]).coloured || self.level(l.links[nb::DOWN]).coloured {
                    self.calc_max_light_info(id);
                }
            }
            for &id in &all {
                let l = &self.levels[id as usize];
                let near = |s: usize, border: u64| self.level(l.links[s]).max_changed & border != 0;
                const EAST: u64 = 0x8080_8080_8080_8080;
                const WEST: u64 = EAST >> 7;
                const SOUTH: u64 = 0xff << 56;
                const NORTH: u64 = 0xff;
                if l.moved
                    || l.max_changed != 0
                    || near(nb::W, EAST)
                    || near(nb::E, WEST)
                    || near(nb::N, SOUTH)
                    || near(nb::S, NORTH)
                    || near(nb::NW, EAST & SOUTH)
                    || near(nb::NE, WEST & SOUTH)
                    || near(nb::SW, EAST & NORTH)
                    || near(nb::SE, WEST & NORTH)
                {
                    self.calculate_vert_colours(id);
                }
            }
        }
        for &id in &all {
            let l = &mut self.levels[id as usize];
            l.changed |= l.fresh;
            l.written |= l.changed != 0;
            (l.fresh, l.max_changed) = (0, 0);
            (l.recolor, l.coloured, l.moved) = (false, false, false);
        }
        self.all = all;
    }

    /// `LightingSquare::CalcLightInfo` of a level's squares: how dark they
    /// are from what was seen of them and their cardinal neighbours, and
    /// the light colour from sun, sky, light lists and torches.
    fn calc_light_info(&mut self, id: LevelId, chr: &Character) {
        let back = self.back;
        let l = &self.levels[id as usize];
        let shown = if chr.show_all { u64::MAX } else { 0 };
        let seen = l.lit[back].seen | shown;
        let side = |s: usize| self.level(l.links[s]).lit[back].seen | shown;
        let (w, n) = (l.w & west(seen, side(nb::W)), l.n & north(seen, side(nb::N)));
        let (e, s) = (l.e & east(seen, side(nb::E)), l.s & south(seen, side(nb::S)));
        // The four bits of each square added up.
        let (a0, a1) = (w ^ n, w & n);
        let (b0, b1) = (e ^ s, e & s);
        let (c0, carry) = (a0 ^ b0, a0 & b0);
        let c1 = a1 ^ b1 ^ carry;
        let c2 = a1 & b1 | carry & (a1 ^ b1);
        let sky = self.sky.to_le_bytes();
        // The torches add to the squares in the cone on the player's level.
        let torch = !self.torch_touched.is_empty() && fastfloor(chr.z) == l.z;
        let first = ((l.wx * 8 - self.ox) + (l.wy * 8 - self.oy) * self.w) as usize;
        let row = self.w as usize;

        let cells = &self.torch_cells;
        let l = &mut self.levels[id as usize];
        let [a, b] = &mut l.lit;
        let (lit, was) = if back == 0 { (a, &*b) } else { (b, &*a) };
        let (mut changed, mut coloured) = (0u64, 0u64);
        for i in bits(l.there) {
            let dark = if seen >> i & 1 != 0 { SEEN } else { (c0 >> i & 1 | (c1 >> i & 1) << 1 | (c2 >> i & 1) << 2) as u8 };
            let level = lit.sun[i];
            let mut c = [i32::from(level[0]), i32::from(level[1]), i32::from(level[2])];
            if l.open_air >> i & 1 != 0 {
                for k in 0..3 {
                    c[k] = c[k].max(i32::from(sky[k]));
                }
            }
            if let Some(list) = lit.statics.get(i) {
                for e in &list.lights[..(list.count as usize).min(5)] {
                    let k = 1.0 - e.dist / f32::from(e.radius);
                    let p = e.packed;
                    c[0] = c[0].max((k * (p & 0xff) as f32) as i32);
                    c[1] = c[1].max((((p >> 8) & 0xff) as f32 * k) as i32);
                    c[2] = c[2].max((((p >> 16) & 0xff) as f32 * k) as i32);
                }
            }
            if torch && lit.can >> i & 1 != 0 {
                let t = cells[first + (i & 7) + (i >> 3) * row].rgb;
                for k in 0..3 {
                    c[k] += i32::from(t[k]);
                }
            }
            let tone = &TONES[dark as usize];
            let rgb = [tone[c[0].min(0xff) as usize], tone[c[1].min(0xff) as usize], tone[c[2].min(0xff) as usize], 0];
            let other = rgb != was.rgb[i];
            coloured |= u64::from(other) << i;
            changed |= u64::from(other || level != was.sun[i] || dark != was.dark[i] || lit.light_count(i) != was.light_count(i)) << i;
            lit.rgb[i] = rgb;
            lit.dark[i] = dark;
        }
        l.changed |= changed;
        l.coloured = coloured != 0;
        l.written |= changed != 0;
    }

    /// `LightingSquare::CalcMaxLightInfo` of a level's squares: their own
    /// colour maxed with the square below and with the one above.
    fn calc_max_light_info(&mut self, id: LevelId) {
        let back = self.back;
        let l = &self.levels[id as usize];
        let (below, above) = (self.level(l.links[nb::DOWN]), self.level(l.links[nb::UP]));
        let (down, up) = (l.down & below.there, l.up & above.there);
        let (own, below, above) = (&l.lit[back].rgb, &below.lit[back].rgb, &above.lit[back].rgb);
        let mut max = l.max;
        let mut changed = 0;
        for i in bits(l.there) {
            let of = |more: u64, o: &[u8; 4]| if more >> i & 1 != 0 { *o } else { [0; 4] };
            let (lo, hi) = (of(down, &below[i]), of(up, &above[i]));
            let m: [u8; 8] = std::array::from_fn(|k| own[i][k & 3].max(if k < 4 { lo[k] } else { hi[k & 3] }));
            changed |= u64::from(m != max[i]) << i;
            max[i] = m;
        }
        let l = self.level_mut(id);
        l.max = max;
        l.max_changed = changed;
    }

    /// The vertex colours of a level's squares: the floor corners, then
    /// the wall tops.
    fn calculate_vert_colours(&mut self, id: LevelId) {
        let l = &self.levels[id as usize];
        let m = padded(&l.links, id, |l, i| self.level(l).max[i]);
        // The four squares around each point.
        let around = |k: usize| [m[k], m[k + 1], m[k + 11], m[k + 10]];
        let points: [[u8; 8]; 90] = std::array::from_fn(|k| {
            if k % 10 == 9 {
                return [0; 8];
            }
            let [a, b, c, d] = around(k);
            max8(max8(a, b), max8(c, d))
        });
        let back = self.back;
        let l = self.level_mut(id);
        let [a, b] = &mut l.lit;
        let (lit, was) = if back == 0 { (a, &*b) } else { (b, &*a) };
        let mut changed = 0;
        for i in bits(l.there) {
            let (x, y) = (i & 7, i >> 3);
            let mut vert = [0u32; 8];
            for (corner, (dx, dy)) in [(0, 0), (1, 0), (1, 1), (0, 1)].into_iter().enumerate() {
                let point = x + dx + (y + dy) * 10;
                let reach = l.reach[i] >> (corner * 4) & 15;
                let c = if reach == 15 {
                    points[point]
                } else {
                    let four = around(point);
                    bits(u64::from(reach)).fold([0; 8], |c, k| max8(c, four[k]))
                };
                vert[corner] = u32::from_le_bytes([c[0], c[1], c[2], 0xff]);
                vert[corner + 4] = u32::from_le_bytes([c[4], c[5], c[6], 0xff]);
            }
            changed |= u64::from(vert != was.vert[i]) << i;
            lit.vert[i] = vert;
        }
        l.changed |= changed;
        l.written |= changed != 0;
    }
}
