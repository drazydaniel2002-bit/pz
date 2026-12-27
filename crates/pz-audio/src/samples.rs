//! The banks' samples, decoded away from the sound callback.
//!
//! A sample is decoded once and kept, as 16-bit audio at the mixer's rate,
//! while there is room for it. Long ones (music, rain, wind) only keep their
//! first half second: the rest is decoded a little ahead of the voice that
//! plays it. With [`Decoding::start`] a thread does the work, so neither the
//! device's callback nor the game waits for it; without it, decoding happens
//! on the spot (tests and offline rendering).

use crate::fsb5::{chunk, Codec};
use crate::studio::SAMPLE_RATE;
use crate::vorbis::setup_crc;
use crate::vorbis_setup::SetupHeaders;
use crate::BankFile;
use lewton::audio::{read_audio_packet_generic, PreviousWindowRight};
use lewton::header::{IdentHeader, SetupHeader};
use lewton::samples::InterleavedSamples;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// Samples longer than this are played from a stream.
const LONG_SECONDS: u32 = 8;
/// Frames of a long sample kept at hand.
const HEAD: usize = SAMPLE_RATE as usize / 2;
/// Frames a stream keeps decoded ahead of its voice.
const AHEAD: usize = SAMPLE_RATE as usize * 3 / 4;
/// Room for decoded samples nobody is playing.
const KEPT_BYTES: usize = 48 << 20;

/// `audio` starts of FADPCM frames, their size and the frames each holds.
const FADPCM_BLOCK: usize = 0x8c;
const FADPCM_FRAMES: usize = 256;
const FADPCM_COEFFICIENTS: [(i32, i32); 7] = [(0, 0), (60, 0), (122, 60), (115, 52), (98, 55), (0, 0), (0, 0)];

/// One FADPCM block of one channel: a 12-byte header (eight predictors, eight
/// shifts, the last two samples) and eight groups of 32 nibbles.
fn fadpcm_block(b: &[u8], mut put: impl FnMut(usize, i16)) {
    let u32_at = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
    let i16_at = |o: usize| i32::from(i16::from_le_bytes(b[o..o + 2].try_into().unwrap()));
    let (predictors, shifts) = (u32_at(0), u32_at(4));
    let (mut last, mut before) = (i16_at(8), i16_at(10));
    let mut n = 0;
    for group in 0..8 {
        let (c1, c2) = FADPCM_COEFFICIENTS[((predictors >> (group * 4)) & 0xf) as usize % 7];
        let shift = 22 - ((shifts >> (group * 4)) & 0xf) as i32;
        for word in 0..4 {
            let nibbles = u32_at(0x0c + 0x10 * group + 4 * word);
            for k in 0..8 {
                let step = (((nibbles >> (k * 4)) << 28) as i32) >> shift;
                let s = ((step - before * c2 + last * c1) >> 6).clamp(-32768, 32767);
                put(n, s as i16);
                n += 1;
                before = last;
                last = s;
            }
        }
    }
}

enum Coding {
    Vorbis { ident: Box<IdentHeader>, setup: Box<SetupHeader>, window: PreviousWindowRight },
    FAdpcm,
    Pcm { bytes: usize, float: bool },
}

/// Why a sample cannot be decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fault {
    NoSample,
    /// Its Vorbis setup packet is not in the FMOD library that was read.
    MissingSetup(u32),
    Coding(String),
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Fault::NoSample => write!(f, "the bank has no such sample"),
            Fault::MissingSetup(c) => write!(f, "no Vorbis setup packet {c:08x}"),
            Fault::Coding(c) => write!(f, "{c}"),
        }
    }
}

/// Decodes one sample of a bank, block after block, at its own rate.
struct SampleDecoder {
    bank: Arc<BankFile>,
    index: usize,
    coding: Coding,
    /// Next byte of the sample's data.
    at: usize,
    /// Frames given since the start.
    given: usize,
    channels: usize,
}

