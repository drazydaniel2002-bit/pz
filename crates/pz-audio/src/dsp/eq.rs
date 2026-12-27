//! `FMOD_DSP_TYPE_MULTIBAND_EQ`: up to five filters in a row, made of the
//! usual second-order sections (Bristow-Johnson's formulas).

use super::Dsp;

const RATE: f32 = crate::studio::SAMPLE_RATE as f32;
pub const BANDS: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq)]
struct Band {
    /// `FMOD_DSP_MULTIBAND_EQ_FILTER_TYPE`.
    kind: i32,
    hz: f32,
    q: f32,
    gain_db: f32,
}

/// One second-order section and the two things it remembers, of the left and
/// the right.
#[derive(Debug, Clone, Default)]
struct Section {
    b: [f32; 3],
    a: [f32; 2],
    memory: [[f32; 2]; 2],
}

/// The sections of a whole equalizer, one after another on each frame. They
/// are run together because a section has to wait for its own last frame:
/// meanwhile the next ones work on the ones before.
fn run<const N: usize>(sections: &mut [Section; N], buf: &mut [f32]) {
    let each = |v: f32| Pair::new([v; 2]);
    let b = sections.each_ref().map(|s| s.b.map(each));
    let a = sections.each_ref().map(|s| s.a.map(each));
    let mut m = sections.each_ref().map(|s| s.memory.map(Pair::new));
    for frame in buf.as_chunks_mut::<2>().0 {
        let mut x = Pair::new(*frame);
        for n in 0..N {
            let y = b[n][0].by(x).plus(m[n][0]);
            m[n][0] = b[n][1].by(x).less(a[n][0].by(y)).plus(m[n][1]);
            m[n][1] = b[n][2].by(x).less(a[n][1].by(y));
            x = y;
        }
        *frame = x.get();
    }
    for (s, m) in sections.iter_mut().zip(m) {
        // What is left of a sound long gone only costs time.
        s.memory = m.map(|m| m.get().map(|m| if m.abs() < 1.0e-15 || !m.is_finite() { 0.0 } else { m }));
    }
}

/// The left and the right, worked on at once.
#[cfg(target_arch = "x86_64")]
#[derive(Clone, Copy)]
struct Pair(std::arch::x86_64::__m128);

#[cfg(target_arch = "x86_64")]
impl Pair {
    // SAFETY (all of them): SSE2 is part of x86_64.
    #[inline(always)]
    fn new(v: [f32; 2]) -> Pair { unsafe { Pair(std::arch::x86_64::_mm_setr_ps(v[0], v[1], 0.0, 0.0)) } }
    #[inline(always)]
    fn get(self) -> [f32; 2] {
        let mut out = [0.0; 4];
        unsafe { std::arch::x86_64::_mm_storeu_ps(out.as_mut_ptr(), self.0) };
        [out[0], out[1]]
    }
    #[inline(always)]
    fn by(self, o: Pair) -> Pair { unsafe { Pair(std::arch::x86_64::_mm_mul_ps(self.0, o.0)) } }
    #[inline(always)]
    fn plus(self, o: Pair) -> Pair { unsafe { Pair(std::arch::x86_64::_mm_add_ps(self.0, o.0)) } }
    #[inline(always)]
    fn less(self, o: Pair) -> Pair { unsafe { Pair(std::arch::x86_64::_mm_sub_ps(self.0, o.0)) } }
}

#[cfg(not(target_arch = "x86_64"))]
#[derive(Clone, Copy)]
struct Pair([f32; 2]);

#[cfg(not(target_arch = "x86_64"))]
impl Pair {
    fn new(v: [f32; 2]) -> Pair { Pair(v) }
    fn get(self) -> [f32; 2] { self.0 }
    fn by(self, o: Pair) -> Pair { Pair([self.0[0] * o.0[0], self.0[1] * o.0[1]]) }
    fn plus(self, o: Pair) -> Pair { Pair([self.0[0] + o.0[0], self.0[1] + o.0[1]]) }
    fn less(self, o: Pair) -> Pair { Pair([self.0[0] - o.0[0], self.0[1] - o.0[1]]) }
}

fn run_all(sections: &mut [Section], buf: &mut [f32]) {
    let (fours, rest) = sections.as_chunks_mut::<4>();
    fours.iter_mut().for_each(|s| run(s, buf));
    let (twos, rest) = rest.as_chunks_mut::<2>();
    twos.iter_mut().for_each(|s| run(s, buf));
    rest.as_chunks_mut::<1>().0.iter_mut().for_each(|s| run(s, buf));
}

fn run_mono(sections: &mut [Section], buf: &mut [f32]) {
    for s in sections {
        let ([b0, b1, b2], [a1, a2]) = (s.b, s.a);
        let [mut m0, mut m1] = [s.memory[0][0], s.memory[1][0]];
        for v in buf.iter_mut() {
            let x = *v;
            let y = b0 * x + m0;
            m0 = b1 * x - a1 * y + m1;
            m1 = b2 * x - a2 * y;
            *v = y;
        }
        let left = |m: f32| [if m.abs() < 1.0e-15 || !m.is_finite() { 0.0 } else { m }; 2];
        s.memory = [left(m0), left(m1)];
    }
}

