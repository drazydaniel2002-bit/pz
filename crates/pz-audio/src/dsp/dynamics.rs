//! What keeps the mix inside its range: a compressor and a limiter.
//!
//! The game's master bus raises everything by 5 dB, evens it out with a
//! compressor and ends in a limiter that adds 10 dB more. These are our own,
//! written from how the originals answer to test signals: they come out the
//! same to about a tenth of a decibel.

use super::Dsp;

const RATE: f32 = crate::studio::SAMPLE_RATE as f32;

fn gain_of(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// Base-two logarithm of a positive number, to seven digits.
#[inline(always)]
fn log2(x: f32) -> f32 {
    let bits = x.to_bits();
    let mut e = (bits >> 23) as i32 - 127;
    let mut m = f32::from_bits(bits & 0x7f_ffff | 0x3f80_0000);
    if m > std::f32::consts::SQRT_2 {
        m *= 0.5;
        e += 1;
    }
    let y = (m - 1.0) / (m + 1.0);
    let y2 = y * y;
    e as f32 + 2.885_390_1 * y * (1.0 + y2 * (0.333_333_34 + y2 * (0.2 + y2 * 0.142_857_15)))
}

/// Two to the power of `x`.
#[inline(always)]
fn exp2(x: f32) -> f32 {
    let x = x.clamp(-120.0, 120.0);
    let whole = (x + 0.5).floor();
    let f = (x - whole) * std::f32::consts::LN_2;
    let part = 1.0 + f * (1.0 + f * (0.5 + f * (0.166_666_67 + f * (0.041_666_668 + f * 0.008_333_334))));
    part * f32::from_bits(((whole as i32 + 127) as u32) << 23)
}

/// How much of the way each of the compressor's smoothers covers in a frame.
fn coefficient(ms: f32) -> f32 {
    1.0 - (-3.1 / (ms.max(0.001) * 0.001 * RATE)).exp()
}

/// `FMOD_DSP_TYPE_COMPRESSOR`, its channels linked: it follows the power of
/// all of them together, smoothed twice.
#[derive(Debug, Clone)]
pub struct Compressor {
    pub threshold_db: f32,
    pub ratio: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
    pub makeup_db: f32,
    /// It goes by other sounds, not by its own.
    keyed: bool,
    key: Vec<f32>,
    /// What its input's power has to be multiplied by.
    scale: f32,
    /// The power, smoothed once and twice.
    power: [f32; 2],
}

impl Compressor {
    pub fn new(threshold_db: f32, ratio: f32, attack_ms: f32, release_ms: f32, makeup_db: f32, keyed: bool) -> Self {
        Compressor { threshold_db, ratio, attack_ms, release_ms, makeup_db, keyed, key: Vec::new(), scale: 1.0, power: [0.0; 2] }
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

    fn set_input(&mut self, input: super::Spread) {
        self.scale = input.power;
    }

    fn keyed(&self) -> bool {
        self.keyed
    }

    fn set_key(&mut self, key: &[f32]) {
        self.key.clear();
        self.key.extend_from_slice(key);
    }

    fn process(&mut self, buf: &mut Vec<f32>, channels: usize) -> usize {
        let (attack, release) = (coefficient(self.attack_ms), coefficient(self.release_ms));
        let threshold = gain_of(self.threshold_db).powi(2);
        let above = 1.0 / threshold;
        let makeup = gain_of(self.makeup_db);
        let bend = -0.5 * (1.0 - 1.0 / self.ratio.max(1.0));
        let [mut once, mut twice] = self.power;
        let mut key = self.key.as_chunks::<2>().0.iter();
        for frame in buf.chunks_exact_mut(channels) {
            let power: f32 = if self.keyed {
                key.next().map_or(0.0, |k| k[0] * k[0] + k[1] * k[1])
            } else {
                frame.iter().map(|s| s * s).sum::<f32>() * self.scale
            };
            once += (power - once) * if power > once { attack } else { release };
            twice += (once - twice) * if once > twice { attack } else { release };
            let gain = if twice > threshold { makeup * exp2(log2(twice * above) * bend) } else { makeup };
            frame.iter_mut().for_each(|s| *s *= gain);
        }
        self.power = [once, twice].map(|p| if p > 1.0e-20 && p.is_finite() { p } else { 0.0 });
        self.key.clear();
        channels
    }

    fn rest(&mut self, frames: usize) {
        let left = (1.0 - coefficient(self.release_ms)).powi(frames as i32);
        self.power = self.power.map(|p| if p > 1.0e-20 { p * left } else { 0.0 });
        self.key.clear();
    }
}

/// `FMOD_DSP_TYPE_LIMITER`: what would go over the ceiling is brought to it
/// at once, and what follows comes back to its level with time.
#[derive(Debug, Clone)]
pub struct Limiter {
    pub release_ms: f32,
    pub ceiling_db: f32,
    pub gain_db: f32,
    /// One gain for both channels.
    linked: bool,
    /// What its input's peaks have to be multiplied by.
    scale: f32,
    gain: [f32; 2],
}

impl Limiter {
    pub fn new(release_ms: f32, ceiling_db: f32, gain_db: f32, linked: bool) -> Self {
        Limiter { release_ms, ceiling_db, gain_db, linked, scale: 1.0, gain: [1.0; 2] }
    }

    fn recovery(&self) -> f32 {
        1.0 / (self.release_ms.max(0.01) * 0.001 * RATE)
    }
}

impl Dsp for Limiter {
    fn set_input(&mut self, input: super::Spread) {
        self.scale = input.peak;
    }

    fn set_param(&mut self, index: usize, value: f32) {
        match index {
            0 => self.release_ms = value,
            1 => self.ceiling_db = value,
            2 => self.gain_db = value,
            _ => {}
        }
    }

    fn process(&mut self, buf: &mut Vec<f32>, channels: usize) -> usize {
        let (ceiling, drive) = (gain_of(self.ceiling_db.min(0.0)), gain_of(self.gain_db));
        let back = self.recovery().exp();
        let mut held = self.gain;
        for frame in buf.chunks_exact_mut(channels) {
            let top = frame.iter().fold(0.0f32, |m, s| s.abs().max(m));
            for (s, held) in frame.iter_mut().zip(&mut held) {
                let level = if self.linked { top } else { s.abs() } * drive * self.scale;
                *held = (*held * back).min(1.0);
                if level * *held > ceiling { *held = ceiling / level; }
                *s *= drive * *held;
            }
        }
        self.gain = held.map(|g| if g.is_finite() && g > 0.0 { g } else { 1.0 });
        channels
    }

    fn rest(&mut self, frames: usize) {
        let back = (self.recovery() * frames as f32).min(60.0).exp();
        self.gain = self.gain.map(|g| (g * back).min(1.0));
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

    fn peak(frame: &[f32]) -> f32 {
        frame.iter().fold(0.0, |m, s| s.abs().max(m))
    }

    #[test]
    fn a_loud_mix_never_goes_over_the_ceiling() {
        // Eight times over full scale: cut off, two fifths of it is noise.
        let mut limited = tone(8.0, 440.0, 48000);
        let mut cut = limited.clone();
        cut.iter_mut().for_each(|s| *s = s.clamp(-1.0, 1.0));
        Limiter::new(500.0, -1.0, 0.0, true).process(&mut limited, 2);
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
        Limiter::new(10.0, -1.0, 10.0, true).process(&mut out, 2);
        let gain = gain_of(10.0);
        for (o, q) in out.iter().zip(&quiet) {
            assert!((o - q * gain).abs() < 1.0e-4);
        }
    }

    #[test]
    fn the_compressor_takes_off_what_its_ratio_says() {
        // A tone at full scale on both sides has a power of 0 dB in all, and
        // its crests count for more, like in the original.
        let mut out = tone(1.0, 1000.0, 48000 * 3);
        Compressor::new(-20.0, 4.0, 50.0, 200.0, 0.0, false).process(&mut out, 2);
        let level = 20.0 * peak(&out[48000 * 4..]).log10();
        assert!((-16.6..-15.6).contains(&level), "{level}");
        let mut quiet = tone(0.05, 1000.0, 4800);
        let before = quiet.clone();
        Compressor::new(-20.0, 4.0, 5.0, 200.0, 0.0, false).process(&mut quiet, 2);
        assert_eq!(quiet, before);
    }

    #[test]
    fn one_that_listens_to_another_sound_leaves_its_own_alone() {
        let own = tone(0.5, 1000.0, 9600);
        let mut c = Compressor::new(-40.0, 10.0, 0.1, 200.0, 0.0, true);
        let mut out = own.clone();
        c.process(&mut out, 2);
        assert_eq!(out, own);
        c.set_key(&tone(0.5, 300.0, 9600));
        c.process(&mut out, 2);
        assert!(peak(&out[9600..]) < 0.05, "{}", peak(&out[9600..]));
    }

    #[test]
    fn the_quick_powers_are_right() {
        for i in 1..2000 {
            let x = i as f32 * 0.037;
            assert!((log2(x) - x.log2()).abs() < 2.0e-5, "{x}");
            assert!((exp2(-x * 0.2) / (-x * 0.2).exp2() - 1.0).abs() < 1.0e-5, "{x}");
        }
    }
}