impl SampleDecoder {
    fn new(bank: Arc<BankFile>, index: usize, setups: &SetupHeaders) -> Result<Self, Fault> {
        let fsb = bank.fsb.as_ref().ok_or(Fault::NoSample)?;
        let s = fsb.samples.get(index).ok_or(Fault::NoSample)?;
        let channels = s.channels.max(1) as usize;
        let coding = match fsb.codec {
            Codec::Vorbis => {
                let crc = setup_crc(bank.fsb_bytes(), s).ok_or_else(|| Fault::Coding("no Vorbis data chunk".into()))?;
                let packet = setups.get(crc).ok_or(Fault::MissingSetup(crc))?;
                let (ident, setup) = crate::vorbis::headers(packet, channels as u8, s.frequency)
                    .map_err(|e| Fault::Coding(e.to_string()))?;
                Coding::Vorbis { ident: Box::new(ident), setup: Box::new(setup), window: PreviousWindowRight::new() }
            }
            Codec::FAdpcm => Coding::FAdpcm,
            Codec::Pcm16 => Coding::Pcm { bytes: 2, float: false },
            Codec::Pcm24 => Coding::Pcm { bytes: 3, float: false },
            Codec::Pcm32 => Coding::Pcm { bytes: 4, float: false },
            Codec::PcmFloat => Coding::Pcm { bytes: 4, float: true },
            other => return Err(Fault::Coding(format!("{other:?} samples are not supported"))),
        };
        Ok(SampleDecoder { bank, index, coding, at: 0, given: 0, channels })
    }

    fn rewind(&mut self) {
        (self.at, self.given) = (0, 0);
        if let Coding::Vorbis { window, .. } = &mut self.coding {
            *window = PreviousWindowRight::new();
        }
    }

    /// The next frames, interleaved, into `out` (cleared first); false at the end.
    fn next(&mut self, out: &mut Vec<f32>) -> bool {
        out.clear();
        let bank = self.bank.clone();
        let s = &bank.fsb.as_ref().unwrap().samples[self.index];
        let data = &bank.fsb_bytes()[s.data.clone()];
        let total = s.frames as usize;
        let channels = self.channels;
        while out.is_empty() && self.given < total {
            match &mut self.coding {
                Coding::Vorbis { ident, setup, window } => {
                    let Some(len) = data.get(self.at..self.at + 2) else { return false };
                    let len = u16::from_le_bytes([len[0], len[1]]) as usize;
                    let Some(packet) = data.get(self.at + 2..self.at + 2 + len).filter(|p| !p.is_empty()) else { return false };
                    self.at += 2 + len;
                    // One that cannot be read is a gap, not the end.
                    let read: Result<InterleavedSamples<f32>, _> = read_audio_packet_generic(ident, setup, packet, window);
                    if let Ok(block) = read {
                        out.extend_from_slice(&block.samples);
                    }
                }
                Coding::FAdpcm => {
                    let size = FADPCM_BLOCK * channels;
                    let Some(block) = data.get(self.at..self.at + size) else { return false };
                    self.at += size;
                    out.resize(FADPCM_FRAMES * channels, 0.0);
                    for (c, b) in block.chunks_exact(FADPCM_BLOCK).enumerate() {
                        fadpcm_block(b, |i, v| out[i * channels + c] = f32::from(v) / 32768.0);
                    }
                }
                Coding::Pcm { bytes, float } => {
                    let end = (self.at + 1024 * *bytes * channels).min(data.len());
                    let whole = (end - self.at) / (*bytes * channels) * (*bytes * channels);
                    if whole == 0 {
                        return false;
                    }
                    let block = &data[self.at..self.at + whole];
                    self.at += whole;
                    let float = *float;
                    out.extend(block.chunks_exact(*bytes).map(|v| match v {
                        [a, b] => f32::from(i16::from_le_bytes([*a, *b])) / 32768.0,
                        [a, b, c] => i32::from_le_bytes([0, *a, *b, *c]) as f32 / 2_147_483_648.0,
                        [a, b, c, d] if float => f32::from_le_bytes([*a, *b, *c, *d]),
                        [a, b, c, d] => i32::from_le_bytes([*a, *b, *c, *d]) as f32 / 2_147_483_648.0,
                        _ => 0.0,
                    }));
                }
            }
        }
        let frames = (out.len() / channels).min(total - self.given);
        out.truncate(frames * channels);
        self.given += frames;
        frames > 0
    }
}

/// Brings a sample's frames to the mixer's rate.
struct Resampler {
    step: f64,
    /// Position of the next output frame, in input frames after `last`.
    pos: f64,
    last: Vec<f32>,
}

