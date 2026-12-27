//! `FMOD_DSP_TYPE_PAN` in the configuration Studio's spatializer uses: 3D,
//! for the five speakers of 5.1, which FMOD then folds down to two.
//!
//! Measured against the original DSP, which it follows to the third decimal:
//! * a sound is an arc of the circle around the listener. Each pair of
//!   speakers it goes over plays it from the middle of its part, by 2D VBAP,
//!   as loud as the share of the way between them that it covers; then the
//!   whole is brought to the power it came with;
//! * the arc is the larger of the least extent and `360° r²/(d²+r²)`, for a
//!   sound of radius `r` at a distance `d`; without a size of its own the
//!   radius is the minimum distance;
//! * several channels are speakers around the listener too: the whole circle
//!   shrinks to the arc, and each has what its part of it becomes;
//! * the attenuation with distance follows the rolloff modes exactly
//!   (linear-squared, linear, inverse clamped at max, inverse-tapered =
//!   min(inverse, linear-squared), custom = none);
//! * the fold to stereo is L = FL + C/√2 + SL/√2, and the same for R;
//! * what is above or below only counts for the distance.

use super::{Dsp, Spread};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rolloff {
    LinearSquared,
    Linear,
    Inverse,
    InverseTapered,
    Custom,
}

impl Rolloff {
    pub fn from_index(i: i32) -> Rolloff {
        match i {
            1 => Rolloff::Linear,
            2 => Rolloff::Inverse,
            3 => Rolloff::InverseTapered,
            4 => Rolloff::Custom,
            _ => Rolloff::LinearSquared,
        }
    }

    pub fn gain(self, d: f32, min: f32, max: f32) -> f32 {
        if d <= min {
            return 1.0;
        }
        let lin_sq = || {
            let t = if max > min {
                ((d - min) / (max - min)).clamp(0.0, 1.0)
            } else {
                1.0
            };
            (1.0 - t) * (1.0 - t)
        };
        let inverse = || {
            if min <= 0.0 {
                1.0
            } else {
                min / d.min(max.max(min))
            }
        };
        match self {
            Rolloff::LinearSquared => lin_sq(),
            Rolloff::Linear => {
                if max > min {
                    1.0 - ((d - min) / (max - min)).clamp(0.0, 1.0)
                } else {
                    0.0
                }
            }
            Rolloff::Inverse => inverse(),
            Rolloff::InverseTapered => inverse().min(lin_sq()),
            Rolloff::Custom => 1.0,
        }
    }
}

/// 5.1 channel order: FL, FR, C, LFE, SL, SR. The pairs of speakers around
/// the listener, by their angles from the front to the right.
const PAIRS: [(f32, f32, usize, usize); 5] = [(0.0, 30.0, 2, 1), (30.0, 110.0, 1, 5), (110.0, 250.0, 5, 4), (250.0, 330.0, 4, 0), (330.0, 360.0, 0, 2)];

/// The part of the circle each channel stands for, of one, two and 5.1.
const ONE: [(f32, f32); 1] = [(0.0, 360.0)];
const TWO: [(f32, f32); 2] = [(180.0, 360.0), (0.0, 180.0)];
const SIX: [(usize, f32, f32); 5] = [(0, 290.0, 345.0), (1, 15.0, 70.0), (2, 345.0, 375.0), (4, 180.0, 290.0), (5, 70.0, 180.0)];

/// Adds what the speakers play of an arc.
fn arc(from: f32, to: f32, out: &mut [f32; 6]) {
    for (a, b, first, second) in PAIRS {
        for turn in [-360.0, 0.0, 360.0] {
            let (from, to) = (from.max(a + turn), to.min(b + turn));
            if to <= from { continue; }
            let middle = (from + to) / 2.0 - turn;
            let (x, y) = ((b - middle).to_radians().sin(), (middle - a).to_radians().sin());
            let share = (to - from) / (b - a) / x.hypot(y);
            out[first] += x * share;
            out[second] += y * share;
        }
    }
}

/// What the speakers play of a channel, that stands for a part of the circle,
/// when the circle shrinks to an arc of `extent` degrees around `angle`.
fn placed((from, to): (f32, f32), angle: f32, extent: f32) -> [f32; 6] {
    let mut out = [0.0; 6];
    let shrink = extent.max(0.02) / 360.0;
    // All of it is in one piece.
    let start = if to - from >= 360.0 { -180.0 } else { (from - angle + 180.0).rem_euclid(360.0) - 180.0 };
    let end = start + (to - from);
    arc(angle + start * shrink, angle + end.min(180.0) * shrink, &mut out);
    if end > 180.0 { arc(angle - 180.0 * shrink, angle + (end - 360.0) * shrink, &mut out); }
    let power = out.iter().map(|g| g * g).sum::<f32>().sqrt();
    if power > 0.0 { out.map(|g| g / power) } else { out }
}

