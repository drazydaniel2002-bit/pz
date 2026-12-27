//! `FMOD_DSP_TYPE_ECHO`: the sound again after a while, and again.

use super::Dsp;

const RATE: f32 = crate::studio::SAMPLE_RATE as f32;

#[derive(Debug, Clone)]
pub struct Echo {
    delay_ms: f32,
    /// In hundredths.
    feedback: f32,
    dry_db: f32,
    wet_db: f32,
    /// What it heard, in as many channels as it hears.
    line: Vec<f32>,
    at: usize,
    /// Samples until nothing is left of it.
    left: usize,
}

fn gain(db: f32) -> f32 {
    if db <= -80.0 { 0.0 } else { 10f32.powf(db / 20.0) }
}

impl Echo {
    pub fn new(delay_ms: f32, feedback: f32, dry_db: f32, wet_db: f32) -> Self {
        Echo { delay_ms, feedback, dry_db, wet_db, line: Vec::new(), at: 0, left: 0 }
    }
}

impl Dsp for Echo {
    fn set_param(&mut self, index: usize, value: f32) {
        match index {
            0 => self.delay_ms = value,
            1 => self.feedback = value,
            2 => self.dry_db = value,
            3 => self.wet_db = value,
            _ => {}
        }
    }

    fn process(&mut self, buf: &mut Vec<f32>, channels: usize) -> usize {
        let length = ((self.delay_ms.clamp(1.0, 5000.0) * 0.001 * RATE) as usize).max(1) * channels;
        if self.line.len() != length {
            self.line = vec![0.0; length];
            self.at = 0;
        }
        let back = (self.feedback * 0.01).clamp(0.0, 0.99);
        if buf.iter().any(|s| *s != 0.0) {
            let times = if back > 0.0 { (1.0e-5f32.ln() / back.ln()).ceil().max(1.0) as usize } else { 1 };
            self.left = buf.len() + length * times;
        }
        let (dry, wet) = (gain(self.dry_db), gain(self.wet_db));
        for s in buf.iter_mut() {
            let old = std::mem::replace(&mut self.line[self.at], 0.0);
            self.line[self.at] = *s + old * back;
            *s = *s * dry + old * wet;
            self.at += 1;
            if self.at == length { self.at = 0; }
        }
        self.left = self.left.saturating_sub(buf.len());
        channels
    }

    fn settled(&self) -> bool {
        self.left == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sound_comes_back_after_its_delay() {
        let mut echo = Echo::new(100.0, 50.0, -80.0, 0.0);
        let mut buf = vec![0.0; 48000];
        buf[0] = 1.0;
        echo.process(&mut buf, 1);
        assert_eq!((buf[0], buf[4800], buf[9600], buf[4801]), (0.0, 1.0, 0.5, 0.0));
        assert!(!echo.settled());
        for _ in 0..3 { echo.process(&mut vec![0.0; 48000], 1); }
        assert!(echo.settled());
    }
}
