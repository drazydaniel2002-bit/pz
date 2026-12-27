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

/// One second-order section and what it remembers of each channel.
#[derive(Debug, Clone, Default)]
struct Section {
    b: [f32; 3],
    a: [f32; 2],
    memory: [[f32; 2]; 2],
}

impl Section {
    fn run(&mut self, buf: &mut [f32], channels: usize) {
        for frame in buf.chunks_exact_mut(channels) {
            for (s, m) in frame.iter_mut().zip(&mut self.memory) {
                let x = *s;
                let y = self.b[0] * x + m[0];
                m[0] = self.b[1] * x - self.a[0] * y + m[1];
                m[1] = self.b[2] * x - self.a[1] * y;
                *s = y;
            }
        }
        for m in self.memory.iter_mut().flatten() {
            // What is left of a sound long gone only costs time.
            if m.abs() < 1.0e-15 || !m.is_finite() {
                *m = 0.0;
            }
        }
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
    let root = 2.0 * a.sqrt() * alpha;
    // 12, 24 and 48 dB per octave: one, two and four sections.
    match band.kind {
        1 => vec![low(q)],
        2 => vec![low(q); 2],
        3 => vec![low(q); 4],
        4 => vec![high(q)],
        5 => vec![high(q); 2],
        6 => vec![high(q); 4],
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
        13 | 14 => {
            // 6 dB per octave: a single pole.
            let k = (w / 2.0).tan();
            let n = 1.0 / (1.0 + k);
            let a1 = (k - 1.0) * n;
            vec![if band.kind == 13 { ([k * n, k * n, 0.0], [a1, 0.0]) } else { ([n, -n, 0.0], [a1, 0.0]) }]
        }
        _ => Vec::new(),
    }
}

#[derive(Debug, Clone)]
pub struct MultibandEq {
    bands: [Band; BANDS],
    made: [Option<Band>; BANDS],
    sections: [Vec<Section>; BANDS],
}

impl MultibandEq {
    /// From the effect's parameters: filter, frequency, Q and gain of each band.
    pub fn new(param: impl Fn(usize) -> f32) -> Self {
        MultibandEq {
            bands: std::array::from_fn(|b| Band { kind: param(b * 4) as i32, hz: param(b * 4 + 1), q: param(b * 4 + 2), gain_db: param(b * 4 + 3) }),
            made: [None; BANDS],
            sections: Default::default(),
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

    fn process(&mut self, buf: &mut [f32], channels: usize) {
        if channels > 2 {
            return;
        }
        for ((band, made), run) in self.bands.iter().zip(&mut self.made).zip(&mut self.sections) {
            if *made != Some(*band) {
                let new = sections(*band);
                run.resize(new.len(), Section::default());
                for (section, (b, a)) in run.iter_mut().zip(new) {
                    // The memory stays: automation must not click.
                    (section.b, section.a) = (b, a);
                }
                *made = Some(*band);
            }
            for section in run {
                section.run(buf, channels);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a band leaves of a tone, in dB.
    fn response(kind: i32, hz: f32, q: f32, gain: f32, tone: f32) -> f32 {
        let mut eq = MultibandEq::new(|i| [kind as f32, hz, q, gain].get(i).copied().unwrap_or(0.0));
        let mut buf: Vec<f32> = (0..48000).flat_map(|i| [(i as f32 / RATE * tone * std::f32::consts::TAU).sin() * 0.5; 2]).collect();
        for block in buf.chunks_mut(2048) {
            eq.process(block, 2);
        }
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