impl Resampler {
    fn new(rate: u32) -> Self {
        Resampler { step: f64::from(rate.max(1)) / f64::from(SAMPLE_RATE), pos: 1.0, last: Vec::new() }
    }

    fn push(&mut self, input: &[f32], channels: usize, out: &mut Vec<i16>) {
        let store = |v: f32| (v * 32768.0).clamp(-32768.0, 32767.0) as i16;
        if self.step == 1.0 {
            out.extend(input.iter().map(|v| store(*v)));
            return;
        }
        let frames = input.len() / channels;
        if frames == 0 {
            return;
        }
        if self.last.len() != channels {
            self.last = input[..channels].to_vec();
        }
        // Input frame 0 is `last`, frame k is `input[k - 1]`.
        while self.pos <= frames as f64 {
            let i = self.pos as usize;
            let t = (self.pos - i as f64) as f32;
            for c in 0..channels {
                let at = |k: usize| if k == 0 { self.last[c] } else { input[(k - 1) * channels + c] };
                let (a, b) = (at(i), if i < frames { at(i + 1) } else { at(i) });
                out.push(store(a + (b - a) * t));
            }
            self.pos += self.step;
        }
        self.pos -= frames as f64;
        self.last.copy_from_slice(&input[(frames - 1) * channels..frames * channels]);
    }
}

/// A sample's decoded audio, or the start of a long one's.
pub struct Clip {
    pub channels: usize,
    /// Length, in frames at the mixer's rate.
    pub frames: usize,
    /// Loop start and end (exclusive), likewise.
    pub loop_points: Option<(usize, usize)>,
    /// Only the start is kept: voices play the rest from a [`Stream`].
    pub long: bool,
    audio: OnceLock<Vec<i16>>,
}

impl Clip {
    /// The decoded frames, once they are.
    pub fn audio(&self) -> Option<&[i16]> {
        self.audio.get().map(Vec::as_slice)
    }

    fn bytes(&self) -> usize {
        2 * self.channels * if self.long { HEAD } else { self.frames }
    }
}

#[derive(Default)]
struct Ahead {
    blocks: VecDeque<Vec<i16>>,
    /// Samples of the first block already read.
    read: usize,
    frames: usize,
    ended: bool,
}

/// The rest of a long sample for one voice, its loops already unrolled.
pub struct Stream {
    channels: usize,
    ahead: Mutex<Ahead>,
}

impl Stream {
    /// Up to `out.len()` samples; returns how many and whether more will come.
    pub fn read(&self, out: &mut [i16]) -> (usize, bool) {
        let Ok(mut a) = self.ahead.lock() else { return (0, false) };
        let mut n = 0;
        while n < out.len() {
            let at = a.read;
            let Some(block) = a.blocks.front() else { break };
            let take = (block.len() - at).min(out.len() - n);
            out[n..n + take].copy_from_slice(&block[at..at + take]);
            let done = at + take == block.len();
            n += take;
            a.read = if done { 0 } else { at + take };
            if done {
                a.blocks.pop_front();
            }
        }
        a.frames -= n / self.channels;
        (n, !(a.ended && a.blocks.is_empty()))
    }
}

/// Decodes what one [`Stream`] will give.
struct Feeding {
    stream: Arc<Stream>,
    decoder: SampleDecoder,
    resampler: Resampler,
    loops_left: i32,
    /// In frames of the sample.
    loop_points: (usize, usize),
    /// Frames to drop before the next ones count: the clip's start, or up to the loop's.
    skip_out: usize,
    skip_in: usize,
    scratch: Vec<f32>,
}

