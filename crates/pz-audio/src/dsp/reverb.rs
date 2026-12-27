//! `FMOD_DSP_TYPE_SFXREVERB`: early reflections and a tail that dies away,
//! faster in the highs. Our own, a network of delays fed back into each
//! other; its delays, levels and decay follow what the original answers to an
//! impulse with the game's settings.

use super::Dsp;
use std::f32::consts::TAU;

const RATE: f32 = crate::studio::SAMPLE_RATE as f32;
const LINES: usize = 8;
const LENGTHS: [usize; LINES] = [1433, 1601, 1867, 2053, 2251, 2399, 2617, 2903];
/// The two ears hear each line with one sign or the other.
const LEFT: [f32; LINES] = [1.0, 1.0, -1.0, -1.0, 1.0, 1.0, -1.0, -1.0];
const RIGHT: [f32; LINES] = [1.0, -1.0, 1.0, -1.0, 1.0, -1.0, 1.0, -1.0];
/// Reflections of each ear: ms after the first, and how loud.
const EARLY: [[(f32, f32); 20]; 2] = [
    [(1.5, 0.23), (4.1, -0.36), (7.3, 0.36), (11.6, 0.36), (14.2, -0.45), (18.7, 0.45), (22.9, -0.45), (27.1, -0.45), (31.8, 0.45), (36.4, 0.39),
        (43.3, -0.39), (49.9, 0.39), (56.2, 0.39), (63.7, -0.39), (70.1, -0.39), (79.4, 0.29), (92.8, -0.29), (107.3, 0.29), (121.9, 0.29), (138.6, -0.29)],
    [(0.9, -0.23), (3.4, 0.36), (8.2, 0.36), (10.7, -0.36), (15.8, 0.45), (17.3, 0.45), (24.4, -0.45), (28.6, 0.45), (32.5, -0.45), (38.1, -0.39),
        (41.2, 0.39), (47.5, 0.39), (58.8, -0.39), (61.3, 0.39), (72.6, 0.39), (81.9, -0.29), (89.7, 0.29), (104.1, -0.29), (125.2, 0.29), (141.3, 0.29)],
];
/// Levels of the two parts that match the original's.
const TAIL: f32 = 0.88;
/// The longest delay before the tail, and the reflections after theirs.
const ROOM: usize = 32768;

fn gain(db: f32) -> f32 {
    if db <= -80.0 { 0.0 } else { 10f32.powf(db / 20.0) }
}

/// One line of the network.
#[derive(Debug, Clone)]
struct Line {
    held: Vec<f32>,
    at: usize,
    /// What is left after a turn, and how much of the last sample stays in
    /// the next: the highs fade sooner.
    gain: f32,
    pole: f32,
    last: f32,
}

/// Delays that spread a sound in time without colouring it.
#[derive(Debug, Clone)]
struct Spread {
    held: Vec<f32>,
    at: usize,
}

#[derive(Debug, Clone)]
pub struct Reverb {
    /// Decay (ms), early and late delay (ms), reference of the highs (Hz)
    /// and their share of the decay, diffusion, density, low shelf (Hz, dB),
    /// high cut (Hz), early to late, wet and dry (dB).
    params: [f32; 13],
    changed: bool,
    room: Vec<f32>,
    at: usize,
    lines: Vec<Line>,
    spreads: Vec<Spread>,
    cut: (f32, f32),
    shelf: (f32, f32, f32),
    /// What the tail lost by the time it is first heard.
    first_turn: f32,
    /// Frames until nothing is left of it.
    left: usize,
}

impl Reverb {
    pub fn new(params: [f32; 13]) -> Self {
        Reverb { params, changed: true, room: Vec::new(), at: 0, lines: Vec::new(), spreads: Vec::new(), cut: (1.0, 0.0), shelf: (0.0, 0.0, 0.0), first_turn: 1.0, left: 0 }
    }