/// `FMOD_DSP_TYPE_THREE_EQ`: the lows, the middle and the highs apart.
#[derive(Debug, Clone)]
pub struct ThreeEq {
    params: [f32; 6],
    low: Vec<Section>,
    high: Vec<Section>,
    spare: Vec<f32>,
}

impl ThreeEq {
    /// Gains of the three, and the two frequencies between them.
    pub fn new(params: [f32; 6]) -> Self {
        let mut eq = ThreeEq { params, low: Vec::new(), high: Vec::new(), spare: Vec::new() };
        eq.make();
        eq
    }

    fn make(&mut self) {
        let of = |kind: i32, hz: f32| sections(Band { kind, hz, q: std::f32::consts::FRAC_1_SQRT_2, gain_db: 0.0 }).into_iter()
            .map(|(b, a)| Section { b, a, memory: Default::default() }).collect();
        (self.low, self.high) = (of(1, self.params[3]), of(4, self.params[4]));
    }
}

impl Dsp for ThreeEq {
    fn set_param(&mut self, index: usize, value: f32) {
        let Some(p) = self.params.get_mut(index) else { return };
        if *p == value { return; }
        *p = value;
        if index >= 3 { self.make(); }
    }

    fn process(&mut self, buf: &mut Vec<f32>, channels: usize) -> usize {
        let run = |sections: &mut Vec<Section>, buf: &mut [f32]| if channels == 2 { run_all(sections, buf) } else { run_mono(sections, buf) };
        let [low, middle, high] = [0, 1, 2].map(|i| 10f32.powf(self.params[i] / 20.0));
        let whole = std::mem::take(&mut self.spare);
        let (mut lows, mut highs) = (buf.clone(), whole);
        highs.clone_from(buf);
        run(&mut self.low, &mut lows);
        run(&mut self.high, &mut highs);
        for ((v, l), h) in buf.iter_mut().zip(&lows).zip(&highs) { *v = l * low + (*v - l - h) * middle + h * high; }
        self.spare = highs;
        channels
    }

    fn settled(&self) -> bool {
        self.low.iter().chain(&self.high).all(|s| s.memory == [[0.0; 2]; 2])
    }
}

/// The sections of a band: `(b, a)`, already divided by `a0`.
fn sections(band: Band) -> Vec<([f32; 3], [f32; 2])> {
    let hz = band.hz.clamp(10.0, RATE * 0.49);
    let q = band.q.max(0.05);
    let w = std::f32::consts::TAU * hz / RATE;
    let (sin, cos) = w.sin_cos();
    let section = |b: [f32; 3], a: [f32; 3]| (b.map(|v| v / a[0]), [a[1] / a[0], a[2] / a[0]]);
    let low = |q: f32| {
        let alpha = sin / (2.0 * q);
        section([(1.0 - cos) / 2.0, 1.0 - cos, (1.0 - cos) / 2.0], [1.0 + alpha, -2.0 * cos, 1.0 - alpha])
    };
    let high = |q: f32| {
        let alpha = sin / (2.0 * q);
        section([(1.0 + cos) / 2.0, -(1.0 + cos), (1.0 + cos) / 2.0], [1.0 + alpha, -2.0 * cos, 1.0 - alpha])
    };
    let alpha = sin / (2.0 * q);
    let a = 10f32.powf(band.gain_db / 40.0);
    // The shelves do not look at the Q.
    let root = 2.0 * a.sqrt() * sin * std::f32::consts::FRAC_1_SQRT_2;
    if matches!(band.kind, 7..=9) && band.gain_db == 0.0 { return Vec::new(); }
    // 12, 24 and 48 dB per octave: one, two and four sections that share the Q.
    match band.kind {
        1 => vec![low(q)],
        2 => vec![low(q.sqrt()); 2],
        3 => vec![low(q.sqrt().sqrt()); 4],
        4 => vec![high(q)],
        5 => vec![high(q.sqrt()); 2],
        6 => vec![high(q.sqrt().sqrt()); 4],
        7 => vec![section(
            [a * ((a + 1.0) - (a - 1.0) * cos + root), 2.0 * a * ((a - 1.0) - (a + 1.0) * cos), a * ((a + 1.0) - (a - 1.0) * cos - root)],
            [(a + 1.0) + (a - 1.0) * cos + root, -2.0 * ((a - 1.0) + (a + 1.0) * cos), (a + 1.0) + (a - 1.0) * cos - root],
        )],
        8 => vec![section(
            [a * ((a + 1.0) + (a - 1.0) * cos + root), -2.0 * a * ((a - 1.0) + (a + 1.0) * cos), a * ((a + 1.0) + (a - 1.0) * cos - root)],
            [(a + 1.0) - (a - 1.0) * cos + root, 2.0 * ((a - 1.0) - (a + 1.0) * cos), (a + 1.0) - (a - 1.0) * cos - root],
        )],
        9 => vec![section([1.0 + alpha * a, -2.0 * cos, 1.0 - alpha * a], [1.0 + alpha / a, -2.0 * cos, 1.0 - alpha / a])],
        10 => vec![section([alpha, 0.0, -alpha], [1.0 + alpha, -2.0 * cos, 1.0 - alpha])],
        11 => vec![section([1.0, -2.0 * cos, 1.0], [1.0 + alpha, -2.0 * cos, 1.0 - alpha])],
        12 => vec![section([1.0 - alpha, -2.0 * cos, 1.0 + alpha], [1.0 + alpha, -2.0 * cos, 1.0 - alpha])],
        // 6 dB per octave: a single pole.
        13 => {
            let left = (-w).exp();
            vec![([1.0 - left, 0.0, 0.0], [-left, 0.0])]
        }
        14 => {
            let k = (w / 2.0).tan();
            let n = 1.0 / (1.0 + k);
            vec![([n, -n, 0.0], [(k - 1.0) * n, 0.0])]
        }
        _ => Vec::new(),
    }
}

