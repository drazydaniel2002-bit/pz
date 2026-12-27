//! The FMOD core DSP effects the game's banks use. Effects without an
//! implementation here pass the signal through.
//!
//! Each effect processes interleaved blocks in place and takes its
//! parameters in the order of the matching `FMOD_DSP_<TYPE>_*` indices.

pub mod dynamics;
pub mod eq;
pub mod fader;
pub mod pan;

/// A processing effect on interleaved audio.
pub trait Dsp: Send {
    fn process(&mut self, buf: &mut [f32], channels: usize);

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
        false
    }

    /// Instead of `process`, for a block nobody hears.
    fn rest(&mut self) {}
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
        effect_type::LIMITER => Some(Box::new(dynamics::Limiter::new(f(0), f(1), f(2)))),
        effect_type::COMPRESSOR => Some(Box::new(dynamics::Compressor::new(f(0), f(1), f(2), f(3), f(4)))),
        effect_type::MULTIBAND_EQ => Some(Box::new(eq::MultibandEq::new(f))),
        _ => None,
    }
}
