//! Sun/sky seeding and the light flood fills: `CalculateFullLighting`,
//! `PropagateSunlightToNeighbour[s|Fraction]`,
//! `PropagateLightsToNeighbour[s]`.

use crate::model::{distance_to, Transmission, GROUND_LEVEL};
use crate::state::LightingState;
use crate::world::{bits, east, edge, nb, north, south, split, sq_id, west, LevelId, SqId};

/// The cardinal neighbours in propagation order with the edge used on
/// each side: (neighbour slot, own edge, neighbour's edge).
const CARDINALS: [(usize, usize, usize); 4] =
    [(nb::W, edge::W, edge::E), (nb::E, edge::E, edge::W), (nb::N, edge::N, edge::S), (nb::S, edge::S, edge::N)];

impl LightingState {
    /// The neighbour of a square, there or not.
    #[inline]
    fn beside(&self, id: SqId, slot: usize) -> SqId {
        let (l, i) = split(id);
        let link = || self.levels[l].links[slot];
        // Within the level or in the one next to it.
        match slot {
            nb::W if i & 7 != 0 => id - 1,
            nb::W => sq_id(link(), i + 7),
            nb::E if i & 7 != 7 => id + 1,
            nb::E => sq_id(link(), i - 7),
            nb::N if i >= 8 => id - 8,
            nb::N => sq_id(link(), i + 56),
            nb::S if i < 56 => id + 8,
            nb::S => sq_id(link(), i - 56),
            nb::UP | nb::DOWN => sq_id(link(), i),
            _ => {
                let (dx, dy, _) = nb::STEP[slot];
                let (x, y) = ((i & 7) as i32 + dx, (i >> 3) as i32 + dy);
                let at = ((x & 7) + (y & 7) * 8) as usize;
                let level = match (x & !7 != 0, y & !7 != 0) {
                    (false, false) => l as LevelId,
                    (true, false) => self.levels[l].links[if dx < 0 { nb::W } else { nb::E }],
                    (false, true) => self.levels[l].links[if dy < 0 { nb::N } else { nb::S }],
                    (true, true) => link(),
                };
                sq_id(level, at)
            }
        }
    }

    #[inline]
    fn has(&self, id: SqId) -> bool {
        let (l, i) = split(id);
        self.levels[l].there >> i & 1 != 0
    }

    /// Chooses the two transmissions for a closed edge, or `None` when
    /// neither side transmits any light.
    fn edge_transmissions(&self, from: SqId, to: SqId, own: usize, theirs: usize) -> Option<(Transmission, Transmission)> {
        let ((fl, fi), (tl, ti)) = (split(from), split(to));
        let (f, t) = (&self.levels[fl], &self.levels[tl]);
        if (f.lets[own] >> fi | t.lets[theirs] >> ti) & 1 == 0 {
            return None;
        }
        let a = f.shape.trans(fi, own);
        let b = t.shape.trans(ti, theirs);
        if a.intensity <= 0.0 {
            Some((b, Transmission::NONE))
        } else {
            let second = if b.intensity > 0.0 { b } else { Transmission::NONE };
            Some((a, second))
        }
    }

    /// `PropagateSunlightToNeighbour`: open edge, -16 per step (-32 across
    /// levels). The neighbour is overwritten when any channel improves.
    fn propagate_sun_open(&mut self, src: [u8; 4], less: u8, to: SqId) {
        let (l, i) = split(to);
        let t = &mut self.levels[l].lit[self.back].sun[i];
        let c = src.map(|c| c.saturating_sub(less));
        if t[0] < c[0] || t[1] < c[1] || t[2] < c[2] {
            *t = [c[0], c[1], c[2], 0];
            self.flood.push_back(to);
        }
    }

    /// `PropagateSunlightToNeighbourFraction`: a closed edge that lets a
    /// fraction of the light through.
    fn propagate_sun_fraction(&mut self, src: [u8; 4], to: SqId, t1: &Transmission, t2: &Transmission) {
        let r = f32::from(src[0]) / 255.0;
        let g = f32::from(src[1]) / 255.0;
        let b = f32::from(src[2]) / 255.0;
        let (r, g, b) = t1.apply(r, g, b);
        let (r, g, b) = t2.apply(r, g, b);
        let (r, g, b) = (255.0 * r, 255.0 * g, b * 255.0);
        let (l, i) = split(to);
        let t = &mut self.levels[l].lit[self.back].sun[i];
        if !(r <= f32::from(t[0]) && g <= f32::from(t[1]) && b <= f32::from(t[2])) {
            *t = [r as i32 as u8, g as i32 as u8, b as i32 as u8, 0];
            self.flood.push_back(to);
        }
    }