#[derive(Debug, Clone)]
pub struct MultibandEq {
    bands: [Band; BANDS],
    made: [Option<Band>; BANDS],
    /// Those of every band in a row, and how many each has.
    sections: Vec<Section>,
    counts: [usize; BANDS],
}

impl MultibandEq {
    /// From the effect's parameters: filter, frequency, Q and gain of each band.
    pub fn new(param: impl Fn(usize) -> f32) -> Self {
        MultibandEq {
            bands: std::array::from_fn(|b| Band { kind: param(b * 4) as i32, hz: param(b * 4 + 1), q: param(b * 4 + 2), gain_db: param(b * 4 + 3) }),
            made: [None; BANDS],
            sections: Vec::new(),
            counts: [0; BANDS],
        }
    }
}

impl Dsp for MultibandEq {
    fn set_param(&mut self, index: usize, value: f32) {
        let Some(band) = self.bands.get_mut(index / 4) else { return };
        match index % 4 {
            0 => band.kind = value as i32,
            1 => band.hz = value,
            2 => band.q = value,
            _ => band.gain_db = value,
        }
    }

    fn process(&mut self, buf: &mut Vec<f32>, channels: usize) -> usize {
        let mut from = 0;
        for ((band, made), count) in self.bands.iter().zip(&mut self.made).zip(&mut self.counts) {
            if *made != Some(*band) {
                let new = sections(*band);
                // The memory stays: automation must not click.
                let mut memory = self.sections[from..from + *count].iter().map(|s| s.memory).collect::<Vec<_>>();
                memory.resize(new.len(), Default::default());
                let many = new.len();
                let new = new.into_iter().zip(memory).map(|((b, a), memory)| Section { b, a, memory });
                self.sections.splice(from..from + *count, new);
                *count = many;
                *made = Some(*band);
            }
            from += *count;
        }
        if channels == 2 {
            run_all(&mut self.sections, buf);
        } else {
            run_mono(&mut self.sections, buf);
        }
        channels
    }

    fn settled(&self) -> bool {
        self.sections.iter().all(|s| s.memory == [[0.0; 2]; 2])
    }

    // At rest it keeps what it remembers: going on from there is closer to
    // what it would have been than from nothing.
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a band leaves of a tone, in dB.
    fn response(kind: i32, hz: f32, q: f32, gain: f32, tone: f32) -> f32 {
        let mut eq = MultibandEq::new(|i| [kind as f32, hz, q, gain].get(i).copied().unwrap_or(0.0));
        let mut buf: Vec<f32> = (0..48000).flat_map(|i| [(i as f32 / RATE * tone * std::f32::consts::TAU).sin() * 0.5; 2]).collect();
        eq.process(&mut buf, 2);
        let level = buf[48000..].iter().map(|s| s * s).sum::<f32>() / 48000.0;
        10.0 * (level / 0.125).log10()
    }

    #[test]
    fn filters_pass_and_stop_what_they_should() {
        assert!(response(1, 1000.0, 0.707, 0.0, 100.0).abs() < 0.2);
        assert!((response(1, 1000.0, 0.707, 0.0, 1000.0) + 3.0).abs() < 0.3);
        assert!(response(1, 1000.0, 0.707, 0.0, 8000.0) < -34.0);
        assert!(response(2, 1000.0, 0.707, 0.0, 8000.0) < -68.0);
        assert!(response(4, 1000.0, 0.707, 0.0, 100.0) < -38.0);
        assert!(response(4, 1000.0, 0.707, 0.0, 10000.0).abs() < 0.2);
        assert!((response(7, 500.0, 0.707, 6.0, 50.0) - 6.0).abs() < 0.3);
        assert!((response(8, 2000.0, 0.707, -6.0, 15000.0) + 6.0).abs() < 0.3);
        assert!((response(9, 1000.0, 1.0, 9.0, 1000.0) - 9.0).abs() < 0.2);
        assert!(response(11, 1000.0, 1.0, 0.0, 1000.0) < -30.0);
        assert!((response(13, 1000.0, 1.0, 0.0, 1000.0) + 3.0).abs() < 0.3);
        assert!(response(0, 1000.0, 1.0, 12.0, 1000.0).abs() < 0.01);
    }
}
