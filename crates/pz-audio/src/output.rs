//! Live output: a thread mixes stereo blocks of a [`Studio`] ahead of time and
//! the default device plays them through cpal, resampled when it does not run
//! at 48 kHz. The device asks at moments of its own and cannot wait: mixing
//! when it does, with the game holding the studio, is heard as crackle.

use crate::dsp::dynamics::Limiter;
use crate::dsp::Dsp;
use crate::studio::{hold, Studio, SAMPLE_RATE};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Frames the studio mixes per call.
const BLOCK: usize = 512;
/// Frames the ring holds, a power of two.
const RING: usize = 16384;
/// Frames kept ready: 43 ms, and up to a third of a second on a computer
/// that does not keep up with that.
const AHEAD: usize = BLOCK * 4;
const MOST_AHEAD: usize = RING - BLOCK;

/// Mixed frames on their way from the mixing thread to the device's.
struct Ring {
    frames: Vec<[AtomicU32; 2]>,
    /// Frames written and read so far.
    written: AtomicUsize,
    read: AtomicUsize,
    /// How many to keep ready.
    ahead: AtomicUsize,
    gaps: AtomicU32,
    /// The loudest sample, as bits, and the time spent mixing, in
    /// microseconds, since last asked.
    peak: AtomicU32,
    busy: AtomicU32,
    stop: AtomicBool,
}

impl Ring {
    fn new() -> Self {
        Self {
            frames: (0..RING).map(|_| [AtomicU32::new(0), AtomicU32::new(0)]).collect(),
            written: AtomicUsize::new(0),
            read: AtomicUsize::new(0),
            ahead: AtomicUsize::new(AHEAD),
            gaps: AtomicU32::new(0),
            peak: AtomicU32::new(0),
            busy: AtomicU32::new(0),
            stop: AtomicBool::new(false),
        }
    }

    fn ready(&self) -> usize {
        self.written.load(Ordering::Acquire).wrapping_sub(self.read.load(Ordering::Acquire))
    }

    /// Only the mixing thread, and only with room for it.
    fn push(&self, block: &[f32]) {
        let at = self.written.load(Ordering::Relaxed);
        for (i, frame) in block.chunks_exact(2).enumerate() {
            let slot = &self.frames[at.wrapping_add(i) % RING];
            slot[0].store(frame[0].to_bits(), Ordering::Relaxed);
            slot[1].store(frame[1].to_bits(), Ordering::Relaxed);
        }
        self.written.store(at.wrapping_add(block.len() / 2), Ordering::Release);
    }

    /// Only the device's thread.
    fn pop(&self) -> Option<[f32; 2]> {
        let at = self.read.load(Ordering::Relaxed);
        if at == self.written.load(Ordering::Acquire) { return None; }
        let slot = &self.frames[at % RING];
        let frame = [0, 1].map(|k| f32::from_bits(slot[k].load(Ordering::Relaxed)));
        self.read.store(at.wrapping_add(1), Ordering::Release);
        Some(frame)
    }
}

/// Keeps the ring full until told to stop.
fn mix_ahead(studio: &Mutex<Studio>, ring: &Ring) {
    let mut block = vec![0f32; BLOCK * 2];
    // Sounds of every kind add up: too many at once are turned down, not cut.
    let mut limiter = Limiter::new(80.0, -0.3, 0.0, true);
    let mut faults = 0;
    while !ring.stop.load(Ordering::Acquire) {
        if ring.ready() + BLOCK > ring.ahead.load(Ordering::Relaxed).max(BLOCK) {
            // The device's thread wakes it as it takes frames.
            std::thread::park_timeout(Duration::from_millis(5));
            continue;
        }
        block.fill(0.0);
        let begun = Instant::now();
        // A fault while the game held it leaves the sounds as they were, and
        // one here costs what was playing: this thread never ends, nor
        // leaves the studio locked for the game.
        let mixed = std::panic::catch_unwind(AssertUnwindSafe(|| hold(studio).mix(&mut block)));
        if mixed.is_err() {
            hold(studio).recover();
            block.fill(0.0);
            faults += 1;
            // A second fault right after the first would never stop.
            if faults > 200 { return; }
        }
        limiter.process(&mut block, 2);
        ring.busy.fetch_add(begun.elapsed().as_micros() as u32, Ordering::Relaxed);
        // One bad sample would stay in the limiter for good.
        if block.iter().any(|s| !s.is_finite()) {
            block.fill(0.0);
            limiter = Limiter::new(80.0, -0.3, 0.0, true);
        }
        let peak = block.iter().fold(0f32, |p, s| p.max(s.abs()));
        if peak > f32::from_bits(ring.peak.load(Ordering::Relaxed)) { ring.peak.store(peak.to_bits(), Ordering::Relaxed); }
        ring.push(&block);
    }
}