impl Feeding {
    /// Decode a block; false when there is no more.
    fn feed(&mut self) -> bool {
        let channels = self.decoder.channels;
        let before = self.decoder.given;
        let mut block = std::mem::take(&mut self.scratch);
        let more = self.decoder.next(&mut block);
        let after = self.decoder.given;
        let looping = self.loops_left != 0;
        let end = if looping { after.min(self.loop_points.1) } else { after };
        let from = self.skip_in.max(before);
        if end > from {
            let mut out = Vec::new();
            self.resampler.push(&block[(from - before) * channels..(end - before) * channels], channels, &mut out);
            let drop = self.skip_out.min(out.len() / channels);
            self.skip_out -= drop;
            out.drain(..drop * channels);
            if !out.is_empty() {
                if let Ok(mut a) = self.stream.ahead.lock() {
                    a.frames += out.len() / channels;
                    a.blocks.push_back(out);
                }
            }
        }
        self.scratch = block;
        if looping && (after >= self.loop_points.1 || !more) {
            if self.loops_left > 0 {
                self.loops_left -= 1;
            }
            // A sample that gives nothing would loop for ever.
            if after == 0 {
                return false;
            }
            self.decoder.rewind();
            self.skip_in = self.loop_points.0;
            return true;
        }
        more
    }

    fn wanted(&self) -> bool {
        self.stream.ahead.lock().is_ok_and(|a| a.frames < AHEAD)
    }
}

enum Job {
    Clip { bank: Arc<BankFile>, index: usize, clip: Arc<Clip> },
    Stream { bank: Arc<BankFile>, index: usize, stream: Arc<Stream>, loops: i32, from: usize },
}

fn decode_clip(bank: Arc<BankFile>, index: usize, clip: &Clip, setups: &SetupHeaders) -> Result<(), Fault> {
    let rate = bank.fsb.as_ref().and_then(|f| f.samples.get(index)).map_or(SAMPLE_RATE, |s| s.frequency);
    let made = SampleDecoder::new(bank, index, setups);
    let want = if clip.long { HEAD } else { clip.frames };
    let mut audio = Vec::with_capacity(if made.is_ok() { want * clip.channels } else { 0 });
    let fault = match made {
        Err(e) => Some(e),
        Ok(mut decoder) => {
            let mut resampler = Resampler::new(rate);
            let mut block = Vec::new();
            while audio.len() < want * clip.channels && decoder.next(&mut block) {
                resampler.push(&block, clip.channels, &mut audio);
            }
            audio.truncate(want * clip.channels);
            None
        }
    };
    let _ = clip.audio.set(audio);
    fault.map_or(Ok(()), Err)
}

fn feeding(bank: Arc<BankFile>, index: usize, stream: Arc<Stream>, loops: i32, from: usize, setups: &SetupHeaders) -> Option<Feeding> {
    let (rate, points, frames) = {
        let s = bank.fsb.as_ref()?.samples.get(index)?;
        (s.frequency, s.loop_points, s.frames as usize)
    };
    let loop_points = points
        .map(|(a, b)| (a as usize, (b as usize).saturating_add(1)))
        .filter(|&(a, b)| a < b && b <= frames)
        .unwrap_or((0, frames));
    Some(Feeding {
        stream,
        decoder: SampleDecoder::new(bank, index, setups).ok()?,
        resampler: Resampler::new(rate),
        loops_left: loops,
        loop_points,
        skip_out: HEAD.max(from),
        skip_in: 0,
        scratch: Vec::new(),
    })
}

/// The decoding thread: whole clips first, then the streams that run low.
fn work(jobs: Receiver<Job>, setups: Arc<SetupHeaders>, faults: Arc<Faults>) {
    let mut streams: Vec<Feeding> = Vec::new();
    loop {
        let hungry = streams.iter().any(Feeding::wanted);
        let mut next = if hungry {
            jobs.try_recv().map_err(|e| e == std::sync::mpsc::TryRecvError::Disconnected)
        } else if streams.is_empty() {
            jobs.recv().map_err(|_| true)
        } else {
            jobs.recv_timeout(Duration::from_millis(20)).map_err(|e| e == RecvTimeoutError::Disconnected)
        };
        loop {
            match next {
                Ok(Job::Clip { bank, index, clip }) => {
                    if let Err(e) = decode_clip(bank, index, &clip, &setups) {
                        faults.tell(e);
                    }
                }
                Ok(Job::Stream { bank, index, stream, loops, from }) => match feeding(bank, index, stream.clone(), loops, from, &setups) {
                    Some(f) => streams.push(f),
                    None => {
                        if let Ok(mut a) = stream.ahead.lock() {
                            a.ended = true;
                        }
                    }
                },
                Err(true) => return,
                Err(false) => break,
            }
            next = jobs.try_recv().map_err(|e| e == std::sync::mpsc::TryRecvError::Disconnected);
        }
        streams.retain_mut(|f| {
            // Its voice is gone.
            if Arc::strong_count(&f.stream) == 1 {
                return false;
            }
            if f.wanted() && !f.feed() {
                if let Ok(mut a) = f.stream.ahead.lock() {
                    a.ended = true;
                }
                return false;
            }
            true
        });
    }
}