    /// `LightingSquare::PropagateSunlightToNeighbours`.
    fn propagate_sun_neighbours(&mut self, id: SqId) {
        let (l, i) = split(id);
        let level = &self.levels[l];
        let src = level.lit[self.back].sun[i];
        let (open, down) = (level.open, level.down >> i & 1 != 0 && level.z == GROUND_LEVEL);
        for (slot, own, theirs) in CARDINALS {
            let n = self.beside(id, slot);
            if open[own] >> i & 1 != 0 {
                self.propagate_sun_open(src, 16, n);
            } else if self.has(n) {
                if let Some((t1, t2)) = self.edge_transmissions(id, n, own, theirs) {
                    self.propagate_sun_fraction(src, n, &t1, &t2);
                }
            }
        }
        if down {
            let d = self.beside(id, nb::DOWN);
            let (l, i) = split(d);
            let level = &self.levels[l];
            if (level.there & !level.outdoors()) >> i & 1 != 0 {
                self.propagate_sun_open(src, 32, d);
            }
        }
    }

    /// `PropagateLightsToNeighbour`: offers every light of `from` to `to`.
    fn propagate_lights_to(&mut self, from: SqId, to: SqId, step: f32, t1: &Transmission, t2: &Transmission) {
        let back = self.back;
        let ((fl, fi), (tl, ti)) = (split(from), split(to));
        let mut changed = false;
        let mut i = 0;
        while let Some(e) = self.levels[fl].lit[back].statics.get(fi).filter(|l| i < l.count).map(|l| l.lights[i as usize]) {
            i += 1;
            let total = step + e.dist;
            if total > f32::from(e.radius) + 0.01 {
                continue;
            }
            // Mostly it is there already, and from nearer.
            let known = self.levels[tl].lit[back].statics.get(ti).and_then(|l| l.lights[..l.count.max(0) as usize].iter().find(|o| o.id == e.id));
            if known.is_some_and(|o| !(o.dist > total)) {
                continue;
            }
            let p = e.packed;
            let r = (p & 0xff) as f32 / 255.0;
            let g = ((p >> 8) & 0xff) as f32 / 255.0;
            let b = ((p >> 16) & 0xff) as f32 / 255.0;
            let (r, g, b) = t1.apply(r, g, b);
            let (r, g, b) = t2.apply(r, g, b);
            changed |= self.levels[tl].lit[back].statics.add(ti, |dst| dst.add_light(e.id, e.x, e.y, e.z, i32::from(e.radius), r, g, b, (p >> 24) as u8, total));
        }
        if changed {
            self.flood.push_back(to);
        }
    }

    /// `LightingSquare::PropagateLightsToNeighbours`.
    fn propagate_lights_neighbours(&mut self, id: SqId) {
        let (l, i) = split(id);
        let level = &self.levels[l];
        if level.lit[self.back].statics.any >> i & 1 == 0 {
            return;
        }
        let (open, flags) = (level.open, level.shape.flags[i]);
        let step = |slot: usize| {
            let (dx, dy, dz) = nb::STEP[slot];
            distance_to(0, 0, 0, dx, dy, dz)
        };
        for (slot, own, theirs) in CARDINALS {
            let n = self.beside(id, slot);
            if open[own] >> i & 1 != 0 {
                self.propagate_lights_to(id, n, step(slot), &Transmission::OPEN, &Transmission::NONE);
            } else if self.has(n) {
                if let Some((t1, t2)) = self.edge_transmissions(id, n, own, theirs) {
                    self.propagate_lights_to(id, n, step(slot), &t1, &t2);
                }
            }
        }
        use crate::model::flags::*;
        for (bit, slot) in [(NW, nb::NW), (NE, nb::NE), (SE, nb::SE), (SW, nb::SW), (UP, nb::UP), (DOWN, nb::DOWN)] {
            if flags & bit != 0 {
                let n = self.beside(id, slot);
                if self.has(n) {
                    self.propagate_lights_to(id, n, step(slot), &Transmission::OPEN, &Transmission::NONE);
                }
            }
        }
    }

    /// Runs a FIFO flood from one square.
    fn flood(&mut self, seed: SqId, f: fn(&mut LightingState, SqId)) {
        f(self, seed);
        while let Some(s) = self.flood.pop_front() {
            f(self, s);
        }
    }