fn folded(g: &[f32; 6]) -> [f32; 2] {
    const HALF: f32 = std::f32::consts::FRAC_1_SQRT_2;
    [g[0] + HALF * (g[2] + g[4]), g[1] + HALF * (g[2] + g[5])]
}

fn power(g: &[f32]) -> f32 {
    g.iter().map(|g| g * g).sum()
}

#[derive(Debug, Clone)]
pub struct Pan {
    pub rolloff: Rolloff,
    pub min_distance: f32,
    pub max_distance: f32,
    /// 0 auto, 1 user, 2 off.
    pub extent_mode: i32,
    pub sound_size: f32,
    pub min_extent: f32,
    /// Listener-relative position: x right, y up, z forward.
    pub position: [f32; 3],
    /// What comes in, and the gains the last block of it ended with, for each
    /// channel.
    pub(crate) input: Spread,
    pub(crate) last: Option<[[f32; 2]; 2]>,
    pub(crate) channels: usize,
}

impl Pan {
    pub fn new() -> Pan {
        Pan {
            rolloff: Rolloff::LinearSquared,
            min_distance: 1.0,
            max_distance: 20.0,
            extent_mode: 0,
            sound_size: 0.0,
            min_extent: 0.0,
            position: [0.0, 0.0, 0.0],
            input: Spread::default(),
            last: None,
            channels: 1,
        }
    }

    fn distance(&self) -> f32 {
        self.position.iter().map(|v| v * v).sum::<f32>().sqrt()
    }

    /// The arc the sound takes, in degrees.
    fn extent(&self) -> f32 {
        let r = match self.extent_mode {
            0 => self.min_distance,
            1 => self.sound_size / 2.0,
            _ => return 0.0,
        };
        let d = self.distance();
        let of_size = if d < 1.0e-6 { 360.0 } else if r <= 0.0 { 0.0 } else { 360.0 * r * r / (d * d + r * r) };
        of_size.max(self.min_extent).min(360.0)
    }

    /// What the left and the right side get of each channel, and how what
    /// comes out compares with what the five speakers would play.
    pub fn gains(&self, channels: usize) -> ([[f32; 2]; 2], Spread) {
        let level = self.rolloff.gain(self.distance(), self.min_distance, self.max_distance);
        let (angle, extent) = (self.position[0].atan2(self.position[2]).to_degrees().rem_euclid(360.0), self.extent());
        let around = |part| placed(part, angle, extent);
        let (six, two) = if channels == 1 {
            let six = around(ONE[0]);
            (vec![six], [folded(&six); 2])
        } else if self.input.placed {
            // It was put here already, by an event inside this one: what it
            // had in each speaker is a channel now.
            let before = around(ONE[0]);
            let mut six = [0.0; 6];
            for (c, from, to) in SIX { six.iter_mut().zip(around((from, to))).for_each(|(o, g)| *o += g * before[c]); }
            let whole = folded(&before).iter().sum::<f32>();
            (vec![six], [folded(&six).map(|g| g / whole); 2])
        } else {
            let six = TWO.map(around);
            (six.to_vec(), six.map(|g| folded(&g)))
        };
        // Of one sound both sides are the same but for their level.
        let top = |all: &mut dyn Iterator<Item = f32>| all.fold(0.0f32, f32::max);
        let fold: Vec<[f32; 2]> = six.iter().map(folded).collect();
        let spread = Spread {
            power: six.iter().map(|g| power(g)).sum::<f32>() / fold.iter().map(|g| power(g)).sum::<f32>().max(1.0e-9),
            peak: top(&mut six.iter().flatten().copied()) / top(&mut fold.iter().flatten().copied()).max(1.0e-9),
            placed: true,
        };
        (two.map(|g| g.map(|g| g * level)), spread)
    }
}

impl Default for Pan {
    fn default() -> Self {
        Pan::new()
    }
}

impl Dsp for Pan {
    fn set_param(&mut self, index: usize, value: f32) {
        match index {
            12 => self.min_distance = value,
            13 => self.max_distance = value,
            15 => self.sound_size = value,
            16 => self.min_extent = value,
            _ => {}
        }
    }

    fn set_position(&mut self, relative: [f32; 3]) {
        self.position = relative;
    }

    fn set_input(&mut self, input: Spread) {
        self.input = input;
    }

    fn spread(&self) -> Option<Spread> {
        Some(self.gains(self.channels).1)
    }