/// How the output has done since it was last asked.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Health {
    /// Times the device found nothing ready.
    pub gaps: u32,
    /// The loudest sample.
    pub peak: f32,
    /// Seconds spent mixing.
    pub mixing: f32,
    /// Milliseconds kept ready.
    pub ahead: u32,
}

/// Keeps the device stream alive; dropping it stops playback.
pub struct Output {
    stream: Option<cpal::Stream>,
    ring: Arc<Ring>,
    mixer: Option<std::thread::JoinHandle<()>>,
    pub device_rate: u32,
    pub device_channels: u16,
    pub device_name: String,
    pub device_format: cpal::SampleFormat,
}

impl Drop for Output {
    fn drop(&mut self) {
        self.ring.stop.store(true, Ordering::Release);
        if let Some(mixer) = self.mixer.take() {
            mixer.thread().unpark();
            let _ = mixer.join();
        }
    }
}

/// Takes 48 kHz stereo from the ring and converts it to the device rate.
struct Feeder {
    ring: Arc<Ring>,
    /// The two frames being played between, and how far.
    from: [f32; 2],
    to: [f32; 2],
    at: f64,
    step: f64,
    /// Whether the last frame was missing.
    dry: bool,
}

impl Feeder {
    fn new(ring: Arc<Ring>, device_rate: u32) -> Self {
        Self { ring, from: [0.0; 2], to: [0.0; 2], at: 1.0, step: f64::from(SAMPLE_RATE) / f64::from(device_rate.max(1)), dry: true }
    }

    fn next(&mut self) -> [f32; 2] {
        // After a gap, only with the whole margin again: one at a time they
        // would all be late.
        let ahead = self.ring.ahead.load(Ordering::Relaxed);
        if self.dry && self.ring.ready() + BLOCK <= ahead { return self.to.map(|v| v * 0.99); }
        if let Some(frame) = self.ring.pop() {
            self.dry = false;
            return frame;
        }
        self.dry = true;
        self.ring.gaps.fetch_add(1, Ordering::Relaxed);
        self.ring.ahead.store((ahead + BLOCK).min(MOST_AHEAD), Ordering::Relaxed);
        self.to.map(|v| v * 0.99)
    }

    fn frame(&mut self) -> [f32; 2] {
        while self.at >= 1.0 {
            self.at -= 1.0;
            self.from = self.to;
            self.to = self.next();
        }
        let t = self.at as f32;
        self.at += self.step;
        [0, 1].map(|k| self.from[k] + (self.to[k] - self.from[k]) * t)
    }
}

impl Output {
    /// How it has done since the last call.
    pub fn health(&self) -> Health {
        let ring = &self.ring;
        Health {
            gaps: ring.gaps.swap(0, Ordering::Relaxed),
            peak: f32::from_bits(ring.peak.swap(0, Ordering::Relaxed)),
            mixing: ring.busy.swap(0, Ordering::Relaxed) as f32 / 1e6,
            ahead: (ring.ahead.load(Ordering::Relaxed) * 1000 / SAMPLE_RATE as usize) as u32,
        }
    }

