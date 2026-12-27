//! What moves a property while a sound plays: curves over the parameters or
//! the timeline, and modulators of its own.
//!
//! How curves are bent and put together, and what each modulator does, was
//! measured on the original (see `FORMAT.md`).

use crate::bank::{bent, property, BankModel, Curve, Mapping, Modulator, ModulatorKind};
use crate::reader::Guid;

const FRAMES_PER_MS: f32 = crate::studio::SAMPLE_RATE as f32 / 1000.0;

/// What a curve is read at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Input {
    /// The value of a parameter.
    Value(f32),
    /// A frame of the timeline.
    Frame(u32),
}

/// A property that moves, with all it takes to tell where it is.
#[derive(Debug, Clone)]
pub struct Automation {
    pub property: u32,
    combine: u16,
    map: Option<Mapping>,
    curves: Vec<Curve>,
    modulators: Vec<Modulator>,
}

/// How long something has been going on, and since when it is on its way out.
/// The seed stands for the numbers drawn when it started.
#[derive(Debug, Clone, Copy, Default)]
pub struct Life {
    pub seed: u64,
    pub age: u64,
    pub released: Option<u64>,
}

impl Life {
    pub fn new(seed: u64) -> Life {
        Life { seed, age: 0, released: None }
    }

    pub fn release(&mut self) {
        self.released.get_or_insert(self.age);
    }

    /// A number from 0 to 1, always the same for `what`.
    fn draw(&self, what: &Guid, step: u64) -> f32 {
        let (a, b) = what.0.split_at(8);
        let word = |b: &[u8]| u64::from_le_bytes(b.try_into().unwrap());
        let mut x = self.seed ^ word(a) ^ word(b).rotate_left(29) ^ step.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        for m in [0xbf58_476d_1ce4_e5b9, 0x94d0_49bb_1331_11ebu64] {
            x = (x ^ (x >> 30)).wrapping_mul(m);
        }
        ((x ^ (x >> 31)) >> 40) as f32 / (1u64 << 24) as f32
    }
}

impl Automation {
    /// Everything that moves `target`, looked up among the loaded banks.
    pub fn all_of(target: &Guid, banks: &[&BankModel]) -> Vec<Automation> {
        let Some(properties) = banks.iter().find_map(|b| b.properties.get(target)) else { return Vec::new() };
        properties.iter().map(|p| Automation {
            property: p.property,
            combine: p.combine,
            map: banks.iter().find_map(|b| b.mappings.get(&p.mapping)).cloned(),
            curves: p.curves.iter().filter_map(|c| banks.iter().find_map(|b| b.curves.get(c))).cloned().collect(),
            modulators: p.modulators.iter().filter_map(|m| banks.iter().find_map(|b| b.modulators.get(m))).copied().collect(),
        }).filter(|a| !a.curves.is_empty() || !a.modulators.is_empty()).collect()
    }

    fn mapped(&self, x: f32) -> f32 {
        self.map.as_ref().map_or(x, |m| m.apply(x))
    }

    /// Its value now, `base` being the one it has when nothing drives it.
    pub fn value(&self, base: f32, life: &Life, mut input: impl FnMut(&Guid) -> Option<Input>) -> f32 {
        let (mut all, mut many) = (0.0f32, 0u32);
        for curve in &self.curves {
            let Some(at) = input(&curve.controller) else { continue };
            let ui = match at { Input::Value(v) => curve.eval(v), Input::Frame(f) => curve.eval_frame(f) };
            all = match (many, self.combine) {
                (0, 2) => self.mapped(ui),
                (0, _) => ui,
                (_, 1) => all.max(ui),
                (_, 4) => all * ui,
                (_, 2) => all + self.mapped(ui),
                _ => all + ui,
            };
            many += 1;
        }
        let mut value = match (many, self.combine) {
            (0, _) => base,
            (_, 2) => all,
            (_, 3) => self.mapped(all / many as f32),
            _ => self.mapped(all),
        };
        for m in &self.modulators { value = self.moved(value, m, life); }
        value
    }

    /// `value` with what one modulator does to it.
    fn moved(&self, value: f32, m: &Modulator, life: &Life) -> f32 {
        // By how much of the property's scale.
        let along = |by: f32| match &self.map {
            Some(map) => map.apply(map.invert(value) + by),
            None => value + by,
        };
        match m.kind {
            ModulatorKind::Random { amount } if m.decibels => value - amount * life.draw(&m.id, 0),
            ModulatorKind::Random { amount } => along((life.draw(&m.id, 0) * 2.0 - 1.0) * amount * 0.01),
            ModulatorKind::Envelope { .. } => {
                let level = self.envelope(&m.kind, life);
                if m.decibels { value + level } else { value * level * 0.01 }
            }
            ModulatorKind::Wave { shape, hz, depth, phase, direction } => {
                let by = depth * wave(shape, life, &m.id, hz, phase, direction);
                if m.decibels { value + by } else { along(by * 0.01) }
            }
            ModulatorKind::Seek { .. } => value,
        }
    }