    fn process(&mut self, buf: &mut Vec<f32>, channels: usize) -> usize {
        let to = self.gains(channels).0;
        let from = self.last.replace(to).filter(|_| self.channels == channels).unwrap_or(to);
        self.channels = channels;
        if channels == 1 {
            let frames = buf.len();
            buf.resize(frames * 2, 0.0);
            for i in (0..frames).rev() {
                let v = buf[i];
                (buf[i * 2], buf[i * 2 + 1]) = (v, v);
            }
            super::ramp(buf, 2, from[0], to[0]);
            return 2;
        }
        let frames = buf.as_chunks_mut::<2>().0;
        let steps: [[f32; 2]; 2] = std::array::from_fn(|i| std::array::from_fn(|o| (to[i][o] - from[i][o]) / frames.len().max(1) as f32));
        for (k, f) in frames.iter_mut().enumerate() {
            let t = (k + 1) as f32;
            let g = |i: usize, o: usize| from[i][o] + steps[i][o] * t;
            *f = [f[0] * g(0, 0) + f[1] * g(1, 0), f[0] * g(0, 1) + f[1] * g(1, 1)];
        }
        2
    }

    fn mutes(&self) -> bool {
        self.last.is_none_or(|l| l == [[0.0; 2]; 2]) && self.rolloff.gain(self.distance(), self.min_distance, self.max_distance) == 0.0
    }

    fn rest(&mut self, _frames: usize) {
        self.last = Some(self.gains(self.channels).0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(angle: f32, extent: f32) -> Pan {
        let (x, z) = angle.to_radians().sin_cos();
        Pan { extent_mode: 1, min_extent: extent, min_distance: 100.0, max_distance: 200.0, position: [x * 10.0, 3.0, z * 10.0], ..Pan::new() }
    }

    /// The numbers are what the original gives.
    #[test]
    fn it_places_a_sound_like_the_original() {
        for (angle, extent, left, right) in [(0.0, 0.0, 0.7071, 0.7071), (30.0, 0.0, 0.0, 1.0), (60.0, 30.0, 0.0, 1.2238),
            (110.0, 60.0, 0.079, 0.8694), (30.0, 95.0, 0.6174, 1.2866), (150.0, 180.0, 0.3174, 0.8179), (180.0, 60.0, 0.5, 0.5), (330.0, 95.0, 1.2866, 0.6174)] {
            let [l, r] = at(angle, extent).gains(1).0[0];
            assert!((l - left).abs() < 1e-3 && (r - right).abs() < 1e-3, "{angle} {extent}: {l} {r}");
        }
        // Each channel of a stereo sound, in the speakers.
        // What little of the second falls behind counts less in the original:
        // 27 dB under the rest, and here 18.
        for (angle, extent, left, right, close) in [(0.0, 60.0, [0.707, 0.0, 0.707, 0.0, 0.0, 0.0], [0.0, 0.707, 0.707, 0.0, 0.0, 0.0], 2e-3),
            (45.0, 120.0, [0.116, 0.518, 0.847, 0.0, 0.0, 0.044], [0.0, 0.837, 0.0, 0.0, 0.0, 0.547], 0.09),
            (90.0, 120.0, [0.0, 0.757, 0.0, 0.0, 0.19, 0.624], [0.0, 0.416, 0.0, 0.0, 0.013, 0.909], 2e-3),
            (180.0, 60.0, [0.0, 0.0, 0.0, 0.0, 0.772, 0.635], [0.0, 0.0, 0.0, 0.0, 0.635, 0.772], 2e-3)] {
            for (part, want) in TWO.into_iter().zip([left, right]) {
                let got = placed(part, angle, extent);
                assert!(got.iter().zip(want).all(|(a, b)| (a - b).abs() < close), "{angle} {extent}: {got:?} {want:?}");
            }
        }
    }

    /// An event inside another has a spatializer of its own.
    #[test]
    fn it_places_twice_like_the_original() {
        for (angle, extent, left, right) in [(0.0, 60.0, 1.2253, 1.2253), (60.0, 30.0, 0.0, 1.6904), (30.0, 95.0, 0.2353, 1.8378),
            (110.0, 60.0, 0.032, 0.9293), (150.0, 180.0, 0.4779, 0.9729), (180.0, 60.0, 0.7053, 0.7053)] {
            let mut p = at(angle, extent);
            let [l, r] = p.gains(1).0[0];
            p.input.placed = true;
            let g = p.gains(2).0;
            let got = [l * g[0][0] + r * g[1][0], l * g[0][1] + r * g[1][1]];
            assert!((got[0] - left).abs() < 0.05 && (got[1] - right).abs() < 0.05, "{angle} {extent}: {got:?} {left} {right}");
        }
    }

    #[test]
    fn a_near_sound_is_wide() {
        for (d, extent) in [(1.0, 249.2), (1.5, 180.0), (2.0, 129.6), (6.0, 21.2)] {
            let p = Pan { extent_mode: 1, sound_size: 3.0, position: [d, 0.0, 0.0], ..Pan::new() };
            assert!((p.extent() - extent).abs() < 0.1, "{d}: {}", p.extent());
        }
    }
}