    /// Plays `studio` from here on. The mixing thread calls `begin` first
    /// (for its priority).
    pub fn start(studio: Arc<Mutex<Studio>>, begin: fn()) -> Result<Output, String> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or("no audio output device")?;
        let config = device.default_output_config().map_err(|e| e.to_string())?;
        let device_rate = config.sample_rate().0;
        let device_channels = config.channels();
        let device_format = config.sample_format();
        let device_name = device.name().unwrap_or_default();
        let ring = Arc::new(Ring::new());
        let mixer = {
            let ring = ring.clone();
            std::thread::Builder::new().name("sound mixer".into()).spawn(move || {
                begin();
                mix_ahead(&studio, &ring);
            }).map_err(|e| e.to_string())?
        };
        let waker = mixer.thread().clone();
        let mut feeder = Feeder::new(ring.clone(), device_rate);
        // From here on dropping it ends the thread.
        let mut output = Output { stream: None, ring, mixer: Some(mixer), device_rate, device_channels, device_name, device_format };
        let ch = device_channels.max(1) as usize;
        let err = |e| eprintln!("pz-audio: output stream error: {e}");
        macro_rules! stream {
            ($t:ty, $convert:expr) => {
                device.build_output_stream(
                    &config.into(),
                    move |data: &mut [$t], _: &cpal::OutputCallbackInfo| {
                        for frame in data.chunks_mut(ch) {
                            let [l, r] = feeder.frame();
                            for (k, s) in frame.iter_mut().enumerate() {
                                // A single speaker plays both sides.
                                let v = match k {
                                    0 if ch == 1 => (l + r) * 0.5,
                                    0 => l,
                                    1 => r,
                                    _ => 0.0,
                                };
                                *s = $convert(v.clamp(-1.0, 1.0));
                            }
                        }
                        waker.unpark();
                    },
                    err,
                    None,
                )
            };
        }
        let stream = match device_format {
            cpal::SampleFormat::F32 => stream!(f32, |v: f32| v),
            cpal::SampleFormat::F64 => stream!(f64, |v: f32| f64::from(v)),
            cpal::SampleFormat::I16 => stream!(i16, |v: f32| (v * 32767.0) as i16),
            cpal::SampleFormat::I32 => stream!(i32, |v: f32| (f64::from(v) * 2_147_483_647.0) as i32),
            cpal::SampleFormat::U16 => stream!(u16, |v: f32| ((v + 1.0) * 32767.5) as u16),
            cpal::SampleFormat::U8 => stream!(u8, |v: f32| ((v + 1.0) * 127.5) as u8),
            other => return Err(format!("unsupported sample format {other:?}")),
        }
        .map_err(|e| e.to_string())?;
        stream.play().map_err(|e| e.to_string())?;
        output.stream = Some(stream);
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn play(feeder: &mut Feeder, frames: usize) -> Vec<f32> {
        (0..frames).map(|_| feeder.frame()[0]).collect()
    }

    #[test]
    fn what_was_mixed_comes_out_in_order_and_whole() {
        let ring = Arc::new(Ring::new());
        let mut feeder = Feeder::new(ring.clone(), SAMPLE_RATE);
        let mut sent = 0;
        let mut heard = Vec::new();
        for _ in 0..200 {
            while ring.ready() + BLOCK <= AHEAD {
                let block: Vec<f32> = (0..BLOCK).flat_map(|i| [((sent + i) % 1000) as f32; 2]).collect();
                ring.push(&block);
                sent += BLOCK;
            }
            heard.extend(play(&mut feeder, 480));
        }
        let first = heard.iter().position(|&v| v == 1.0).unwrap();
        assert!(first <= 3, "{first}");
        for (i, &v) in heard[first..].iter().enumerate() { assert_eq!(v, ((i + 1) % 1000) as f32); }
        assert_eq!(ring.gaps.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_late_mixer_gets_more_margin() {
        let ring = Arc::new(Ring::new());
        let mut feeder = Feeder::new(ring.clone(), 44_100);
        let block = [0.5f32; BLOCK * 2];
        for _ in 0..4 { ring.push(&block); }
        let heard = play(&mut feeder, BLOCK * 5);
        assert_eq!(ring.gaps.load(Ordering::Relaxed), 1);
        assert_eq!(ring.ahead.load(Ordering::Relaxed), AHEAD + BLOCK);
        // It dies away instead of being cut.
        assert!(heard.windows(2).all(|w| (w[1] - w[0]).abs() <= 0.5 + 1e-6) && heard.last().unwrap().abs() < 0.3);
        // And waits for the whole margin before it goes on.
        ring.push(&block);
        play(&mut feeder, 100);
        assert_eq!(ring.ready(), BLOCK);
    }
}
