//! What keeps the mix inside its range: a compressor and a limiter.
//!
//! The game's master bus raises everything by 3 dB, evens it out with a
//! compressor and ends in a limiter that adds up to 10 dB more. Without
//! them, a busy place is cut off at full scale. These are our own, made from
//! the parameters the public headers name (`FMOD_DSP_COMPRESSOR_*`,
//! `FMOD_DSP_LIMITER_*`): not FMOD's curves to the sample.

use super::Dsp;

const RATE: f32 = crate::studio::SAMPLE_RATE as f32;

fn gain_of(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// How much of the way a one-pole filter covers in a frame.
fn coefficient(ms: f32) -> f32 {
    1.0 - (-1.0 / (ms.max(0.01) * 0.001 * RATE)).exp()
}

fn peak(frame: &[f32]) -> f32 {
    frame.iter().fold(0.0, |m, s| s.abs().max(m))
}

/// `FMOD_DSP_TYPE_COMPRESSOR`, its channels linked.
#[derive(Debug, Clone)]
pub struct Compressor {
    pub threshold_db: f32,
    pub ratio: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
    pub makeup_db: f32,
    /// What it takes off now, in dB.
    reduction: f32,
}

impl Compressor {
    pub fn new(threshold_db: f32, ratio: f32, attack_ms: f32, release_ms: f32, makeup_db: f32) -> Self {
        Compressor { threshold_db, ratio, attack_ms, release_ms, makeup_db, reduction: 0.0 }
    }
}

impl Dsp for Compressor {
    fn set_param(&mut self, index: usize, value: f32) {
        match index {
            0 => self.threshold_db = value,
            1 => self.ratio = value,
            2 => self.attack_ms = value,
            3 => self.release_ms = value,
            4 => self.makeup_db = value,
            _ => {}
        }
    }

    fn process(&mut self, buf: &mut [f32], channels: usize) {
        let slope = 1.0 - 1.0 / self.ratio.max(1.0);
        let (attack, release) = (coefficient(self.attack_ms), coefficient(self.release_ms));
        let (threshold, makeup) = (gain_of(self.threshold_db), gain_of(self.makeup_db));
        for frame in buf.chunks_exact_mut(channels) {
            let top = peak(frame);
            if top <= threshold && self.reduction < 1.0e-5 {
                self.reduction = 0.0;
                frame.iter_mut().for_each(|s| *s *= makeup);
                continue;
            }
            let level = 20.0 * top.max(1.0e-6).log10();
            let wanted = (level - self.threshold_db).max(0.0) * slope;
            self.reduction += (wanted - self.reduction) * if wanted > self.reduction { attack } else { release };
            let gain = gain_of(self.makeup_db - self.reduction);
            frame.iter_mut().for_each(|s| *s *= gain);
        }
    }

    fn settled(&self) -> bool {
        self.reduction == 0.0
    }

    fn rest(&mut self) {
        self.reduction = 0.0;
    }
}

/// Frames the limiter sees ahead: 2 ms, in which its gain comes down.
const AHEAD: usize = 96;

/// `FMOD_DSP_TYPE_LIMITER`: nothing leaves it above the ceiling, and nothing
/// is cut off to get there.
#[derive(Debug, Clone)]
pub struct Limiter {
    pub release_ms: f32,
    pub ceiling_db: f32,
    pub gain_db: f32,
    /// The last [`AHEAD`] frames.
    held: Vec<f32>,
    /// The gain each of them allows, and the least of those before it.
    allowed: [f32; AHEAD],
    least: [f32; AHEAD],
    at: usize,
    gain: f32,
}

impl Limiter {
    pub fn new(release_ms: f32, ceiling_db: f32, gain_db: f32) -> Self {
        Limiter { release_ms, ceiling_db, gain_db, held: Vec::new(), allowed: [1.0; AHEAD], least: [1.0; AHEAD], at: 0, gain: 1.0 }
    }
}

impl Dsp for Limiter {
    fn set_param(&mut self, index: usize, value: f32) {
        match index {
            0 => self.release_ms = value,
            1 => self.ceiling_db = value,
            2 => self.gain_db = value,
            _ => {}
        }
    }

    fn process(&mut self, buf: &mut [f32], channels: usize) {
        if self.held.len() != AHEAD * channels {
            *self = Limiter { held: vec![0.0; AHEAD * channels], ..Limiter::new(self.release_ms, self.ceiling_db, self.gain_db) };
        }
        let (ceiling, drive) = (gain_of(self.ceiling_db.min(0.0)), gain_of(self.gain_db));
        let release = coefficient(self.release_ms);
        let mut lowest = self.allowed.iter().copied().fold(1.0, f32::min);
        let mut sum: f32 = self.least.iter().sum();
        for frame in buf.chunks_exact_mut(channels) {
            let top = peak(frame) * drive;
            let allowed = if top > ceiling { ceiling / top } else { 1.0 };
            let gone = std::mem::replace(&mut self.allowed[self.at], allowed);
            lowest = if gone <= lowest { self.allowed.iter().copied().fold(1.0, f32::min) } else { lowest.min(allowed) };
            self.gain = lowest.min(self.gain + (1.0 - self.gain) * release);
            sum += self.gain - std::mem::replace(&mut self.least[self.at], self.gain);
            // The mean of the least gains since a frame came in is never
            // above what that frame allows, and has no steps.
            let gain = (sum / AHEAD as f32).min(1.0);
            let next = (self.at + 1) % AHEAD;
            for (h, s) in self.held[self.at * channels..].iter_mut().zip(frame.iter()) {
                *h = *s * drive;
            }
            for (s, h) in frame.iter_mut().zip(&self.held[next * channels..]) {
                *s = h * gain;
            }
            self.at = next;
        }
    }

    fn rest(&mut self) {
        // It starts again as new.
        self.held.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(amplitude: f32, hz: f32, frames: usize) -> Vec<f32> {
        (0..frames).flat_map(|i| [amplitude * (i as f32 / RATE * hz * std::f32::consts::TAU).sin(); 2]).collect()
    }

    /// The part of a signal that is not the tone of `hz`.
    fn residue(signal: &[f32], hz: f32) -> f32 {
        let left: Vec<f32> = signal.chunks_exact(2).map(|f| f[0]).collect();
        let (mut a, mut b) = (0.0f64, 0.0f64);
        for (i, s) in left.iter().enumerate() {
            let (sin, cos) = (i as f64 / f64::from(RATE) * f64::from(hz) * std::f64::consts::TAU).sin_cos();
            a += f64::from(*s) * sin;
            b += f64::from(*s) * cos;
        }
        let n = left.len() as f64 / 2.0;
        let (a, b) = (a / n, b / n);
        let (mut rest, mut all) = (0.0, 0.0);
        for (i, s) in left.iter().enumerate() {
            let (sin, cos) = (i as f64 / f64::from(RATE) * f64::from(hz) * std::f64::consts::TAU).sin_cos();
            rest += (f64::from(*s) - a * sin - b * cos).powi(2);
            all += f64::from(*s).powi(2);
        }
        (rest / all).sqrt() as f32
    }

    #[test]
    fn a_loud_mix_is_turned_down_instead_of_cut_off() {
        // Eight times over full scale: cut off, two fifths of it is noise.
        let mut limited = tone(8.0, 440.0, 48000);
        let mut cut = limited.clone();
        cut.iter_mut().for_each(|s| *s = s.clamp(-1.0, 1.0));
        let mut limiter = Limiter::new(100.0, -1.0, 0.0);
        for block in limited.chunks_mut(2048) {
            limiter.process(block, 2);
        }
        assert!(limited.iter().all(|s| s.abs() <= gain_of(-1.0) + 1.0e-5));
        let settled = &limited[48000..];
        assert!(peak(settled) > 0.8);
        assert!(residue(&cut[48000..], 440.0) > 0.3);
        assert!(residue(settled, 440.0) < 0.02, "{}", residue(settled, 440.0));
    }

    #[test]
    fn a_quiet_mix_only_gains_what_it_was_told() {
        let quiet = tone(0.05, 440.0, 9600);
        let mut out = quiet.clone();
        Limiter::new(10.0, -1.0, 10.0).process(&mut out, 2);
        let gain = gain_of(10.0);
        for (o, q) in out[(AHEAD - 1) * 2..].iter().zip(&quiet) {
            assert!((o - q * gain).abs() < 1.0e-4);
        }
    }

    #[test]
    fn the_compressor_takes_off_what_its_ratio_says() {
        let mut out = tone(1.0, 1000.0, 48000 * 3);
        Compressor::new(-20.0, 4.0, 5.0, 200.0, 0.0).process(&mut out, 2);
        let level = 20.0 * peak(&out[48000 * 4..]).log10();
        assert!((-16.5..-13.0).contains(&level), "{level}");
        let mut quiet = tone(0.05, 1000.0, 4800);
        let before = quiet.clone();
        Compressor::new(-20.0, 4.0, 5.0, 200.0, 0.0).process(&mut quiet, 2);
        assert_eq!(quiet, before);
    }
}