    /// Where an envelope is, in the property's unit. It moves evenly along
    /// the scale of the fader and not in decibels.
    fn envelope(&self, kind: &ModulatorKind, life: &Life) -> f32 {
        let &ModulatorKind::Envelope { initial, peak, sustain, attack, hold, decay, release, shapes, last } = kind else { return 0.0 };
        let place = |v: f32| self.map.as_ref().map_or(v, |m| m.invert(v));
        let way = |from: f32, to: f32, t: f32, shape: f32| from + (to - from) * bent(t, shape);
        let playing = |frames: u64| {
            let mut ms = frames as f32 / FRAMES_PER_MS;
            if ms < attack { return way(place(initial), place(peak), ms / attack, shapes[0]); }
            ms -= attack + hold;
            if ms < 0.0 { return place(peak); }
            if ms < decay && peak != sustain { return way(place(peak), place(sustain), ms / decay, shapes[1]); }
            place(sustain)
        };
        let ui = match life.released {
            None => playing(life.age),
            Some(since) => {
                let ms = life.age.saturating_sub(since) as f32 / FRAMES_PER_MS;
                if ms >= release { place(last) } else { way(playing(since), place(last), ms / release, shapes[2]) }
            }
        };
        self.mapped(ui)
    }

    /// Frames it takes to leave once told to.
    pub fn way_out(&self) -> usize {
        self.modulators.iter().map(|m| match m.kind {
            ModulatorKind::Envelope { release, .. } if release > 0.0 => (release.min(600_000.0) * FRAMES_PER_MS) as usize,
            _ => 0,
        }).max().unwrap_or(0)
    }

    /// How fast a parameter may move (`property` 2 of it).
    pub fn seek(&self) -> Option<(f32, f32)> {
        self.modulators.iter().find_map(|m| match m.kind {
            ModulatorKind::Seek { up, down } => Some((up, down)),
            _ => None,
        })
    }
}

/// A wave from -1 to 1, or only to one side of nothing.
fn wave(shape: u32, life: &Life, id: &Guid, hz: f32, phase: f32, direction: f32) -> f32 {
    let turns = life.age as f64 / f64::from(FRAMES_PER_MS) * 0.001 * f64::from(hz) + f64::from(phase) / 360.0;
    let (step, t) = (turns.floor(), turns.fract().abs() as f32);
    let noise = |k: f64| life.draw(id, k as i64 as u64) * 2.0 - 1.0;
    let v = match shape {
        0 => (t * std::f32::consts::TAU).sin(),
        1 => 1.0 - 4.0 * (t - 0.5).abs(),
        2 => if t < 0.5 { 1.0 } else { -1.0 },
        3 => t * 2.0 - 1.0,
        4 => 1.0 - t * 2.0,
        5 => noise(step),
        // Drawn points, one after another without corners.
        _ => {
            let (a, b) = (noise(step), noise(step + 1.0));
            a + (b - a) * t * t * (3.0 - 2.0 * t)
        }
    };
    let aside = (direction * 0.01).clamp(-1.0, 1.0);
    v * (1.0 - aside.abs()) + (v + aside.signum()) * 0.5 * aside.abs()
}

/// The value of a property among the ones that move.
pub fn value_of(all: &[Automation], which: u32, base: f32, life: &Life, input: impl FnMut(&Guid) -> Option<Input>) -> f32 {
    all.iter().find(|a| a.property == which).map_or(base, |a| a.value(base, life, input))
}

/// The scale of a fader in Studio, and the decibels each point of it is.
const FADER: [(f32, f32); 9] = [(-42.0, -80.0), (-39.0, -60.0), (-36.0, -50.0), (-32.0, -40.0), (-27.0, -30.0), (-20.0, -20.0), (-10.0, -10.0), (0.0, 0.0), (10.0, 10.0)];

/// What `much` (0 to 1) of a change of `db` is, along the fader.
pub fn part_of(db: f32, much: f32) -> f32 {
    if much >= 1.0 { return db; }
    let fader = Mapping { id: Guid::NULL, points: FADER.to_vec() };
    fader.apply(fader.invert(db) * much.max(0.0))
}