    /// The squares of a level that are lit by the sky and have something
    /// around them that is not, or that is behind a closed edge. The light
    /// of the others goes nowhere.
    fn sky_border(&self, id: LevelId, seeded: &[u64]) -> u64 {
        let l = self.level(id);
        let own = seeded[id as usize];
        let of = |slot: usize| seeded[l.links[slot] as usize];
        let around = [west(own, of(nb::W)), north(own, of(nb::N)), east(own, of(nb::E)), south(own, of(nb::S))];
        let mut border = 0;
        for (open, around) in l.open.iter().zip(around) {
            border |= open & !around;
        }
        // A closed edge that lets some light through may even change what
        // the sky lit.
        let theirs = |slot: usize, edge: usize| self.level(l.links[slot]).lets[edge];
        let lets = [
            west(l.lets[edge::E], theirs(nb::W, edge::E)),
            north(l.lets[edge::S], theirs(nb::N, edge::S)),
            east(l.lets[edge::W], theirs(nb::E, edge::W)),
            south(l.lets[edge::N], theirs(nb::S, edge::N)),
        ];
        for ((open, own), theirs) in l.open.iter().zip(l.lets).zip(lets) {
            border |= !open & (own | theirs);
        }
        if l.z == GROUND_LEVEL {
            border |= l.down;
        }
        border & own
    }

    /// `LightingState::CalculateFullLighting`: resets the propagated light,
    /// seeds the sky columns and floods sunlight, then floods the point and
    /// room lights from the squares that hold them.
    pub(crate) fn calculate_full_lighting(&mut self) {
        let back = self.back;
        let sky = self.sky.to_le_bytes();
        let sky = [sky[0], sky[1], sky[2], 0];
        let all = std::mem::take(&mut self.all);
        // Sky seeds: every column from the top down while the square is
        // open air outdoors.
        let mut seeded = vec![0u64; self.levels.len()];
        for c in self.map.chunks.iter().flatten() {
            let mut shut = 0;
            for &id in c.levels.iter().rev() {
                let l = &mut self.levels[id as usize];
                shut |= l.there & !l.outdoors();
                let seeds = l.there & !shut;
                seeded[id as usize] = seeds;
                l.lit[back].sun = std::array::from_fn(|i| if seeds >> i & 1 != 0 { sky } else { [0; 4] });
            }
        }
        // The native code keeps the seeds in an unordered_set keyed by
        // address; its iteration order cannot be reproduced. Insertion order
        // is used instead (see the crate docs on order dependence), unless an
        // explicit order was supplied for parity testing.
        let mut seeds: Vec<SqId> = Vec::new();
        for c in self.map.chunks.iter().flatten() {
            let borders: Vec<(LevelId, u64)> = c.levels.iter().rev().map(|&id| (id, self.sky_border(id, &seeded))).filter(|b| b.1 != 0).collect();
            for i in bits(borders.iter().fold(0, |m, b| m | b.1)) {
                seeds.extend(borders.iter().filter(|b| b.1 >> i & 1 != 0).map(|b| sq_id(b.0, i)));
            }
        }
        if let Some(order) = self.seed_order.take() {
            let rank: std::collections::HashMap<(i32, i32, i32), usize> =
                order.into_iter().enumerate().map(|(i, k)| (k, i)).collect();
            seeds.sort_by_key(|&id| rank.get(&self.place(id)).copied().unwrap_or(usize::MAX));
        }
        for id in seeds {
            self.flood(id, LightingState::propagate_sun_neighbours);
        }

        // The squares that hold a light of their own.
        let mut seeds: Vec<SqId> = Vec::new();
        for c in self.map.chunks.iter().flatten() {
            for &id in c.levels.iter().rev() {
                let l = self.level(id);
                let statics = &l.lit[back].statics;
                for i in bits(statics.any & l.there) {
                    let (x, y, z) = self.place(sq_id(id, i));
                    let list = statics.get(i).expect("a list");
                    if list.lights[..(list.count as usize).min(5)].iter().any(|e| e.x == x && e.y == y && e.z == z) {
                        seeds.push(sq_id(id, i));
                    }
                }
            }
        }
        for id in seeds {
            self.flood(id, LightingState::propagate_lights_neighbours);
        }
        for &id in &all {
            let l = &mut self.levels[id as usize];
            let (lit, was) = (&l.lit[back], &l.lit[1 - back]);
            if lit.sun != was.sun || (lit.statics.any | was.statics.any) != 0 {
                l.recolor = true;
                l.written = true;
            }
        }
        self.all = all;
    }
}