/// What went wrong, each thing said once.
#[derive(Default)]
struct Faults(Mutex<HashSet<String>>);

impl Faults {
    fn tell(&self, fault: Fault) {
        let text = fault.to_string();
        if let Ok(mut known) = self.0.lock() {
            if known.len() < 20 && known.insert(text.clone()) {
                eprintln!("audio: a sound cannot be decoded: {text}");
            }
        }
    }
}

/// The samples in use and who decodes them.
pub struct Decoding {
    setups: Arc<SetupHeaders>,
    clips: HashMap<(usize, u32), (Arc<Clip>, u64)>,
    bytes: usize,
    clock: u64,
    worker: Option<Sender<Job>>,
    faults: Arc<Faults>,
}

impl Decoding {
    pub fn new(setups: SetupHeaders) -> Self {
        Decoding { setups: Arc::new(setups), clips: HashMap::new(), bytes: 0, clock: 0, worker: None, faults: Default::default() }
    }

    /// Change the setup packets (before [`Decoding::start`]).
    pub fn set_setups(&mut self, setups: SetupHeaders) {
        self.setups = Arc::new(setups);
    }

    /// Decode on a thread of its own from now on.
    pub fn start(&mut self) -> std::io::Result<()> {
        let (sender, jobs) = std::sync::mpsc::channel();
        let (setups, faults) = (self.setups.clone(), self.faults.clone());
        std::thread::Builder::new().name("audio decode".into()).spawn(move || work(jobs, setups, faults))?;
        self.worker = Some(sender);
        Ok(())
    }

    pub fn in_background(&self) -> bool {
        self.worker.is_some()
    }

    /// Sample `index` of bank number `bank`, decoded or about to be.
    pub fn clip(&mut self, bank: usize, file: &Arc<BankFile>, index: u32) -> Option<Arc<Clip>> {
        self.clock += 1;
        if let Some((clip, used)) = self.clips.get_mut(&(bank, index)) {
            *used = self.clock;
            return Some(clip.clone());
        }
        let s = file.fsb.as_ref()?.samples.get(index as usize)?;
        let scaled = |f: usize| (f as u64 * u64::from(SAMPLE_RATE) / u64::from(s.frequency.max(1))) as usize;
        let frames = scaled(s.frames as usize);
        let loop_points = s
            .loop_points
            .map(|(a, b)| (scaled(a as usize), scaled((b as usize).saturating_add(1))))
            .filter(|&(a, b)| a < b && b <= frames);
        let clip = Arc::new(Clip {
            channels: s.channels.max(1) as usize,
            frames,
            loop_points,
            long: self.worker.is_some() && frames > (LONG_SECONDS * SAMPLE_RATE) as usize,
            audio: OnceLock::new(),
        });
        match &self.worker {
            Some(w) => {
                let _ = w.send(Job::Clip { bank: file.clone(), index: index as usize, clip: clip.clone() });
            }
            None => {
                if let Err(e) = decode_clip(file.clone(), index as usize, &clip, &self.setups) {
                    self.faults.tell(e);
                }
            }
        }
        self.bytes += clip.bytes();
        self.clips.insert((bank, index), (clip.clone(), self.clock));
        self.make_room();
        Some(clip)
    }

    /// Forget the samples nobody has played for longest.
    fn make_room(&mut self) {
        while self.bytes > KEPT_BYTES {
            let idle = self.clips.iter().filter(|(_, (c, _))| Arc::strong_count(c) == 1).min_by_key(|(_, (_, used))| *used);
            let Some(key) = idle.map(|(k, _)| *k) else { break };
            if let Some((clip, _)) = self.clips.remove(&key) {
                self.bytes -= clip.bytes();
            }
        }
    }

