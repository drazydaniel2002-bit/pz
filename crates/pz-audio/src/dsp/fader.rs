//! `FMOD_DSP_TYPE_FADER`: a gain in dB.

use super::Dsp;

#[derive(Debug, Clone)]
pub struct Fader {
    pub gain_db: f32,
    /// The gain the last block ended with.
    pub(crate) last: Option<f32>,
}

impl Fader {
    fn gain(&self) -> f32 {
        if self.gain_db <= -80.0 { 0.0 } else { 10f32.powf(self.gain_db / 20.0) }
    }
}

impl Dsp for Fader {
    fn set_param(&mut self, index: usize, value: f32) {
        if index == 0 {
            self.gain_db = value;
        }
    }

    fn process(&mut self, buf: &mut Vec<f32>, channels: usize) -> usize {
        let g = self.gain();
        let from = self.last.replace(g).unwrap_or(g);
        super::ramp(buf, channels, [from; 2], [g; 2]);
        channels
    }

    fn mutes(&self) -> bool {
        self.gain() == 0.0 && self.last.unwrap_or(0.0) == 0.0
    }

    fn rest(&mut self, _frames: usize) {
        self.last = Some(self.gain());
    }
}
