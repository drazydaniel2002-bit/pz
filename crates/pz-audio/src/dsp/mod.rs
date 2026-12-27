//! The FMOD core DSP effects the game's banks use. Effects without an
//! implementation here pass the signal through.
//!
//! Each effect processes interleaved blocks in place and takes its
//! parameters in the order of the matching `FMOD_DSP_<TYPE>_*` indices.

pub mod dynamics;
pub mod echo;
pub mod eq;
pub mod fader;
pub mod pan;
pub mod reverb;

/// How a signal in stereo compares with what it would be in the five speakers
/// the original mixes for, where the compressors and the limiter go by it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spread {
    /// The power of all its channels, against that of the two.
    pub power: f32,
    /// Its loudest channel, against the loudest of the two.
    pub peak: f32,
    /// A spatializer put it where it is.
    pub placed: bool,
}

impl Default for Spread {
    fn default() -> Self {
        Spread { power: 1.0, peak: 1.0, placed: false }
    }
}

/// A processing effect on interleaved audio.
pub trait Dsp: Send {
    /// Works on a block of `channels` (1 or 2) and says how many come out.
    fn process(&mut self, buf: &mut Vec<f32>, channels: usize) -> usize;
    /// How the next block compares with the five speakers.
    fn set_input(&mut self, _input: Spread) {}
    /// The same for what it gives, when it changes it.
    fn spread(&self) -> Option<Spread> {
        None
    }

    /// Whether it listens to other sounds and not to its own.
    fn keyed(&self) -> bool {
        false
    }

    /// What they are in the block to come, in stereo. Empty when silent.
    fn set_key(&mut self, _key: &[f32]) {}

    /// Listener-relative source position (x right, y up, z forward), for
    /// effects that spatialise.
    fn set_position(&mut self, _relative: [f32; 3]) {}

    /// Set a float parameter by its `FMOD_DSP_<TYPE>_*` index (automation).
    fn set_param(&mut self, _index: usize, _value: f32) {}

    /// Whether silence comes out whatever goes in, from the last block on.
    fn mutes(&self) -> bool {
        false
    }

    /// Whether silence that goes in comes out as such: nothing is left of
    /// what it heard before.
    fn settled(&self) -> bool {
        true
    }

    /// Instead of `process`, for so many frames nobody hears.
    fn rest(&mut self, _frames: usize) {}
}

/// Multiply a block by a gain for each side that goes from one value to
/// another: a level that jumps from block to block is heard as a buzz.
pub fn ramp(buf: &mut [f32], channels: usize, from: [f32; 2], to: [f32; 2]) {
    if from == to {
        if to == [1.0; 2] { return; }
        if to[0] == to[1] {
            buf.iter_mut().for_each(|s| *s *= to[0]);
        } else {
            for frame in buf.chunks_exact_mut(channels) {
                for (c, s) in frame.iter_mut().enumerate() {
                    *s *= to[c.min(1)];
                }
            }
        }
        return;
    }
    let step = 1.0 / (buf.len() / channels).max(1) as f32;
    if channels == 2 {
        let by = [to[0] - from[0], to[1] - from[1]];
        for (i, frame) in buf.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            let t = (i as i32 + 1) as f32 * step;
            *frame = [frame[0] * (from[0] + by[0] * t), frame[1] * (from[1] + by[1] * t)];
        }
        return;
    }
    for (i, frame) in buf.chunks_exact_mut(channels).enumerate() {
        let t = (i + 1) as f32 * step;
        for (c, s) in frame.iter_mut().enumerate() {
            let c = c.min(1);
            *s *= from[c] + (to[c] - from[c]) * t;
        }
    }
}

use crate::bank::{effect_type, Effect, ParamValue};

/// Build the runtime DSP for a bank effect, or `None` for effects that do
/// not change the signal or are not ported yet. `event_range` is the owning
/// event's min/max distance, used by spatialisers that do not override it.
pub fn from_effect(e: &Effect, _rate: u32, event_range: (f32, f32)) -> Option<Box<dyn Dsp>> {
    let f = |i: usize| e.params.get(i).map_or(0.0, ParamValue::as_f32);
    let b = |i: usize| matches!(e.params.get(i), Some(ParamValue::Bool(true)));
    match e.kind {
        effect_type::FADER => Some(Box::new(fader::Fader { gain_db: f(0), last: None })),
        effect_type::PAN => {
            let i = |k: usize| match e.params.get(k) {
                Some(ParamValue::Int(v)) => *v,
                _ => 0,
            };
            let mut p = pan::Pan::new();
            p.rolloff = pan::Rolloff::from_index(i(11));
            (p.min_distance, p.max_distance) = if b(23) { (f(12), f(13)) } else { event_range };
            p.extent_mode = i(14);
            p.sound_size = f(15);
            p.min_extent = f(16);
            Some(Box::new(p))
        }
        effect_type::LIMITER => Some(Box::new(dynamics::Limiter::new(f(0), f(1), f(2), b(3)))),
        effect_type::COMPRESSOR => {
            let keyed = matches!(e.params.get(5), Some(ParamValue::Data(d)) if d.first().is_some_and(|b| *b != 0));
            Some(Box::new(dynamics::Compressor::new(f(0), f(1), f(2), f(3), f(4), keyed)))
        }
        effect_type::ECHO => Some(Box::new(echo::Echo::new(f(0), f(1), f(2), f(3)))),
        effect_type::SFX_REVERB => Some(Box::new(reverb::Reverb::new(std::array::from_fn(f)))),
        effect_type::THREE_EQ => Some(Box::new(eq::ThreeEq::new(std::array::from_fn(f)))),
        effect_type::MULTIBAND_EQ => Some(Box::new(eq::MultibandEq::new(f))),
        _ => None,
    }
}