    fn tune(&mut self) {
        self.changed = false;
        if self.room.is_empty() {
            self.room = vec![0.0; ROOM];
            self.lines = LENGTHS.iter().map(|&n| Line { held: vec![0.0; n], at: 0, gain: 0.0, pole: 0.0, last: 0.0 }).collect();
            self.spreads = [223, 337, 509].iter().map(|&n| Spread { held: vec![0.0; n], at: 0 }).collect();
        }
        // The spreading makes it last a little longer.
        let decay = self.params[0].clamp(100.0, 20000.0) * 0.001 * RATE * 0.92;
        // A turn is lost before the first of it is heard.
        self.first_turn = 10f32.powf(3.0 * LENGTHS.iter().sum::<usize>() as f32 / LINES as f32 / decay);
        let share = (self.params[4] * 0.01).clamp(0.1, 1.0);
        let cos = (TAU * self.params[3].clamp(20.0, 20000.0) / RATE).cos();
        for line in &mut self.lines {
            let n = line.held.len() as f32;
            line.gain = 10f32.powf(-3.0 * n / decay);
            // A one-pole filter that leaves the highs what their decay says.
            let r2 = 10f32.powf(-6.0 * n / decay * (1.0 / share - 1.0));
            line.pole = if r2 > 0.9999 { 0.0 } else {
                let (a, b) = (1.0 - r2, 1.0 - r2 * cos);
                ((b - (b * b - a * a).max(0.0).sqrt()) / a).clamp(0.0, 0.999)
            };
        }
        self.cut.0 = if self.params[9] >= 20000.0 { 1.0 } else { 1.0 - (-TAU * 1.35 * self.params[9].max(20.0) / RATE).exp() };
        self.shelf.0 = 1.0 - (-TAU * self.params[7].clamp(20.0, 1000.0) / RATE).exp();
        self.shelf.1 = gain(self.params[8]) - 1.0;
    }
}

impl Dsp for Reverb {
    fn set_param(&mut self, index: usize, value: f32) {
        let Some(p) = self.params.get_mut(index) else { return };
        if *p != value { (*p, self.changed) = (value, true); }
    }

    fn process(&mut self, buf: &mut Vec<f32>, channels: usize) -> usize {
        if self.changed { self.tune(); }
        if channels == 1 { *buf = buf.iter().flat_map(|s| [*s; 2]).collect(); }
        let frames = buf.len() / 2;
        let delay = |ms: f32| (ms.clamp(0.0, 300.0) * 0.001 * RATE) as usize;
        let (early, late) = (delay(self.params[1]), delay(self.params[1]) + delay(self.params[2]));
        if buf.iter().any(|s| *s != 0.0) {
            self.left = frames + late + (self.params[0] * 0.0018 * RATE) as usize + 8000;
        }
        let (wet, dry) = (gain(self.params[11]), gain(self.params[12]));
        let mix = (self.params[10] * 0.01).clamp(0.0, 1.0);
        let (tail, first) = (mix * std::f32::consts::FRAC_PI_2).sin_cos();
        let (first, tail) = (wet * first, wet * tail * TAIL * self.first_turn);
        let taps = EARLY.map(|ear| ear.map(|(ms, level)| (early + (ms * 0.001 * RATE) as usize, level)));
        let spreading = 0.65 * (self.params[5] * 0.01).clamp(0.0, 1.0);
        for frame in buf.as_chunks_mut::<2>().0 {
            let x = (frame[0] + frame[1]) * 0.5;
            self.cut.1 += (x - self.cut.1) * self.cut.0;
            self.shelf.2 += (self.cut.1 - self.shelf.2) * self.shelf.0;
            self.room[self.at] = self.cut.1 + self.shelf.2 * self.shelf.1;
            let back = |n: usize| self.room[(self.at + ROOM - n.min(ROOM - 1)) & (ROOM - 1)];
            let mut out = [frame[0] * dry, frame[1] * dry];
            if first > 0.0 {
                for (out, taps) in out.iter_mut().zip(&taps) {
                    *out += taps.iter().map(|&(n, level)| back(n) * level).sum::<f32>() * first;
                }
            }
            if tail > 0.0 {
                let mut x = back(late);
                for s in &mut self.spreads {
                    let old = s.held[s.at];
                    let into = x + old * spreading;
                    x = old - into * spreading;
                    s.held[s.at] = into;
                    s.at += 1;
                    if s.at == s.held.len() { s.at = 0; }
                }
                let mut v = [0.0; LINES];
                for (v, line) in v.iter_mut().zip(&mut self.lines) {
                    line.last = line.held[line.at] * line.gain * (1.0 - line.pole) + line.last * line.pole;
                    *v = line.last;
                }
                let sum: f32 = v.iter().sum::<f32>() * (2.0 / LINES as f32);
                for (n, (line, v)) in self.lines.iter_mut().zip(&v).enumerate() {
                    line.held[line.at] = v - sum + x * if n % 3 == 0 { 0.353_553_4 } else { -0.353_553_4 };
                    line.at += 1;
                    if line.at == line.held.len() { line.at = 0; }
                }
                for n in 0..LINES {
                    out[0] += v[n] * LEFT[n] * tail;
                    out[1] += v[n] * RIGHT[n] * tail;
                }
            }
            self.at = (self.at + 1) & (ROOM - 1);
            *frame = out;
        }
        self.left = self.left.saturating_sub(frames);
        if self.left == 0 {
            // Nothing is left of it but numbers too small to be worth their time.
            for line in &mut self.lines { line.held.fill(0.0); line.last = 0.0; }
            for s in &mut self.spreads { s.held.fill(0.0); }
            self.room.fill(0.0);
            (self.cut.1, self.shelf.2) = (0.0, 0.0);
        }
        2
    }