/// The longest way out among the levels in a list.
pub fn way_out(all: &[Automation]) -> usize {
    all.iter().filter(|a| matches!(a.property, property::VOLUME | property::INTENSITY | property::EFFECT_PARAMETER)).map(Automation::way_out).max().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bank::CurvePoint;

    fn point(x: f32, y: f32, shape: f32, flags: u32) -> CurvePoint {
        CurvePoint { x, y, shape, flags }
    }

    fn curve(controller: u8, points: Vec<CurvePoint>) -> Curve {
        Curve { id: Guid([controller; 16]), controller: Guid([controller; 16]), points }
    }

    fn volume() -> Option<Mapping> {
        Some(Mapping { id: Guid::NULL, points: FADER.to_vec() })
    }

    fn bare(combine: u16, map: Option<Mapping>, curves: Vec<Curve>, modulators: Vec<Modulator>) -> Automation {
        Automation { property: 0, combine, map, curves, modulators }
    }

    #[test]
    fn curves_bend_like_the_original() {
        // Measured: a distance of 40 in 80, from -42 to -20 on the fader.
        let s = curve(1, vec![point(0.0, -42.0, 0.5, 1), point(80.0, -20.0, 0.0, 0)]);
        for (x, db) in [(4.0, -79.2667), (24.0, -56.8), (40.0, -38.0), (56.0, -25.6571), (76.0, -20.1571)] {
            let got = volume().unwrap().apply(s.eval(x));
            assert!((got - db).abs() < 0.02, "{x}: {got} {db}");
        }
        let e = curve(1, vec![point(0.0, 0.0, 1.0, 0), point(1.0, 1.0, 0.0, 0)]);
        assert!((e.eval(0.607) - 0.0647).abs() < 0.001, "{}", e.eval(0.607));
        let steps = curve(1, vec![point(0.0, 5.0, 0.0, 3), point(1.0, 7.0, 0.0, 3), point(2.0, 9.0, 0.0, 3)]);
        assert_eq!([0.0, 0.9, 1.0, 1.4, 2.0].map(|x| steps.eval(x)), [5.0, 5.0, 7.0, 7.0, 9.0]);
        let frames = curve(1, vec![point(f32::from_bits(1000), 0.0, 0.0, 0), point(f32::from_bits(3000), 1.0, 0.0, 0)]);
        assert_eq!([0, 1000, 2000, 5000].map(|f| frames.eval_frame(f)), [0.0, 0.0, 0.5, 1.0]);
    }

    #[test]
    fn several_curves_are_put_together_as_the_property_says() {
        let flat = |c: u8, y: f32| curve(c, vec![point(0.0, y, 0.0, 0)]);
        let life = Life::default();
        let all = |combine, a, b| bare(combine, volume(), vec![flat(1, a), flat(2, b)], vec![]).value(3.0, &life, |_| Some(Input::Value(0.0)));
        assert_eq!(all(1, -10.0, -20.0), -10.0);
        assert_eq!(all(2, -36.0, -10.0), -60.0);
        assert_eq!(all(3, -10.0, 0.0), -5.0);
        // Those nothing drives do not count.
        assert_eq!(bare(2, volume(), vec![flat(1, -10.0)], vec![]).value(3.0, &life, |_| None), 3.0);
    }

    #[test]
    fn an_envelope_takes_its_time_to_leave() {
        let kind = ModulatorKind::Envelope { initial: -80.0, peak: 0.0, sustain: 0.0, attack: 100.0, hold: 1000.0, decay: 1000.0, release: 260.0, shapes: [0.0; 3], last: -80.0 };
        let a = bare(2, volume(), vec![], vec![Modulator { id: Guid::NULL, property: 0, decibels: true, kind }]);
        let mut life = Life::default();
        let at = |life: &Life| a.value(-9.0, life, |_| None);
        assert_eq!(at(&life), -89.0);
        life.age = 48 * 50;
        assert!((at(&life) + 9.0 + 21.43).abs() < 0.1, "{}", at(&life));
        life.age = 48 * 400;
        assert_eq!(at(&life), -9.0);
        life.release();
        life.age += 48 * 130;
        assert!((at(&life) + 9.0 + 21.43).abs() < 0.1, "{}", at(&life));
        life.age += 48 * 130;
        assert_eq!((at(&life), a.way_out()), (-89.0, 260 * 48));
    }

    #[test]
    fn what_is_drawn_stays_while_it_lasts_and_covers_its_range() {
        let m = |kind, decibels| bare(2, Some(Mapping { id: Guid::NULL, points: vec![(-1.0, -24.0), (1.0, 24.0)] }), vec![], vec![Modulator { id: Guid([7; 16]), property: 1, decibels, kind }]);
        let pitch = m(ModulatorKind::Random { amount: 4.166667 }, false);
        let level = bare(2, volume(), vec![], vec![Modulator { id: Guid([9; 16]), property: 0, decibels: true, kind: ModulatorKind::Random { amount: 3.0 } }]);
        let (mut low, mut high, mut quiet, mut loud) = (0.0f32, 0.0f32, 0.0f32, -9.0f32);
        for seed in 0..500 {
            let mut life = Life::new(seed * 7919);
            let p = pitch.value(0.0, &life, |_| None);
            life.age = 9999;
            assert_eq!(p, pitch.value(0.0, &life, |_| None));
            (low, high) = (low.min(p), high.max(p));
            let v = level.value(0.0, &life, |_| None);
            (quiet, loud) = (quiet.min(v), loud.max(v));
        }
        assert!((-1.001..-0.95).contains(&low) && (0.95..1.001).contains(&high), "{low} {high}");
        assert!((-3.0..-2.8).contains(&quiet) && (-0.2..=0.0).contains(&loud), "{quiet} {loud}");
    }
}