    /// What follows a long clip's start, for one voice that starts `from`
    /// frames into it.
    pub fn stream(&self, file: &Arc<BankFile>, index: u32, clip: &Clip, loops: i32, from: usize) -> Option<Arc<Stream>> {
        let stream = Arc::new(Stream { channels: clip.channels, ahead: Mutex::default() });
        let job = Job::Stream { bank: file.clone(), index: index as usize, stream: stream.clone(), loops, from };
        self.worker.as_ref()?.send(job).ok()?;
        Some(stream)
    }

    /// Which sample a clip is, for tests and tools.
    pub fn sample_of(&self, clip: &Arc<Clip>) -> Option<(usize, u32)> {
        self.clips.iter().find(|(_, (c, _))| Arc::ptr_eq(c, clip)).map(|(k, _)| *k)
    }
}

/// The setup packets the samples of `bank` ask for.
pub fn setups_wanted(bank: &BankFile, wanted: &mut HashSet<u32>) {
    let Some(fsb) = bank.fsb.as_ref().filter(|f| f.codec == Codec::Vorbis) else { return };
    let bytes = bank.fsb_bytes();
    wanted.extend(fsb.samples.iter().filter(|s| s.chunk(bytes, chunk::VORBIS_DATA).is_some()).filter_map(|s| setup_crc(bytes, s)));
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::fsb5::{Fsb5, Sample};

    /// A bank holding one sample of `data`.
    fn bank(codec: Codec, channels: u32, frequency: u32, frames: u32, loop_points: Option<(u32, u32)>, data: &[u8]) -> Arc<BankFile> {
        let dir = std::env::temp_dir().join(format!("pz-audio-samples-{}-{:p}", std::process::id(), data.as_ptr()));
        std::fs::write(&dir, data).unwrap();
        let file = std::fs::File::open(&dir).unwrap();
        let sample = Sample { name: None, frequency, channels, frames, data: 0..data.len(), loop_points, chunks: vec![] };
        let bank = BankFile::of_samples(&file, Fsb5 { version: 1, codec, samples: vec![sample] }).unwrap();
        let _ = std::fs::remove_file(&dir);
        Arc::new(bank)
    }

    /// A mono bank whose samples each hold one value for so many frames.
    pub(crate) fn steady_bank(name: &str, samples: &[(i16, usize)]) -> Arc<BankFile> {
        let path = std::env::temp_dir().join(format!("pz-audio-steady-{}-{name}", std::process::id()));
        let mut data = Vec::new();
        let samples = samples.iter().map(|&(value, frames)| {
            let start = data.len();
            data.extend(value.to_le_bytes().repeat(frames));
            Sample { name: None, frequency: 48000, channels: 1, frames: frames as u32, data: start..data.len(), loop_points: None, chunks: vec![] }
        }).collect();
        std::fs::write(&path, &data).unwrap();
        let file = std::fs::File::open(&path).unwrap();
        let bank = BankFile::of_samples(&file, Fsb5 { version: 1, codec: Codec::Pcm16, samples }).unwrap();
        let _ = std::fs::remove_file(&path);
        Arc::new(bank)
    }

    fn ramp(frames: usize) -> Vec<u8> {
        (0..frames).flat_map(|i| ((i % 30000) as i16).to_le_bytes()).collect()
    }

    #[test]
    fn pcm_plays_as_it_is_and_other_rates_are_brought_to_the_mixer_s() {
        let same = bank(Codec::Pcm16, 1, 48000, 5000, Some((100, 4999)), &ramp(5000));
        let mut d = Decoding::new(SetupHeaders::default());
        let clip = d.clip(0, &same, 0).unwrap();
        assert_eq!((clip.frames, clip.loop_points, clip.long), (5000, Some((100, 5000)), false));
        assert_eq!(clip.audio().unwrap()[1234], 1234);
        assert_eq!(d.sample_of(&clip), Some((0, 0)));

        let half = bank(Codec::Pcm16, 1, 24000, 5000, None, &ramp(5000));
        let clip = d.clip(1, &half, 0).unwrap();
        assert_eq!(clip.frames, 10000);
        let audio = clip.audio().unwrap();
        assert!(audio.len() >= 9998, "{}", audio.len());
        for i in (10..9900).step_by(97) {
            assert!((i32::from(audio[i]) - i as i32 / 2).abs() <= 1, "{i}: {}", audio[i]);
        }
    }

    #[test]
    fn fadpcm_blocks_follow_their_predictor() {
        // Predictor 0 with shift 0 in every group: each nibble times 64 >> 6... of 2^10.
        let mut block = vec![0u8; FADPCM_BLOCK];
        block[0x0c] = 0x21; // samples 0 and 1 are nibbles 1 and 2
        let b = bank(Codec::FAdpcm, 1, 48000, 256, None, &block);
        let mut d = Decoding::new(SetupHeaders::default());
        let clip = d.clip(0, &b, 0).unwrap();
        let one = (1i32 << 28 >> 22) >> 6;
        assert_eq!(&clip.audio().unwrap()[..3], [one as i16, 2 * one as i16, 0]);
        // Predictor 1 repeats 60/64 of the last sample.
        let mut block = vec![0u8; FADPCM_BLOCK];
        block[..4].copy_from_slice(&0x1111_1111u32.to_le_bytes());
        block[8..10].copy_from_slice(&6400i16.to_le_bytes());
        let b = bank(Codec::FAdpcm, 1, 48000, 256, None, &block);
        let clip = d.clip(1, &b, 0).unwrap();
        assert_eq!(&clip.audio().unwrap()[..2], [6000, 5625]);
    }

    #[test]
    fn a_long_sample_is_streamed_with_its_loops() {
        let frames = 48000 * 9;
        let b = bank(Codec::Pcm16, 1, 48000, frames, Some((1000, frames - 1)), &ramp(frames as usize));
        let mut d = Decoding::new(SetupHeaders::default());
        d.start().unwrap();
        let clip = d.clip(0, &b, 0).unwrap();
        assert!(clip.long);
        let stream = d.stream(&b, 0, &clip, 1, 0).unwrap();
        let start = std::time::Instant::now();
        while clip.audio().is_none() {
            assert!(start.elapsed().as_secs() < 20);
            std::thread::sleep(Duration::from_millis(1));
        }
        let mut heard: Vec<i16> = clip.audio().unwrap().to_vec();
        assert_eq!(heard.len(), HEAD);
        let mut block = vec![0; 4096];
        loop {
            let (n, more) = stream.read(&mut block);
            heard.extend_from_slice(&block[..n]);
            if !more {
                break;
            }
            assert!(start.elapsed().as_secs() < 20);
            if n == 0 {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        let expected: Vec<i16> = (0..frames).chain(1000..frames).map(|i| (i % 30000) as i16).collect();
        assert_eq!(heard.len(), expected.len());
        assert!(heard == expected);
    }

    #[test]
    fn old_samples_make_room_for_new_ones() {
        let data = ramp(48000 * 6);
        let b = bank(Codec::Pcm16, 1, 48000, 48000 * 6, None, &data);
        let mut d = Decoding::new(SetupHeaders::default());
        let held = d.clip(0, &b, 0).unwrap();
        for i in 1..200 {
            d.clip(i, &b, 0).unwrap();
        }
        assert!(d.bytes <= KEPT_BYTES);
        assert!(d.clips.len() < 100);
        assert_eq!(d.sample_of(&held), Some((0, 0)));
    }

    #[test]
    fn a_sample_without_its_setup_packet_is_silent_not_stuck() {
        let mut data = vec![0u8; 64];
        data[0] = 1;
        let dir = std::env::temp_dir().join(format!("pz-audio-setup-{}", std::process::id()));
        std::fs::write(&dir, &data).unwrap();
        let file = std::fs::File::open(&dir).unwrap();
        let sample = Sample { name: None, frequency: 48000, channels: 1, frames: 100, data: 32..64, loop_points: None, chunks: vec![(chunk::VORBIS_DATA, 0..8)] };
        let b = Arc::new(BankFile::of_samples(&file, Fsb5 { version: 1, codec: Codec::Vorbis, samples: vec![sample] }).unwrap());
        let mut wanted = HashSet::new();
        setups_wanted(&b, &mut wanted);
        assert_eq!(wanted.into_iter().collect::<Vec<_>>(), [1]);
        let clip = Decoding::new(SetupHeaders::default()).clip(0, &b, 0).unwrap();
        assert_eq!(clip.audio(), Some(&[][..]));
        let _ = std::fs::remove_file(&dir);
    }
}