    fn settled(&self) -> bool {
        self.left == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Energy of the answer to an impulse, in dB, and the ms it takes to lose 25 dB.
    fn answer(params: [f32; 13]) -> (f32, f32) {
        let mut reverb = Reverb::new(params);
        let mut buf = vec![0.0; 48000 * 8];
        (buf[0], buf[1]) = (0.5, 0.5);
        reverb.process(&mut buf, 2);
        let energy: Vec<f32> = buf.as_chunks::<2>().0.iter().map(|f| f[0] * f[0] + f[1] * f[1]).collect();
        let all: f32 = energy.iter().sum();
        let mut rest = all;
        let end = energy.iter().position(|e| { rest -= e; rest < all * 10f32.powf(-2.5) }).unwrap();
        (10.0 * (all / 0.5).log10(), end as f32 / 48.0)
    }

    #[test]
    fn it_answers_like_the_original() {
        for (params, energy, end) in [
            ([1500.0, 7.0, 11.0, 5000.0, 50.0, 100.0, 100.0, 250.0, 0.0, 20000.0, 0.0, 0.0, -80.0], 4.5, 128.0),
            ([1500.0, 7.0, 11.0, 5000.0, 50.0, 100.0, 100.0, 250.0, 0.0, 20000.0, 100.0, 0.0, -80.0], -2.4, 467.0),
            ([1500.0, 7.0, 11.0, 5000.0, 86.0, 100.0, 100.0, 250.0, 0.0, 8300.0, 80.0, 0.0, -80.0], 0.6, 526.0),
            ([2000.0, 162.0, 88.0, 5000.0, 54.0, 79.0, 100.0, 250.0, 0.0, 1000.0, 100.0, 0.0, -80.0], -7.4, 987.0),
            ([550.0, 7.0, 5.5, 5000.0, 80.0, 100.0, 100.0, 250.0, -11.5, 1950.0, 88.0, 0.0, -80.0], -6.3, 210.0),
            ([3000.0, 25.0, 20.5, 1100.0, 80.0, 100.0, 100.0, 220.0, -11.5, 1000.0, 50.0, 0.0, -80.0], -9.2, 899.0),
        ] {
            let (e, t) = answer(params);
            println!("{:?}: {e:.1} dB, should be {energy}; {t:.0} ms, should be {end}", &params[..3]);
            assert!((e - energy).abs() < 2.5 && (0.7..1.4).contains(&(t / end)), "{params:?}: {e} dB, {t} ms");
        }
    }

    #[test]
    #[ignore]
    fn table() {
        let base = [1500.0, 7.0, 11.0, 5000.0, 50.0, 100.0, 100.0, 250.0, 0.0, 20000.0, 100.0, 0.0, -80.0];
        for (k, vs) in [(0usize, vec![1500.0f32, 300.0, 550.0, 1000.0, 3000.0]), (3, vec![2000.0]), (4, vec![25.0, 80.0, 100.0]), (5, vec![40.0]), (6, vec![30.0]), (8, vec![-11.5, -5.0]), (9, vec![500.0, 1000.0, 2000.0, 4000.0, 8000.0]), (10, vec![0.0, 25.0, 50.0, 75.0, 88.0])] {
            for v in vs {
                let mut p = base;
                p[k] = v;
                let (e, t) = answer(p);
                println!("TABLA {k} {v}: {e:.1} {t:.0}");
            }
        }
    }

    #[test]
    fn it_ends_in_silence() {
        let mut reverb = Reverb::new([500.0, 3.0, 4.0, 5000.0, 50.0, 100.0, 100.0, 250.0, 0.0, 5000.0, 50.0, 0.0, -80.0]);
        let mut buf = vec![0.5; 2048];
        reverb.process(&mut buf, 2);
        assert!(!reverb.settled());
        for _ in 0..60 {
            buf = vec![0.0; 2048];
            reverb.process(&mut buf, 2);
        }
        assert!(reverb.settled() && buf.iter().all(|s| s.abs() < 1.0e-5));
    }
}
