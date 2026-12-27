//! A Studio runtime in the shape of `FMOD::Studio::System`: load banks,
//! create event instances, and mix them to interleaved stereo at 48 kHz.
//!
//! This first version plays timelines, action sheets and nested multi
//! instruments with instrument and bus volumes. Effects, automation,
//! modulation, parameters sheets, 3D and snapshots come next.

use crate::bank::{BankModel, BusKind, Event, Instrument, InstrumentKind};
use crate::reader::Guid;
use crate::samples::{Clip, Decoding, Stream};
use crate::vorbis_setup::SetupHeaders;
use crate::BankFile;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

pub const SAMPLE_RATE: u32 = 48000;

/// How far ahead a timeline's samples are asked for, in frames.
const FORESEEN: u32 = SAMPLE_RATE;
/// Blocks a new event waits for its samples at most.
const LONGEST_WAIT: u32 = 24;

pub fn db_to_gain(db: f32) -> f32 {
    if db <= -80.0 {
        0.0
    } else {
        10f32.powf(db / 20.0)
    }
}

struct LoadedBank {
    file: Arc<BankFile>,
    model: BankModel,
}

/// Decoded waveform, interleaved.
pub struct Pcm {
    pub channels: u16,
    pub data: Vec<f32>,
}

impl Pcm {
    pub fn frames(&self) -> usize {
        self.data.len() / self.channels.max(1) as usize
    }
}

pub struct Studio {
    banks: Vec<LoadedBank>,
    samples: Decoding,
    /// Volumes the settings give each VCA.
    vca_volumes: HashMap<Guid, f32>,
    /// How many times each event started since last asked, and how loud the
    /// loudest was.
    heard: BTreeMap<Guid, (usize, f32)>,
    /// Works on what nobody hears too: for the tests.
    thorough: bool,
    muted_buses: HashSet<Guid>,
    /// Buses whose events stand still.
    paused_buses: HashSet<Guid>,
    instances: BTreeMap<InstanceId, EventInstance>,
    next_instance: InstanceId,
    timeline_markers: Vec<(InstanceId, String, i32)>,
    rng: u64,
    bus_buffers: HashMap<Guid, Vec<f32>>,
    /// Paths of the loaded strings banks.
    strings: crate::strings::StringTable,
    /// Listener position, forward and up vectors.
    listener: [[f32; 3]; 3],
    /// Global parameter values by parameter GUID.
    /// `commands_of_parameters`, once asked for.
    parameter_commands: Option<Option<u32>>,
    /// Whether silences are in seconds and not in milliseconds.
    silence_seconds: Option<bool>,
    /// Where each playlist that all instances share is, and what of the
    /// shuffled ones was played.
    sequence: HashMap<Guid, usize>,
    played: HashMap<Guid, Vec<usize>>,
    global_params: HashMap<Guid, f32>,
    /// Level of each bus in the last block.
    levels: HashMap<Guid, f32>,
    /// Runtime state of each bus effect (`None`: passes the signal through).
    dsps: HashMap<Guid, Option<Box<dyn crate::dsp::Dsp>>>,
    /// Loose sound files on FMOD core channels.
    pub channels: crate::channels::Channels,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaybackState {
    Playing,
    Sustaining,
    Stopped,
    Starting,
    Stopping,
}

enum Start {
    Command(crate::bank::Command),
    /// Nothing, for so many frames.
    Silence(usize),
    Wave {
        loop_count: i32,
        /// Frames of the sound left out at the start.
        trim: usize,
        bank: usize,
        subsound: u32,
        gain: f32,
        delay_ms: f32,
        track: Guid,
    },
    Event {
        event: Guid,
        parameters: Vec<Guid>,
        track: Guid,
        gain: f32,
        delay_ms: f32,
    },
}

/// How long a silence (`SLNB`: GUID, f32) lasts, in the banks' unit.
fn silence_length(raw: &[u8]) -> Option<f32> {
    let v = f32::from_le_bytes(raw.get(16..20)?.try_into().ok()?);
    (v.is_finite() && v > 0.0).then_some(v)
}

/// An instrument that plays while its conditions hold: on a parameter sheet,
/// or on the timeline with conditions of its own.
struct Trigger {
    instrument: Guid,
    conditions: Vec<crate::bank::ParameterRange>,
    /// Who plays now, by the number of its start.
    playing: Option<u32>,
    /// It plays to its end once started, and again when its conditions hold
    /// anew, instead of for as long as they do.
    once: bool,
}

/// A playlist that goes on with another entry when one ends.
struct Repeat {
    serial: u32,
    instrument: Guid,
    left: i32,
    /// Where its place on the timeline ends.
    until: Option<u64>,
}

/// Frames a sound takes to leave when it is stopped: cut at once, it clicks.
const CUT: usize = SAMPLE_RATE as usize / 200;
const FADE: usize = SAMPLE_RATE as usize / 25;
/// The same for music and other long sounds.
const LONG_FADE: usize = SAMPLE_RATE as usize * 3 / 4;

struct Voice {
    clip: Arc<Clip>,
    /// What follows a long clip's start.
    stream: Option<Arc<Stream>>,
    /// Event bus the voice plays into (an audio track).
    track: Guid,
    pos: usize,
    loops_left: i32,
    loop_start: usize,
    loop_end: usize,
    /// The start it belongs to.
    serial: u32,
    gain: f32,
    /// Frames left of its way out, of how many.
    leaving: Option<(usize, usize)>,
    /// Frames until the voice starts.
    delay: usize,
    /// Timeline frames left before the placement ends, for those locked to it.
    remaining: Option<usize>,
}

impl Voice {
    /// Add the voice's next frames to `buf` (stereo).
    fn play(&mut self, buf: &mut [f32], streamed: &mut Vec<i16>) {
        let mut buf = buf;
        let late = self.delay.min(buf.len() / 2);
        self.delay -= late;
        buf = &mut buf[late * 2..];
        if buf.is_empty() { return; }
        let ch = self.clip.channels;
        let gain = self.gain / 32768.0;
        let add = |at: &mut [f32], v: &[i16]| {
            // Studio tracks place mono at full level on both sides.
            let (l, r) = if ch == 1 { (v[0], v[0]) } else { (v[0], v[1]) };
            at[0] += f32::from(l) * gain;
            at[1] += f32::from(r) * gain;
        };
        let clip = self.clip.clone();
        let Some(audio) = clip.audio() else {
            // Still being decoded. A layer placed on the timeline keeps its
            // place in it; the others start whole a moment later.
            if let Some(r) = &mut self.remaining {
                let n = (buf.len() / 2).min(*r);
                *r -= n;
                self.pos += n;
                self.follow_loops();
            }
            return;
        };
        let held = audio.len() / ch;
        let mut frames = buf.chunks_exact_mut(2);
        if clip.long && self.stream.is_some() {
            let want = (frames.len()).min(self.remaining.unwrap_or(usize::MAX));
            let from_start = want.min(held.saturating_sub(self.pos));
            for (at, v) in frames.by_ref().take(from_start).zip(audio[self.pos.min(held) * ch..].chunks_exact(ch)) {
                add(at, v);
            }
            self.pos += from_start;
            let rest = want - from_start;
            let mut played = from_start;
            if rest > 0 {
                let stream = self.stream.as_ref().unwrap();
                streamed.resize(rest * ch, 0);
                let (n, more) = stream.read(&mut streamed[..rest * ch]);
                for (at, v) in frames.zip(streamed[..n].chunks_exact(ch)) {
                    add(at, v);
                }
                // Short of data, the rest of the block is silent and its place kept for the layer's length.
                played += if more { rest } else { n / ch };
                if !more { self.stream = None; self.pos = clip.frames; }
            }
            if let Some(r) = &mut self.remaining { *r -= played.min(*r); }
            return;
        }
        let end = held.min(clip.frames);
        for at in frames {
            if self.pos >= end || self.remaining == Some(0) {
                self.pos = if self.pos >= end { clip.frames } else { self.pos };
                break;
            }
            if let Some(r) = &mut self.remaining { *r -= 1; }
            add(at, &audio[self.pos * ch..]);
            self.pos += 1;
            // The resampled audio may end a frame before its loop.
            if self.pos >= self.loop_end.min(end) && self.loops_left != 0 {
                self.pos = self.loop_start;
                if self.loops_left > 0 { self.loops_left -= 1; }
            }
        }
    }

    /// Bring `pos` back into the loop after skipping frames.
    fn follow_loops(&mut self) {
        while self.loops_left != 0 && self.pos >= self.loop_end {
            self.pos -= self.loop_end - self.loop_start;
            if self.loops_left > 0 { self.loops_left -= 1; }
        }
    }

    /// Goes silent within `frames`.
    fn leave(&mut self, frames: usize) {
        let audible = self.delay == 0 && self.clip.audio().is_some();
        let left = self.leaving.map_or(frames, |(left, _)| left.min(frames));
        self.leaving = Some(if audible { (left, self.leaving.map_or(frames, |l| l.1)) } else { (0, 1) });
    }

    /// [`Voice::play`], with its way out if it is leaving. `spare` is a
    /// buffer of the block's size.
    fn play_out(&mut self, buf: &mut [f32], spare: &mut Vec<f32>, streamed: &mut Vec<i16>) {
        let Some((left, total)) = self.leaving else { return self.play(buf, streamed) };
        if left == 0 { return; }
        spare.clear();
        spare.resize(buf.len(), 0.0);
        self.play(spare, streamed);
        for (i, (out, v)) in buf.chunks_exact_mut(2).zip(spare.chunks_exact(2)).enumerate().take(left) {
            let gain = (left - i) as f32 / total as f32;
            out[0] += v[0] * gain;
            out[1] += v[1] * gain;
        }
        self.leaving = Some((left.saturating_sub(buf.len() / 2), total));
    }

    fn finished(&self) -> bool {
        self.leaving.is_some_and(|l| l.0 == 0) || self.pos >= self.clip.frames || self.remaining == Some(0)
            || self.clip.audio().is_some_and(<[i16]>::is_empty)
    }
}

pub struct EventInstance {
    pub event: Guid,
    bank: usize,
    position: u64,
    started: bool,
    /// Samples it starts with that were still to decode, and the blocks waited for them.
    waiting: Vec<Arc<Clip>>,
    waited: u32,
    pub state: PlaybackState,
    voices: Vec<Voice>,
    triggers: Vec<Trigger>,
    repeats: Vec<Repeat>,
    /// Silences of its playlists: the start they belong to, and frames left.
    rests: Vec<(u32, usize)>,
    /// Number of the next start.
    next_serial: u32,
    /// The start in the parent this nested event belongs to.
    parent_serial: u32,
    /// Level of the last block, and of each of its buses.
    last_gain: Option<f32>,
    levels: HashMap<Guid, f32>,
    /// The loudest sample it gave its bus or its owner since last asked.
    peak: f32,
    gain: f32,
    /// Timeline placements already triggered.
    triggered: Vec<bool>,
    /// The start of each of them that is still playing.
    placed: Vec<Option<u32>>,
    /// Those whose samples were asked for ahead of time.
    foreseen: Vec<bool>,
    /// `EventInstance::keyOff` calls not used yet, the sustain point it was
    /// let past, and whether one holds it.
    keys: u32,
    passed: Option<u64>,
    sustaining: bool,
    /// Where its playlists that go in order are.
    sequence: HashMap<Guid, usize>,
    /// Set for nested events: their output joins the parent's track.
    parent: Option<InstanceId>,
    /// World position of the event (FMOD's left-handed axes).
    pub world_position: [f32; 3],
    /// Runtime state of the event's own bus effects.
    dsps: HashMap<Guid, Option<Box<dyn crate::dsp::Dsp>>>,
    /// Its buses that were told what this block wants of them: the level, and
    /// whether nothing comes out.
    tuned: Vec<(Guid, f32, bool)>,
    /// Local parameter values by parameter GUID.
    params: HashMap<Guid, f32>,
    /// Track in the owning event that receives this nested event.
    parent_track: Guid,
    start_delay: usize,
    /// `EventInstance::setProperty` min/max distance overrides.
    distance_override: (Option<f32>, Option<f32>),
    /// `EventInstance::release`: free once stopped.
    released: bool,
    timeline_finished: bool,
    watch_markers: bool,
}

/// What `EventDescription` queries report.
#[derive(Debug, Clone)]
pub struct EventInfo {
    pub path: String,
    pub length_ms: u32,
    pub is_3d: bool,
    pub is_oneshot: bool,
    pub has_sustain_points: bool,
    pub min_distance: f32,
    pub max_distance: f32,
    pub parameters: Vec<crate::bank::ParameterDescription>,
}

pub type InstanceId = usize;

/// The studio, also after a fault of someone who held it: a sound that breaks
/// must not take the game with it.
pub fn hold(studio: &std::sync::Mutex<Studio>) -> std::sync::MutexGuard<'_, Studio> {
    studio.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl EventInstance {
    /// A block in which nothing came out of `bus`, whose level is `level`.
    fn rest(&mut self, bus: &crate::bank::Bus, level: f32) {
        for fx in bus.body.effects.iter().chain(&bus.body.effects_2) {
            if let Some(Some(d)) = self.dsps.get_mut(fx) { d.rest(); }
        }
        self.levels.insert(bus.id, level);
    }

    /// Stops it, what it plays on its way out.
    fn end(&mut self, immediate: bool) {
        self.state = PlaybackState::Stopped;
        self.triggers.clear();
        self.repeats.clear();
        for v in &mut self.voices {
            v.leave(if immediate { CUT } else if v.clip.long { LONG_FADE } else { FADE });
        }
        self.voices.retain(|v| !v.finished());
    }
}

/// The first point from `from` on where a jump that waits for a bar (1) or an
/// eighth note (2), or for some of them, may happen.
fn on_the_beat(t: &crate::bank::Timeline, from: u64, (unit, many): (u32, u32)) -> u64 {
    let Some(tempo) = t.tempos.iter().filter(|m| u64::from(m.position) <= from).max_by_key(|m| m.position) else { return from };
    let beat = f64::from(SAMPLE_RATE) * 60.0 / f64::from(tempo.beats_per_minute);
    let step = f64::from(many.max(1)) * match unit {
        1 => beat * f64::from(tempo.signature.0.max(1)),
        2 => beat / 2.0,
        _ => return from,
    };
    if !step.is_finite() || step < 1.0 { return from; }
    let since = (from - u64::from(tempo.position)) as f64;
    u64::from(tempo.position) + ((since / step - 1e-6).ceil().max(0.0) * step).round() as u64
}

/// A point as the listener (where, forward and up) has it.
fn relative_to(listener: [[f32; 3]; 3], p: [f32; 3]) -> [f32; 3] {
    let [lp, f, u] = listener;
    let d = [p[0] - lp[0], p[1] - lp[1], p[2] - lp[2]];
    // Left-handed: right = up x forward.
    let r = [
        u[1] * f[2] - u[2] * f[1],
        u[2] * f[0] - u[0] * f[2],
        u[0] * f[1] - u[1] * f[0],
    ];
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    [dot(d, r), dot(d, u), dot(d, f)]
}

impl Studio {
    pub fn new(setups: SetupHeaders) -> Studio {
        Studio {
            banks: Vec::new(),
            samples: Decoding::new(setups),
            vca_volumes: HashMap::new(),
            heard: BTreeMap::new(),
            thorough: false,
            muted_buses: HashSet::new(),
            paused_buses: HashSet::new(),
            instances: BTreeMap::new(),
            next_instance: 0,
            timeline_markers: Vec::new(),
            rng: 0x9e37_79b9_7f4a_7c15,
            bus_buffers: HashMap::new(),
            listener: [[0.0; 3], [0.0, 0.0, 1.0], [0.0, 1.0, 0.0]],
            parameter_commands: None,
            silence_seconds: None,
            sequence: HashMap::new(),
            played: HashMap::new(),
            global_params: HashMap::new(),
            levels: HashMap::new(),
            dsps: HashMap::new(),
            channels: Default::default(),
            strings: crate::strings::StringTable::default(),
        }
    }

    /// `Studio::System::getEvent(path)` (case-insensitive).
    pub fn event_by_path(&self, path: &str) -> Option<Guid> {
        let g = self.strings.lookup(path)?;
        self.find_event(&g).map(|_| g)
    }

    /// Every loaded event's path.
    pub fn event_paths(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .banks
            .iter()
            .flat_map(|b| b.model.events.keys())
            .filter_map(|g| self.strings.path(g).map(str::to_string))
            .filter(|p| p.starts_with("event:/"))
            .collect();
        v.sort();
        v
    }

    /// `EventDescription` queries. 3D means the event's own buses run a
    /// spatializer; one-shot means no looping instrument or loop region.
    pub fn event_info(&self, event: &Guid) -> Option<EventInfo> {
        let (bank, e) = self.find_event(event)?;
        let m = &self.banks[bank].model;
        let others: Vec<&BankModel> = self.banks.iter().map(|b| &b.model).collect();
        let parameters = m.event_parameters(e, &others);
        let buses = std::iter::once(e.master_bus).chain(e.tracks.iter().copied());
        let is_3d = buses.filter_map(|b| self.find_bus(&b)).any(|(_, bus)| {
            bus.body.effects.iter().chain(&bus.body.effects_2).any(|fx| {
                self.banks.iter().find_map(|b| b.model.effects.get(fx)).is_some_and(|x| x.kind == crate::bank::effect_type::PAN)
            })
        });
        let timeline = m.timelines.get(&e.timeline);
        let loop_region = timeline.is_some_and(|t| t.markers.iter().any(|mk| mk.length > 0));
        let looping = timeline
            .map(|t| t.instruments.iter().chain(&t.instruments_2).map(|p| p.instrument).collect::<Vec<_>>())
            .unwrap_or_default()
            .iter()
            .chain(&e.instruments)
            .chain(e.parameter_sheets.iter().filter_map(|s| m.parameter_sheets.get(s)).flat_map(|s| &s.instruments))
            .filter_map(|g| self.find_instrument(g))
            .any(|(_, i)| i.base.loop_count < 0);
        Some(EventInfo {
            path: self.strings.path(event).unwrap_or_default().to_string(),
            length_ms: m.event_length_ms(e),
            is_3d,
            is_oneshot: !loop_region && !looping,
            has_sustain_points: timeline.is_some_and(|t| t.sustain.iter().any(|p| p.conditions.is_empty())),
            min_distance: e.min_distance,
            max_distance: e.max_distance,
            parameters,
        })
    }

    /// `EventInstance::stop`. It counts as stopped at once; what it was
    /// playing takes a moment to fade, longer when it may.
    pub fn stop(&mut self, id: InstanceId, immediate: bool) {
        let mut stopped = HashSet::new();
        // Children are allocated after their parents.
        for (&key, instance) in self.instances.range_mut(id..) {
            if key == id || instance.parent.is_some_and(|p| stopped.contains(&p)) {
                instance.end(immediate);
                stopped.insert(key);
            }
        }
    }

    /// The core master channel group owns Studio events and loose channels.
    pub fn stop_all(&mut self) {
        for i in self.instances.values_mut() {
            i.end(true);
        }
        self.channels.stop_all();
    }

    /// `EventInstance::keyOff`: lets the timeline past the sustain point that
    /// holds it, or the next one.
    pub fn key_off(&mut self, id: InstanceId) {
        if let Some(i) = self.instances.get_mut(&id) { i.keys = i.keys.saturating_add(1); }
    }

    /// `EventInstance::release`.
    pub fn release(&mut self, id: InstanceId) {
        if let Some(i) = self.instances.get_mut(&id) {
            i.released = true;
        }
    }

    /// `EventInstance::setProperty(MIN/MAX_DISTANCE)`.
    pub fn set_distance_override(&mut self, id: InstanceId, min: Option<f32>, max: Option<f32>) {
        if let Some(i) = self.instances.get_mut(&id) {
            if min.is_some() {
                i.distance_override.0 = min;
            }
            if max.is_some() {
                i.distance_override.1 = max;
            }
        }
    }

    /// Find the parameter with this ID among the events' parameter lists.
    fn parameter_by_id(&self, id: (u32, u32)) -> Option<Guid> {
        for b in &self.banks {
            for e in b.model.events.values() {
                if let Some(k) = e.parameter_ids.iter().position(|x| *x == id) {
                    let sheet = e.parameter_sheets.get(k)?;
                    return self.banks.iter().find_map(|b| b.model.parameter_sheets.get(sheet)).map(|s| s.parameter);
                }
            }
        }
        None
    }

    /// `EventInstance::setParameterByID`.
    pub fn set_parameter_by_id(&mut self, id: InstanceId, pid: (u32, u32), value: f32) {
        if !value.is_finite() || !self.instances.contains_key(&id) { return; }
        let Some(g) = self.parameter_by_id(pid) else { return };
        let Some(p) = self.find_parameter(&g).cloned() else { return };
        let v = value.clamp(p.minimum, p.maximum);
        if p.flags & crate::bank::Parameter::GLOBAL != 0 {
            self.global_params.insert(g, v);
        } else if let Some(i) = self.instances.get_mut(&id) {
            i.params.insert(g, v);
        }
    }

    /// `Studio::System::setParameterByID`.
    pub fn set_global_parameter_by_id(&mut self, pid: (u32, u32), value: f32) {
        if !value.is_finite() { return; }
        let Some(g) = self.parameter_by_id(pid) else { return };
        let Some(p) = self.find_parameter(&g).cloned() else { return };
        self.global_params.insert(g, value.clamp(p.minimum, p.maximum));
    }

    /// Subscribe the instance to FMOD timeline marker callbacks.
    pub fn watch_timeline_markers(&mut self, id: InstanceId) {
        if let Some(instance) = self.instances.get_mut(&id) {
            instance.watch_markers = true;
        }
    }

    pub fn take_timeline_markers(&mut self) -> Vec<(InstanceId, String, i32)> {
        std::mem::take(&mut self.timeline_markers)
    }

    /// `EventInstance::getTimelinePosition` (ms).
    pub fn timeline_position_ms(&self, id: InstanceId) -> i64 {
        self.instances.get(&id).map_or(0, |i| (i.position * 1000 / SAMPLE_RATE as u64) as i64)
    }

    /// `EventInstance::setTimelinePosition` (ms).
    pub fn set_timeline_position_ms(&mut self, id: InstanceId, ms: i32) {
        if let Some(i) = self.instances.get_mut(&id) {
            i.position = (ms.max(0) as u64) * SAMPLE_RATE as u64 / 1000;
        }
    }

    /// `Studio::System::setListenerAttributes` (position, forward, up).
    pub fn set_listener(&mut self, position: [f32; 3], forward: [f32; 3], up: [f32; 3]) {
        self.listener = [position, forward, up];
    }

    /// `EventInstance::set3DAttributes` (position only for now).
    pub fn set_position(&mut self, id: InstanceId, position: [f32; 3]) {
        if let Some(i) = self.instances.get_mut(&id) { i.world_position = position; }
    }

    fn find_parameter(&self, id: &Guid) -> Option<&crate::bank::Parameter> {
        self.banks.iter().find_map(|b| b.model.parameters.get(id))
    }

    /// `EventInstance::setParameterByName` (case-insensitive).
    pub fn set_parameter_by_name(&mut self, id: InstanceId, name: &str, value: f32) -> bool {
        if !value.is_finite() { return false; }
        let Some(i) = self.instances.get(&id) else { return false };
        let e = self.banks[i.bank].model.events[&i.event].clone();
        for sheet in &e.parameter_sheets {
            let Some(s) = self
                .banks
                .iter()
                .find_map(|b| b.model.parameter_sheets.get(sheet))
            else {
                continue;
            };
            let Some(p) = self.find_parameter(&s.parameter) else {
                continue;
            };
            if p.name.eq_ignore_ascii_case(name) {
                let v = value.clamp(p.minimum, p.maximum);
                let pid = p.id;
                if p.flags & crate::bank::Parameter::GLOBAL != 0 {
                    self.global_params.insert(pid, v);
                } else {
                    self.instances.get_mut(&id).unwrap().params.insert(pid, v);
                }
                return true;
            }
        }
        false
    }

    /// `Studio::System::setParameterByName` for global parameters.
    pub fn set_global_parameter(&mut self, name: &str, value: f32) -> bool {
        if !value.is_finite() { return false; }
        let found = self
            .banks
            .iter()
            .flat_map(|b| b.model.parameters.values())
            .find(|p| {
                p.flags & crate::bank::Parameter::GLOBAL != 0 && p.name.eq_ignore_ascii_case(name)
            })
            .map(|p| (p.id, value.clamp(p.minimum, p.maximum)));
        if let Some((id, v)) = found {
            self.global_params.insert(id, v);
        }
        found.is_some()
    }

    /// Where an instance starts to fade with the distance and where it is not
    /// heard any more: what the game asked for, or what its event says.
    fn distances(&self, id: InstanceId, e: &Event) -> (f32, f32) {
        let (min, max) = self.instances[&id].distance_override;
        let ok = |v: &f32| v.is_finite() && *v >= 0.0;
        (min.filter(ok).unwrap_or(e.min_distance), max.filter(ok).unwrap_or(e.max_distance))
    }

    /// Current value of a parameter for an instance, computing the built-in
    /// automatic parameters from the 3D position.
    fn parameter_value(
        &self,
        id: InstanceId,
        p: &crate::bank::Parameter,
        e: &Event,
        rel: [f32; 3],
    ) -> f32 {
        let [x, y, z] = rel;
        let horiz = (x * x + z * z).sqrt();
        let dist = (horiz * horiz + y * y).sqrt();
        let v = match p.kind {
            1 => dist,
            4 => x.atan2(z).to_degrees(),
            5 => y.atan2(horiz).to_degrees(),
            9 => {
                let (min, max) = self.distances(id, e);
                if max > min {
                    ((dist - min) / (max - min)).clamp(0.0, 1.0)
                } else {
                    0.0
                }
            }
            _ if p.flags & crate::bank::Parameter::GLOBAL != 0 => {
                *self.global_params.get(&p.id).unwrap_or(&p.default)
            }
            _ => *self.instances[&id].params.get(&p.id).unwrap_or(&p.default),
        };
        v.clamp(p.minimum, p.maximum)
    }

    /// Values of every controller active for an instance: controller GUID →
    /// value of the parameter driving it.
    fn controller_inputs(&self, id: InstanceId, e: &Event, rel: [f32; 3]) -> HashMap<Guid, f32> {
        let mut out = HashMap::new();
        let i = &self.instances[&id];
        let model = &self.banks[i.bank].model;
        if let Some(ctrls) = model.timeline_controllers.get(&e.timeline).filter(|c| !c.is_empty()) {
            let at = i.position as f32 / if model.timed_in_seconds.contains(&e.timeline) { SAMPLE_RATE as f32 } else { 1.0 };
            out.extend(ctrls.iter().map(|c| (*c, at)));
        }
        for sheet in &e.parameter_sheets {
            let Some((s, ctrls)) = self.banks.iter().find_map(|b| {
                Some((
                    b.model.parameter_sheets.get(sheet)?,
                    b.model.sheet_controllers.get(sheet)?,
                ))
            }) else {
                continue;
            };
            let Some(p) = self.find_parameter(&s.parameter) else {
                continue;
            };
            let v = self.parameter_value(id, p, e, rel);
            for c in ctrls {
                out.insert(*c, v);
            }
        }
        out
    }

    /// Automated value of `property` on `target`, if any controller drives it.
    fn automated(&self, target: &Guid, property: u32, inputs: &HashMap<Guid, f32>) -> Option<f32> {
        let props = self
            .banks
            .iter()
            .find_map(|b| b.model.properties.get(target))?;
        let prop = props.iter().find(|p| p.property == property)?;
        let mut total = None;
        for cg in &prop.curves {
            let Some(curve) = self.banks.iter().find_map(|b| b.model.curves.get(cg)) else {
                continue;
            };
            let Some(v) = inputs.get(&curve.controller) else {
                continue;
            };
            *total.get_or_insert(0.0) += curve.eval(*v);
        }
        let ui = total?;
        Some(
            match self
                .banks
                .iter()
                .find_map(|b| b.model.mappings.get(&prop.mapping))
            {
                Some(m) => m.apply(ui),
                None => ui,
            },
        )
    }

    fn relative(&self, p: [f32; 3]) -> [f32; 3] {
        relative_to(self.listener, p)
    }

    pub fn load_bank(&mut self, path: &Path) -> std::io::Result<()> {
        let file = BankFile::open(path)?;
        if let Some(strings) = file.strings() {
            self.strings.merge(strings);
            return Ok(());
        }
        let model = file
            .model()
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        self.banks.push(LoadedBank { file: Arc::new(file), model });
        self.parameter_commands = None;
        self.silence_seconds = None;
        Ok(())
    }

    /// The Vorbis setup packets the loaded banks' samples need.
    pub fn setups_wanted(&self) -> HashSet<u32> {
        let mut wanted = HashSet::new();
        for b in &self.banks {
            crate::samples::setups_wanted(&b.file, &mut wanted);
        }
        wanted
    }

    pub fn set_setups(&mut self, setups: SetupHeaders) {
        self.samples.set_setups(setups);
    }

    /// Decode samples on their own thread instead of in [`Studio::mix`].
    pub fn decode_in_background(&mut self) -> std::io::Result<()> {
        self.samples.start()
    }

    /// Events, samples and how they are coded, for the log.
    pub fn contents(&self) -> String {
        let events: usize = self.banks.iter().map(|b| b.model.events.len()).sum();
        let named = self.event_paths().len();
        let samples: Vec<String> = self.banks.iter().filter_map(|b| b.file.fsb.as_ref())
            .map(|f| format!("{} {:?}", f.samples.len(), f.codec)).collect();
        format!("{events} events, {named} with their name, samples: {}", if samples.is_empty() { "none".into() } else { samples.join(" + ") })
    }

    /// `Studio::System::getVCA(path)` / `getBus(path)`.
    pub fn mixer_object(&self, path: &str) -> Option<Guid> {
        self.strings.lookup(path)
    }

    /// `VCA::setVolume`.
    pub fn set_vca_volume(&mut self, vca: Guid, volume: f32) {
        self.vca_volumes.insert(vca, volume);
    }

    /// `Bus::setMute`.
    pub fn set_bus_mute(&mut self, bus: Guid, mute: bool) {
        if mute { self.muted_buses.insert(bus); } else { self.muted_buses.remove(&bus); }
    }

    /// `Bus::setPaused`: the events that go through it stand still.
    pub fn set_bus_paused(&mut self, bus: Guid, paused: bool) {
        if paused { self.paused_buses.insert(bus); } else { self.paused_buses.remove(&bus); }
    }

    fn is_paused(&self, bus: Guid) -> bool {
        let mut cur = bus;
        for _ in 0..64 {
            if self.paused_buses.contains(&cur) { return true; }
            match self.find_bus(&cur) {
                Some((_, b)) if b.output.target != Guid::NULL => cur = b.output.target,
                _ => return false,
            }
        }
        false
    }

    /// What the VCAs on a bus and its mute leave of its volume.
    fn controlled_gain(&self, bus: &crate::bank::Bus) -> f32 {
        if self.muted_buses.contains(&bus.id) { return 0.0; }
        bus.body.vcas.iter().filter_map(|v| self.vca_volumes.get(v)).product()
    }

    /// Ask for the samples an instrument can start, before it does.
    fn foresee_instrument(&mut self, id: &Guid, depth: u32, out: &mut Vec<Arc<Clip>>) {
        if depth > 6 || out.len() >= 64 { return; }
        let Some((bank, inst)) = self.find_instrument(id) else { return };
        match &inst.kind {
            InstrumentKind::Single { waveform } => {
                let Some(w) = self.banks[bank].model.waveforms.get(waveform) else { return };
                let (file, subsound) = (self.banks[bank].file.clone(), w.subsound);
                out.extend(self.samples.clip(bank, &file, subsound));
            }
            InstrumentKind::Multi { playlist } | InstrumentKind::Scatterer { playlist, .. } => {
                let entries: Vec<Guid> = playlist.entries.iter().take(24).map(|e| e.0).collect();
                for g in entries { self.foresee_instrument(&g, depth + 1, out); }
            }
            InstrumentKind::Event { event, .. } => {
                let event = *event;
                self.foresee_event(&event, depth + 1, out);
            }
            _ => {}
        }
    }

    /// Ask for the samples an event starts with. Those a parameter chooses
    /// among are left for when it does.
    fn foresee_event(&mut self, event: &Guid, depth: u32, out: &mut Vec<Arc<Clip>>) {
        let Some((bank, e)) = self.find_event(event) else { return };
        let mut starts = e.instruments.clone();
        if let Some(t) = self.banks[bank].model.timelines.get(&e.timeline) {
            starts.extend(t.instruments.iter().chain(&t.instruments_2).filter(|p| p.start < FORESEEN).map(|p| p.instrument));
        }
        for g in starts { self.foresee_instrument(&g, depth, out); }
    }

    /// `EventDescription::loadSampleData`.
    pub fn load_sample_data(&mut self, event: &Guid) {
        if self.samples.in_background() {
            self.foresee_event(event, 0, &mut Vec::new());
        }
    }

    fn find_event(&self, id: &Guid) -> Option<(usize, &Event)> {
        self.banks
            .iter()
            .enumerate()
            .find_map(|(i, b)| b.model.events.get(id).map(|e| (i, e)))
    }

    fn find_instrument(&self, id: &Guid) -> Option<(usize, &Instrument)> {
        self.banks
            .iter()
            .enumerate()
            .find_map(|(i, b)| b.model.instruments.get(id).map(|x| (i, x)))
    }

    pub fn create_instance(&mut self, event: Guid) -> Option<InstanceId> {
        let (bank, e) = self.find_event(&event)?;
        let n = self.banks[bank]
            .model
            .timelines
            .get(&e.timeline)
            .map_or(0, |t| t.instruments.len() + t.instruments_2.len());
        let id = self.next_instance;
        self.next_instance = id.checked_add(1)?;
        self.instances.insert(id, EventInstance {
            event,
            bank,
            position: 0,
            started: false,
            waiting: Vec::new(),
            waited: 0,
            state: PlaybackState::Stopped,
            voices: Vec::new(),
            triggers: Vec::new(),
            repeats: Vec::new(),
            rests: Vec::new(),
            next_serial: 0,
            parent_serial: 0,
            last_gain: None,
            levels: HashMap::new(),
            peak: 0.0,
            gain: 1.0,
            triggered: vec![false; n],
            placed: vec![None; n],
            foreseen: vec![false; n],
            keys: 0,
            passed: None,
            sustaining: false,
            sequence: HashMap::new(),
            parent: None,
            world_position: [0.0; 3],
            dsps: HashMap::new(),
            tuned: Vec::new(),
            params: HashMap::new(),
            parent_track: Guid::NULL,
            start_delay: 0,
            distance_override: (None, None),
            released: false,
            timeline_finished: false,
            watch_markers: false,
        });
        Some(id)
    }

    pub fn start(&mut self, id: InstanceId) {
        let Some(event) = self.instances.get(&id).map(|i| i.event) else { return };
        self.stop(id, true);
        let mut waiting = Vec::new();
        if self.samples.in_background() {
            self.foresee_event(&event, 0, &mut waiting);
        }
        let i = self.instances.get_mut(&id).unwrap();
        i.waiting = waiting;
        i.waited = 0;
        i.foreseen.fill(false);
        i.triggered.fill(false);
        i.placed.fill(None);
        (i.keys, i.passed, i.sustaining) = (0, None, false);
        i.triggers.clear();
        i.repeats.clear();
        i.rests.clear();
        i.last_gain = None;
        i.levels.clear();
        i.dsps.clear();
        i.timeline_finished = false;
        i.start_delay = 0;
        i.state = PlaybackState::Playing;
        i.started = false;
        i.position = 0;
        self.heard.entry(event).or_default().0 += 1;
    }

    pub fn set_volume(&mut self, id: InstanceId, v: f32) {
        if let Some(i) = self.instances.get_mut(&id) { i.gain = v; }
    }

    pub fn state(&self, id: InstanceId) -> PlaybackState {
        self.instances.get(&id).map_or(PlaybackState::Stopped, |i| i.state)
    }

    fn random(&mut self) -> f32 {
        // xorshift64*: deterministic, good enough for playlist choices.
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        ((self.rng.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 40) as f32) / (1u64 << 24) as f32
    }

    fn clip(&mut self, bank: usize, subsound: u32) -> Option<Arc<Clip>> {
        let file = self.banks[bank].file.clone();
        self.samples.clip(bank, &file, subsound)
    }

    /// The entry of its playlist an instrument plays now.
    fn next_entry(&mut self, of: InstanceId, id: Guid, playlist: &crate::bank::Playlist) -> Option<usize> {
        let n = playlist.entries.len();
        let own = matches!(playlist.mode, 0 | 4);
        // In order, for each instance or for all of them.
        if own || playlist.mode == 3 {
            let next = if own { self.instances.get_mut(&of)?.sequence.entry(id).or_default() } else { self.sequence.entry(id).or_default() };
            let k = *next;
            *next += 1;
            return (n > 0).then(|| k % n);
        }
        // Shuffled: none again before the others.
        let played = if playlist.mode == 2 { self.played.remove(&id).filter(|p| p.len() < n) } else { None }.unwrap_or_default();
        let weight = |k: usize| if played.contains(&k) || !playlist.entries[k].1.is_finite() { 0.0 } else { playlist.entries[k].1.max(0.0) };
        let total: f32 = (0..n).map(weight).sum();
        let left: Vec<usize> = (0..n).filter(|k| total > 0.0 && weight(*k) > 0.0 || total <= 0.0 && !played.contains(k)).collect();
        let mut pick = self.random() * if total > 0.0 { total } else { left.len() as f32 };
        let mut chosen = left.last().copied()?;
        for &k in &left {
            let w = if total > 0.0 { weight(k) } else { 1.0 };
            if pick < w { chosen = k; break; }
            pick -= w;
        }
        if playlist.mode == 2 {
            let mut played = played;
            played.push(chosen);
            self.played.insert(id, played);
        }
        Some(chosen)
    }

    /// Resolve an instrument to the voices it starts, with its gain applied.
    fn instrument_voices(
        &mut self,
        of: InstanceId,
        id: &Guid,
        gain: f32,
        track: Guid,
        depth: u32,
        parent_delay_ms: f32,
        out: &mut Vec<Start>,
    ) {
        if depth > 8 {
            return;
        }
        let Some((bank, inst)) = self.find_instrument(id) else {
            return;
        };
        let inst = inst.clone();
        if inst.base.probability < 100.0 && self.random() * 100.0 >= inst.base.probability {
            return;
        }
        let gain = gain * db_to_gain(inst.base.volume_db);
        let track = match inst.base.output {
            Some(o) if track == Guid::NULL => o.target,
            _ => track,
        };
        let delay_ms =
            parent_delay_ms + inst.base.delay_min + (inst.base.delay_max - inst.base.delay_min) * self.random();
        match &inst.kind {
            InstrumentKind::Single { waveform } => {
                if let Some(w) = self.banks[bank].model.waveforms.get(waveform) {
                    out.push(Start::Wave {
                        loop_count: inst.base.loop_count,
                        trim: inst.base.left_trim as usize,
                        bank,
                        subsound: w.subsound,
                        gain,
                        delay_ms,
                        track,
                    });
                }
            }
            InstrumentKind::Multi { playlist } | InstrumentKind::Scatterer { playlist, .. } => {
                if let Some(k) = self.next_entry(of, *id, playlist) {
                    self.instrument_voices(of, &playlist.entries[k].0, gain, track, depth + 1, delay_ms, out);
                }
            }
            InstrumentKind::Event { event, raw } => {
                // EVIB lists the parameters passed down to a referenced event.
                let parameters = raw.get(36..).and_then(|bytes| {
                    crate::reader::Reader::new(bytes).read_structs(|r| {
                        r.u32()?;
                        r.guid()
                    }).ok()
                }).unwrap_or_default();
                out.push(Start::Event { event: *event, parameters, track, gain, delay_ms });
            }
            InstrumentKind::Command { raw } => out.extend(crate::bank::Command::parse(raw).ok().map(Start::Command)),
            InstrumentKind::Silence { raw } => out.extend(silence_length(raw).map(|v| {
                let ms = delay_ms + if self.silences_in_seconds() { v * 1000.0 } else { v };
                Start::Silence((ms.clamp(0.0, 3.6e6) * SAMPLE_RATE as f32 / 1000.0) as usize)
            })),
        }
    }

    /// Start a placement at its exact frame in the current block; returns the
    /// number of this start.
    fn start_instrument(&mut self, inst: InstanceId, id: Guid, remaining: Option<usize>, block_offset: usize) -> u32 {
        self.start_from(inst, id, remaining, block_offset, 0)
    }

    /// The same, `skip` frames into its sound: the timeline came late to it.
    fn start_from(&mut self, inst: InstanceId, id: Guid, remaining: Option<usize>, block_offset: usize, skip: usize) -> u32 {
        let serial = {
            let i = self.instances.get_mut(&inst).unwrap();
            i.next_serial += 1;
            i.next_serial
        };
        let loops = self.find_instrument(&id).filter(|(_, i)| matches!(i.kind, InstrumentKind::Multi { .. })).map_or(0, |(_, i)| i.base.loop_count);
        if loops != 0 {
            let i = self.instances.get_mut(&inst).unwrap();
            let until = remaining.map(|n| i.position + n as u64);
            i.repeats.push(Repeat { serial, instrument: id, left: loops, until });
        }
        self.start_as(serial, inst, id, remaining, block_offset, skip);
        serial
    }

    fn start_as(&mut self, serial: u32, inst: InstanceId, id: Guid, remaining: Option<usize>, block_offset: usize, skip: usize) {
        let mut v = Vec::new();
        self.instrument_voices(inst, &id, 1.0, Guid::NULL, 0, 0.0, &mut v);
        let delay_frames = |ms: f32| block_offset.saturating_add((ms.max(0.0) * SAMPLE_RATE as f32 / 1000.0) as usize);
        for start in v {
            match start {
                Start::Command(command) => self.obey(inst, command),
                Start::Silence(frames) => self.instances.get_mut(&inst).unwrap().rests.push((serial, frames)),
                Start::Wave {
                    loop_count,
                    trim,
                    bank,
                    subsound,
                    gain,
                    delay_ms,
                    track,
                } => {
                    if let Some(clip) = self.clip(bank, subsound) {
                        // One that could not be decoded has nothing to play.
                        if clip.frames == 0 || clip.audio().is_some_and(<[i16]>::is_empty) { continue; }
                        let (loop_start, loop_end) = clip.loop_points.unwrap_or((0, clip.frames));
                        let trim = if trim < clip.frames { trim } else { 0 };
                        let mut from = trim + skip;
                        if loop_count != 0 && from >= loop_end && loop_end > loop_start {
                            from = loop_start + (from - loop_start) % (loop_end - loop_start);
                        }
                        if from >= clip.frames { continue; }
                        let stream = clip.long.then(|| {
                            let file = &self.banks[bank].file;
                            self.samples.stream(file, subsound, &clip, loop_count, from)
                        }).flatten();
                        let delay = delay_frames(delay_ms);
                        self.instances.get_mut(&inst).unwrap().voices.push(Voice {
                            clip,
                            stream,
                            track,
                            pos: from,
                            loops_left: loop_count,
                            loop_start,
                            loop_end,
                            serial,
                            gain,
                            leaving: None,
                            delay,
                            remaining,
                        });
                    }
                }
                Start::Event {
                    event,
                    parameters,
                    track,
                    gain,
                    delay_ms,
                } => {
                    let mut ancestor = Some(inst);
                    while let Some(i) = ancestor {
                        if self.instances[&i].event == event { break; }
                        ancestor = self.instances[&i].parent;
                    }
                    if ancestor.is_some() { continue; }
                    let Some(child) = self.create_instance(event) else {
                        continue;
                    };
                    let inherited = parameters.iter().filter_map(|p|
                        self.instances[&inst].params.get(p).map(|&v| (*p, v))).collect();
                    let c = self.instances.get_mut(&child).unwrap();
                    c.params = inherited;
                    c.parent = Some(inst);
                    c.parent_track = track;
                    c.parent_serial = serial;
                    c.released = true;
                    c.gain = gain;
                    c.start_delay = delay_frames(delay_ms);
                    c.state = PlaybackState::Playing;
                }
            }
        }
    }

    /// The lowest kind of the commands for a parameter. What each number is
    /// has to be told from what the commands of the banks are for.
    fn commands_of_parameters(&mut self) -> Option<u32> {
        if self.parameter_commands.is_none() {
            self.parameter_commands = Some(self.banks.iter().flat_map(|b| b.model.instruments.values()).filter_map(|i| match &i.kind {
                InstrumentKind::Command { raw } => crate::bank::Command::parse(raw).ok(),
                _ => None,
            }).filter(|c| self.find_parameter(&c.target).is_some()).map(|c| c.kind).min());
        }
        self.parameter_commands.flatten()
    }

    /// The banks do not say what a silence is measured in, but theirs taken
    /// together tell: half of them would not last over two minutes.
    fn silences_in_seconds(&mut self) -> bool {
        if self.silence_seconds.is_none() {
            let mut all: Vec<f32> = self.banks.iter().flat_map(|b| b.model.instruments.values()).filter_map(|i| match &i.kind {
                InstrumentKind::Silence { raw } => silence_length(raw),
                _ => None,
            }).collect();
            all.sort_unstable_by(f32::total_cmp);
            self.silence_seconds = Some(all.get(all.len() / 2).is_none_or(|v| *v < 120.0));
        }
        self.silence_seconds == Some(true)
    }

    /// Does what a command instrument of `inst` says.
    fn obey(&mut self, inst: InstanceId, command: crate::bank::Command) {
        let first = self.commands_of_parameters();
        if let Some(p) = self.find_parameter(&command.target).cloned() {
            // To set one came before to add to one.
            let adds = first.is_some_and(|first| command.kind > first);
            let global = p.flags & crate::bank::Parameter::GLOBAL != 0;
            let now = if global { self.global_params.get(&p.id) } else { self.instances[&inst].params.get(&p.id) }.copied().unwrap_or(p.default);
            let value = if adds { now + command.value } else { command.value };
            if !value.is_finite() { return; }
            let value = value.clamp(p.minimum, p.maximum);
            if global {
                self.global_params.insert(p.id, value);
            } else {
                self.instances.get_mut(&inst).unwrap().params.insert(p.id, value);
            }
        } else if self.find_event(&command.target).is_some() {
            // The first of all was to stop every instance of an event.
            if first.is_none_or(|first| command.kind < first) {
                let all: Vec<InstanceId> = self.instances.iter()
                    .filter(|(_, i)| i.event == command.target && i.parent.is_none() && i.state == PlaybackState::Playing).map(|(&k, _)| k).collect();
                for one in all { self.stop(one, false); }
            } else if self.instances.values().filter(|i| i.event == command.target).count() < 16 {
                // Events that start each other without end are not to pile up.
                if let Some(new) = self.create_instance(command.target) {
                    self.start(new);
                    self.release(new);
                }
            }
        }
    }

    /// The timeline has left an instrument that plays on its own: what it
    /// plays comes to its end, and what goes round goes round no more.
    fn untrigger(&mut self, id: InstanceId, serial: u32) {
        let i = self.instances.get_mut(&id).unwrap();
        i.repeats.retain(|r| r.serial != serial);
        i.rests.retain(|r| r.0 != serial);
        for v in i.voices.iter_mut().filter(|v| v.serial == serial && v.loops_left != 0) {
            // The loops of a stream are decoded ahead.
            if v.stream.is_some() { v.leave(LONG_FADE); } else { v.loops_left = 0; }
        }
    }

    /// Where the event a (nested) one belongs to is, for the listener.
    fn relative_of(&self, id: InstanceId) -> [f32; 3] {
        let mut root = id;
        while let Some(parent) = self.instances[&root].parent { root = parent; }
        self.relative(self.instances[&root].world_position)
    }

    fn hold(&self, id: InstanceId, event: &Event, conditions: &[crate::bank::ParameterRange], relative: [f32; 3]) -> bool {
        conditions.iter().all(|c| self.find_parameter(&c.parameter).is_none_or(|p| c.contains(self.parameter_value(id, p, event, relative))))
    }

    /// Take note of what the event plays by its parameters alone. A sheet also
    /// names the instruments of the timeline that depend on its parameter:
    /// those wait for the timeline to reach them.
    fn start_parameter_sheets(&mut self, id: InstanceId, event: &Event) {
        let placed: HashSet<Guid> = self.banks[self.instances[&id].bank].model.timelines.get(&event.timeline).into_iter()
            .flat_map(|t| t.instruments.iter().chain(&t.instruments_2)).map(|p| p.instrument).chain(event.instruments.iter().copied()).collect();
        let mut found = Vec::new();
        for sheet_id in &event.parameter_sheets {
            let Some(sheet) = self.banks.iter().find_map(|b| b.model.parameter_sheets.get(sheet_id)) else { continue };
            for &key in sheet.instruments.iter().filter(|key| !placed.contains(key)) {
                let Some((_, instrument)) = self.find_instrument(&key) else { continue };
                let conditions = &instrument.base.conditions;
                if !conditions.iter().any(|c| c.parameter == sheet.parameter) { continue; }
                let once = instrument.base.loop_count >= 0 && !matches!(instrument.kind, InstrumentKind::Event { .. });
                found.push(Trigger { instrument: key, conditions: conditions.clone(), playing: None, once });
            }
        }
        self.instances.get_mut(&id).unwrap().triggers.extend(found);
    }

    /// Starts and stops what depends on the parameters.
    fn update_triggers(&mut self, id: InstanceId, event: &Event, offset: usize) {
        if self.instances[&id].triggers.is_empty() { return; }
        let relative = self.relative_of(id);
        let mut triggers = std::mem::take(&mut self.instances.get_mut(&id).unwrap().triggers);
        for t in &mut triggers {
            match (self.hold(id, event, &t.conditions, relative), t.playing) {
                (true, None) => t.playing = Some(self.start_instrument(id, t.instrument, None, offset)),
                (false, Some(serial)) => {
                    if !t.once { self.stop_start(id, serial); }
                    t.playing = None;
                }
                _ => {}
            }
        }
        self.instances.get_mut(&id).unwrap().triggers = triggers;
    }

    /// Stops what one start of an instrument still plays.
    fn stop_start(&mut self, id: InstanceId, serial: u32) {
        let i = self.instances.get_mut(&id).unwrap();
        i.repeats.retain(|r| r.serial != serial);
        i.rests.retain(|r| r.0 != serial);
        for v in i.voices.iter_mut().filter(|v| v.serial == serial) {
            v.leave(if v.clip.long { LONG_FADE } else { FADE });
        }
        i.voices.retain(|v| !v.finished());
        let children: Vec<InstanceId> = self.instances.range(id + 1..)
            .filter(|(_, c)| c.parent == Some(id) && c.parent_serial == serial && c.state != PlaybackState::Stopped)
            .map(|(&k, _)| k).collect();
        for child in children { self.stop(child, false); }
    }

    /// Goes on with the playlists whose entry has ended.
    fn follow_repeats(&mut self, id: InstanceId) {
        if self.instances[&id].repeats.is_empty() { return; }
        let mut repeats = std::mem::take(&mut self.instances.get_mut(&id).unwrap().repeats);
        repeats.retain_mut(|r| {
            let i = &self.instances[&id];
            let busy = i.voices.iter().any(|v| v.serial == r.serial) || i.rests.iter().any(|q| q.0 == r.serial)
                || self.instances.range(id + 1..).any(|(_, c)| c.parent == Some(id) && c.parent_serial == r.serial && c.state != PlaybackState::Stopped);
            if busy { return true; }
            let left = r.until.map(|end| end.saturating_sub(i.position) as usize);
            if r.left == 0 || left == Some(0) { return false; }
            if r.left > 0 { r.left -= 1; }
            self.start_as(r.serial, id, r.instrument, left, 0, 0);
            // One that gives nothing would be asked again for ever.
            let i = &self.instances[&id];
            i.voices.iter().any(|v| v.serial == r.serial) || i.rests.iter().any(|q| q.0 == r.serial)
                || self.instances.range(id + 1..).any(|(_, c)| c.parent == Some(id) && c.parent_serial == r.serial)
        });
        let i = self.instances.get_mut(&id).unwrap();
        repeats.append(&mut i.repeats);
        i.repeats = repeats;
    }

    fn find_bus(&self, id: &Guid) -> Option<&(BusKind, crate::bank::Bus)> {
        self.banks.iter().find_map(|b| b.model.buses.get(id))
    }

    /// Unautomated event master volume for the diagnostic description.
    fn event_gain(&self, e: &Event) -> f32 {
        self.find_bus(&e.master_bus)
            .map_or(1.0, |b| db_to_gain(b.1.body.volume_db))
    }

    /// Run an event's own mixer: tracks into the event's master bus, each
    /// bus applying its effects and volume. Writes the master's output to `out`.
    fn run_event_buses(
        &mut self,
        id: InstanceId,
        e: &Event,
        mut bufs: HashMap<Guid, Vec<f32>>,
        out: &mut [f32],
        rel: [f32; 3],
    ) {
        out.iter_mut().for_each(|s| *s = 0.0);
        // The deepest first; each once, however many tracks there are.
        let mut pending: Vec<(usize, Guid)> = bufs.keys().filter(|g| **g != e.master_bus).map(|g| (self.depth(g), *g)).collect();
        while let Some(k) = (0..pending.len()).max_by_key(|&k| pending[k]) {
            let (_, g) = pending.swap_remove(k);
            let Some(mut buf) = bufs.remove(&g) else { continue };
            let target = match self.find_bus(&g) {
                Some((_, bus)) if bus.output.target != Guid::NULL => {
                    let bus = bus.clone();
                    self.event_bus_effects(id, e, &bus, &mut buf, rel);
                    bus.output.target
                }
                _ => e.master_bus,
            };
            if target != e.master_bus && !bufs.contains_key(&target) { pending.push((self.depth(&target), target)); }
            let dst = bufs.entry(target).or_insert_with(|| vec![0.0; buf.len()]);
            dst.iter_mut().zip(&buf).for_each(|(o, s)| *o += s);
            if pending.len() > 512 { break; }
        }
        if let Some(mut buf) = bufs.remove(&e.master_bus) {
            if let Some((_, bus)) = self.find_bus(&e.master_bus) {
                let bus = bus.clone();
                self.event_bus_effects(id, e, &bus, &mut buf, rel);
            }
            out.copy_from_slice(&buf);
        }
    }

    /// Tells a bus's effects what this block wants of them. Its level, and
    /// whether nothing comes out of it, whatever goes in.
    fn tune_bus(&mut self, id: InstanceId, e: &Event, bus: &crate::bank::Bus, rel: [f32; 3]) -> (f32, bool) {
        if let Some(t) = self.instances[&id].tuned.iter().find(|t| t.0 == bus.id) { return (t.1, t.2); }
        let inputs = self.controller_inputs(id, e, rel);
        let mut mute = false;
        for fx in bus.body.effects.iter().chain(&bus.body.effects_2) {
            let effect = self.banks.iter().find_map(|b| b.model.effects.get(fx));
            if !self.instances[&id].dsps.contains_key(fx) {
                let made = effect.filter(|x| !x.bypass).and_then(|x| crate::dsp::from_effect(x, SAMPLE_RATE, self.distances(id, e)));
                self.instances.get_mut(&id).unwrap().dsps.insert(*fx, made);
            }
            if !matches!(self.instances[&id].dsps.get(fx), Some(Some(_))) { continue; }
            let auto: Vec<(usize, f32)> = (0..effect.map_or(0, |x| x.params.len()))
                .filter_map(|i| Some((i, self.automated(fx, crate::bank::property::EFFECT_PARAMETER + i as u32, &inputs)?)))
                .collect();
            if let Some(Some(d)) = self.instances.get_mut(&id).unwrap().dsps.get_mut(fx) {
                for (i, v) in &auto {
                    d.set_param(*i, *v);
                }
                d.set_position(rel);
                mute |= d.mutes();
            }
        }
        let vol = self
            .automated(&bus.id, crate::bank::property::VOLUME, &inputs)
            .unwrap_or(bus.body.volume_db);
        let v = db_to_gain(vol) * self.controlled_gain(bus);
        let inst = self.instances.get_mut(&id).unwrap();
        mute |= v == 0.0 && inst.levels.get(&bus.id).is_none_or(|l| *l == 0.0);
        inst.tuned.push((bus.id, v, mute));
        (v, mute)
    }

    fn event_bus_effects(
        &mut self,
        id: InstanceId,
        e: &Event,
        bus: &crate::bank::Bus,
        buf: &mut [f32],
        rel: [f32; 3],
    ) {
        let (v, mute) = self.tune_bus(id, e, bus, rel);
        let silent = buf.iter().all(|s| *s == 0.0);
        let inst = self.instances.get_mut(&id).unwrap();
        let chain = || bus.body.effects.iter().chain(&bus.body.effects_2);
        // What nobody hears is not worth its work.
        if !self.thorough && (mute || silent && chain().all(|fx| inst.dsps.get(fx).and_then(|d| d.as_ref()).is_none_or(|d| d.settled()))) {
            if !silent { buf.fill(0.0); }
            inst.rest(bus, v);
            return;
        }
        for fx in chain() {
            if let Some(Some(d)) = inst.dsps.get_mut(fx) { d.process(buf, 2); }
        }
        let from = inst.levels.insert(bus.id, v).unwrap_or(v);
        crate::dsp::ramp(buf, 2, [from; 2], [v; 2]);
    }

    /// Whether what goes into a bus of an event is lost on its way out of it.
    fn way_is_mute(&mut self, id: InstanceId, e: &Event, bus: Guid, rel: [f32; 3]) -> bool {
        let mut at = bus;
        for _ in 0..64 {
            let bus = self.find_bus(&at).map(|(_, b)| b.clone());
            if let Some(bus) = &bus {
                if self.tune_bus(id, e, bus, rel).1 { return true; }
            }
            if at == e.master_bus { return false; }
            at = bus.map(|b| b.output.target).filter(|t| *t != Guid::NULL).unwrap_or(e.master_bus);
        }
        false
    }

    /// Of the events with something to say and those they are in, the ones
    /// nobody hears: too far, or turned down by the rain that does not fall.
    fn unheard(&mut self, ids: Vec<InstanceId>) -> HashSet<InstanceId> {
        let mut all = std::collections::BTreeSet::new();
        for id in ids {
            let mut at = Some(id);
            while let Some(id) = at.filter(|id| all.insert(*id)) { at = self.instances[&id].parent; }
        }
        let mut unheard = HashSet::new();
        for id in all {
            let i = &self.instances[&id];
            let (bank, event, owner, track) = (i.bank, i.event, i.parent, i.parent_track);
            let rel = self.relative_of(id);
            let lost = owner.is_some_and(|p| {
                let i = &self.instances[&p];
                let e = self.banks[i.bank].model.events[&i.event].clone();
                unheard.contains(&p) || self.way_is_mute(p, &e, track, rel)
            });
            let e = self.banks[bank].model.events[&event].clone();
            if lost || self.way_is_mute(id, &e, e.master_bus, rel) { unheard.insert(id); }
        }
        unheard
    }

    /// Number of buses between `id` and the root master bus.
    fn depth(&self, id: &Guid) -> usize {
        let mut d = 0;
        let mut cur = *id;
        while let Some((_, b)) = self.find_bus(&cur) {
            if b.output.target == Guid::NULL || d > 64 {
                break;
            }
            cur = b.output.target;
            d += 1;
        }
        d
    }

    /// Run the mixer's buses: effects then volume on each, deepest first,
    /// each adding into its output. The root's result goes to `out`.
    fn process_buses(&mut self, out: &mut [f32]) {
        let mut pending: Vec<Guid> = self.bus_buffers.keys().copied().collect();
        // Make sure every bus on the way to the root has a buffer.
        let mut k = 0;
        while k < pending.len() {
            if let Some((_, b)) = self.find_bus(&pending[k]) {
                let t = b.output.target;
                if t != Guid::NULL && !self.bus_buffers.contains_key(&t) {
                    self.bus_buffers.insert(t, vec![0.0; out.len()]);
                    pending.push(t);
                }
            }
            k += 1;
        }
        pending.sort_by_key(|g| std::cmp::Reverse(self.depth(g)));
        for g in pending {
            let Some(mut buf) = self.bus_buffers.remove(&g) else {
                continue;
            };
            let Some((_, bus)) = self.find_bus(&g).cloned() else {
                continue;
            };
            for e in bus.body.effects.iter().chain(&bus.body.effects_2) {
                if !self.dsps.contains_key(e) {
                    let made = self
                        .banks
                        .iter()
                        .find_map(|b| b.model.effects.get(e))
                        .and_then(|fx| {
                            if fx.bypass {
                                None
                            } else {
                                crate::dsp::from_effect(fx, SAMPLE_RATE, (1.0, 20.0))
                            }
                        });
                    self.dsps.insert(*e, made);
                }
                if let Some(Some(d)) = self.dsps.get_mut(e) {
                    d.process(&mut buf, 2);
                }
            }
            let mut v = db_to_gain(bus.body.volume_db) * self.controlled_gain(&bus);
            let root = bus.output.target == Guid::NULL;
            if root { v *= self.channels.master_volume.unwrap_or(1.0); }
            let from = self.levels.insert(g, v).unwrap_or(v);
            crate::dsp::ramp(&mut buf, 2, [from; 2], [v; 2]);
            let dst = if root {
                &mut *out
            } else {
                self.bus_buffers.entry(bus.output.target).or_insert_with(|| vec![0.0; buf.len()])
            };
            for (o, s) in dst.iter_mut().zip(&buf) { *o += s; }
        }
        self.bus_buffers.clear();
    }

    /// The jump the timeline takes within `frames` of `pos`: from where, and
    /// to where.
    fn next_jump(&mut self, id: InstanceId, event: &Event, pos: u64, frames: u64, relative: [f32; 3]) -> Option<(u64, u64)> {
        let bank = self.instances[&id].bank;
        let model = &self.banks[bank].model;
        let t = model.timelines.get(&event.timeline)?;
        let last = pos + frames;
        let mut found: Option<(u64, u64, f32)> = None;
        if self.banks.iter().any(|b| !b.model.transitions.is_empty()) {
            for (tr, to) in model.transitions.get(&event.timeline)? {
                // The point it starts from was already looked at.
                let from = u64::from(tr.start).max(if pos == 0 { 0 } else { pos + 1 });
                let at = on_the_beat(t, from, tr.quantization);
                if at > u64::from(tr.end) || at > last || found.is_some_and(|f| f.0 <= at) { continue; }
                if self.hold(id, event, &tr.conditions, relative) { found = Some((at, u64::from(*to), tr.chance)); }
            }
        } else {
            // Without them, the regions go round. The innermost of those that end here.
            found = t.markers.iter().filter(|m| m.length >= SAMPLE_RATE / 20)
                .map(|m| (u64::from(m.position) + u64::from(m.length), u64::from(m.position), 100.0))
                .filter(|r| (pos + 1..=last).contains(&r.0)).max_by_key(|r| r.1);
        }
        let (at, to, chance) = found?;
        (chance >= 100.0 || self.random() * 100.0 < chance).then_some((at, to))
    }

    /// Moves the timeline from one point to another. What plays on its own
    /// goes on if its place holds both.
    fn jump(&mut self, id: InstanceId, event: &Event, from: u64, to: u64) {
        let bank = self.instances[&id].bank;
        let Some(t) = self.banks[bank].model.timelines.get(&event.timeline) else { return };
        let free = t.instruments.len();
        let places: Vec<(u64, u64)> = t.instruments.iter().chain(&t.instruments_2)
            .map(|p| (u64::from(p.start), u64::from(p.start) + u64::from(p.length))).collect();
        for (k, (start, end)) in places.into_iter().enumerate() {
            let within = |x: u64| (start..end).contains(&x);
            let i = &self.instances[&id];
            if k < free && i.triggered[k] && within(from.saturating_sub(1)) && within(to) { continue; }
            match i.placed[k] {
                Some(serial) if k < free => self.untrigger(id, serial),
                Some(serial) => self.stop_start(id, serial),
                None => {}
            }
            let i = self.instances.get_mut(&id).unwrap();
            (i.placed[k], i.triggered[k], i.foreseen[k]) = (None, false, false);
        }
        self.instances.get_mut(&id).unwrap().passed = None;
    }

    /// The sustain point that holds the timeline within `frames` of `pos`.
    fn held_at(&mut self, id: InstanceId, event: &Event, pos: u64, frames: u64, relative: [f32; 3]) -> Option<u64> {
        let bank = self.instances[&id].bank;
        let t = self.banks[bank].model.timelines.get(&event.timeline)?;
        let mut points: Vec<(u64, bool)> = t.sustain.iter().filter(|p| (pos..pos + frames).contains(&u64::from(p.position)))
            .map(|p| (u64::from(p.position), !p.conditions.is_empty() && self.hold(id, event, &p.conditions, relative) || p.conditions.is_empty())).collect();
        points.sort_unstable();
        let bare: HashSet<u64> = t.sustain.iter().filter(|p| p.conditions.is_empty()).map(|p| u64::from(p.position)).collect();
        for (at, holds) in points {
            let i = self.instances.get_mut(&id).unwrap();
            if i.passed == Some(at) { continue; }
            if holds {
                if !bare.contains(&at) || i.keys == 0 { return Some(at); }
                i.keys -= 1;
            }
            i.passed = Some(at);
        }
        None
    }

    /// Playing instances that stand still in this block: those of a paused
    /// bus, and new ones whose first samples are still being decoded (their
    /// layers then start together), with everything nested in them.
    fn held_instances(&mut self) -> HashSet<InstanceId> {
        let mut held = HashSet::new();
        for i in self.instances.values_mut().filter(|i| !i.started && i.state == PlaybackState::Playing) {
            i.waiting.retain(|c| c.audio().is_none());
            i.waited += 1;
            if i.waited > LONGEST_WAIT { i.waiting.clear(); }
        }
        let pausing = !self.paused_buses.is_empty();
        for (&id, i) in &self.instances {
            let paused = || self.is_paused(self.banks[i.bank].model.events[&i.event].input_bus);
            if match i.parent {
                Some(p) => held.contains(&p),
                None => (!i.started && !i.waiting.is_empty()) || (pausing && paused()),
            } {
                held.insert(id);
            }
        }
        held
    }

    /// Drops the released instances that ended. One whose nested events are
    /// still on their way out stays: they are mixed into it.
    fn forget_finished(&mut self) {
        let mut done = Vec::new();
        let mut owners = HashSet::new();
        // Nested events come after their owners.
        for (&id, i) in self.instances.iter().rev() {
            if i.released && i.state == PlaybackState::Stopped && i.voices.is_empty() && !owners.contains(&id) {
                done.push(id);
            } else if let Some(owner) = i.parent {
                owners.insert(owner);
            }
        }
        for id in done { self.instances.remove(&id); }
    }

    /// Goes on after a fault while mixing: what was playing is given up, and
    /// whoever asks finds it stopped.
    pub fn recover(&mut self) {
        for i in self.instances.values_mut() {
            i.state = PlaybackState::Stopped;
            i.voices.clear();
            i.triggers.clear();
            i.repeats.clear();
            i.rests.clear();
        }
        self.instances.retain(|_, i| i.parent.is_none() && !i.released);
        self.bus_buffers.clear();
        self.dsps.clear();
        self.levels.clear();
        self.channels.stop_all();
    }

    /// Mix `frames` frames of stereo into `out` (interleaved, added).
    pub fn mix(&mut self, out: &mut [f32]) {
        let frames = out.len() / 2;
        let held = self.held_instances();
        let mut scratch = vec![0f32; out.len()];
        let mut event_tracks: BTreeMap<InstanceId, HashMap<Guid, Vec<f32>>> = BTreeMap::new();
        let (mut spare, mut streamed) = (Vec::new(), Vec::new());
        let mut cursor = 0;
        while let Some((&id, instance)) = self.instances.range(cursor..).next() {
            cursor = id + 1;
            if instance.state != PlaybackState::Playing && !instance.voices.is_empty() {
                // Stopped: only its way out is left.
                let inst = self.instances.get_mut(&id).unwrap();
                for v in &mut inst.voices {
                    let buf = event_tracks.entry(id).or_default().entry(v.track).or_insert_with(|| vec![0.0; out.len()]);
                    v.play_out(buf, &mut spare, &mut streamed);
                }
                inst.voices.retain(|v| !v.finished());
                continue;
            }
            if instance.state != PlaybackState::Playing || instance.timeline_finished || held.contains(&id) {
                continue;
            }
            let leading_silence = instance.start_delay;
            if leading_silence >= frames {
                self.instances.get_mut(&id).unwrap().start_delay -= frames;
                continue;
            }
            let active_frames = frames - leading_silence;
            self.instances.get_mut(&id).unwrap().start_delay = 0;
            let (bank, event) = {
                let i = &self.instances[&id];
                (i.bank, self.banks[i.bank].model.events[&i.event].clone())
            };
            let first_block = !self.instances[&id].started;
            if first_block {
                self.instances.get_mut(&id).unwrap().started = true;
                for g in event.instruments.clone() {
                    self.start_instrument(id, g, None, leading_silence);
                }
                self.start_parameter_sheets(id, &event);
            }
            self.update_triggers(id, &event, leading_silence);
            // Timeline triggers within this block, how far it goes and the
            // jump it takes.
            let mut steps = active_frames as u64;
            let mut leap = None;
            if let Some(t) = self.banks[bank]
                .model
                .timelines
                .get(&event.timeline)
                .cloned()
            {
                let pos = self.instances[&id].position;
                if self.instances[&id].watch_markers {
                    let end = pos + active_frames as u64;
                    for marker in &t.markers {
                        let at = u64::from(marker.position);
                        if marker.length == 0 && !marker.name.is_empty() && at <= end
                            && (at > pos || (first_block && pos == 0 && at == 0))
                        {
                            let ms = (at * 1000 / u64::from(SAMPLE_RATE)) as i32;
                            self.timeline_markers.push((id, marker.name.clone(), ms));
                        }
                    }
                }
                let relative = self.relative_of(id);
                if let Some(at) = self.held_at(id, &event, pos, steps, relative) {
                    steps = at - pos;
                    self.instances.get_mut(&id).unwrap().sustaining = true;
                } else {
                    self.instances.get_mut(&id).unwrap().sustaining = false;
                    leap = self.next_jump(id, &event, pos, steps, relative);
                }
                let until = leap.map_or(pos + steps.max(1), |(at, _)| at);
                let free = t.instruments.len();
                for (k, p) in t.instruments.iter().chain(&t.instruments_2).enumerate() {
                    let conditions = self.find_instrument(&p.instrument).map(|(_, i)| i.base.conditions.clone()).unwrap_or_default();
                    let (start, end) = (u64::from(p.start), u64::from(p.start) + u64::from(p.length));
                    if self.instances[&id].triggered[k] {
                        if let Some(serial) = self.instances[&id].placed[k] {
                            if pos >= end {
                                self.instances.get_mut(&id).unwrap().placed[k] = None;
                                if k < free { self.untrigger(id, serial); }
                            } else if !conditions.is_empty() && !self.hold(id, &event, &conditions, relative) {
                                // One with conditions of its own stops with them.
                                self.stop_start(id, serial);
                                let i = self.instances.get_mut(&id).unwrap();
                                (i.placed[k], i.triggered[k]) = (None, false);
                            }
                        }
                        continue;
                    }
                    if pos > start && pos >= end { continue; }
                    if self.samples.in_background() && !self.instances[&id].foreseen[k] && start < pos + active_frames as u64 + u64::from(FORESEEN) {
                        self.instances.get_mut(&id).unwrap().foreseen[k] = true;
                        self.foresee_instrument(&p.instrument, 0, &mut Vec::new());
                    }
                    if start < until && self.hold(id, &event, &conditions, relative) {
                        let late = pos.saturating_sub(start) as usize;
                        let offset = leading_silence + start.saturating_sub(pos) as usize;
                        let serial = if k < free {
                            self.start_instrument(id, p.instrument, None, offset)
                        } else {
                            self.start_from(id, p.instrument, Some(p.length as usize - late), offset, late)
                        };
                        let i = self.instances.get_mut(&id).unwrap();
                        (i.triggered[k], i.placed[k]) = (true, Some(serial));
                    }
                }
            }
            let inst = self.instances.get_mut(&id).unwrap();
            for v in &mut inst.voices {
                let buf = event_tracks.entry(id).or_default()
                    .entry(v.track)
                    .or_insert_with(|| vec![0.0; out.len()]);
                v.play_out(buf, &mut spare, &mut streamed);
            }
            inst.voices.retain(|v| !v.finished());
            for rest in &mut inst.rests { rest.1 = rest.1.saturating_sub(active_frames); }
            inst.rests.retain(|rest| rest.1 > 0);
            let now = inst.position + steps;
            inst.position = leap.map_or(now, |(at, to)| to + (now - at));
            if let Some((at, to)) = leap { self.jump(id, &event, at, to); }
            self.follow_repeats(id);
            let inst = self.instances.get_mut(&id).unwrap();
            let end = self.banks[bank]
                .model
                .timelines
                .get(&event.timeline)
                .map_or(0, |t| t.end() as u64);
            // A persistent parameter event can start another layer after silence.
            let waiting_for_parameter = event.flags & 2 != 0 && inst.triggers.iter().any(|t| !t.once);
            if inst.voices.is_empty() && inst.repeats.is_empty() && inst.rests.is_empty() && inst.position >= end && !waiting_for_parameter && !inst.sustaining {
                // While something nested in it plays, it goes on following its
                // parameters: the music changes with the state of the game.
                let nested = self.instances.range(id + 1..).any(|(_, c)| c.parent == Some(id) && c.state != PlaybackState::Stopped);
                self.instances.get_mut(&id).unwrap().timeline_finished = !nested;
            }
        }

        // Child instances have higher IDs. Mix them first, into the track
        // that owns the event instrument. This lets the parent's spatializer,
        // automation and volume act on its own voices and its children together.
        self.instances.values_mut().for_each(|i| i.tuned.clear());
        let unheard = if self.thorough { HashSet::new() } else { self.unheard(event_tracks.keys().copied().collect::<Vec<_>>()) };
        while let Some((id, tracks)) = event_tracks.pop_last() {
            if unheard.contains(&id) {
                let i = self.instances.get_mut(&id).unwrap();
                i.last_gain = Some(i.gain);
                i.dsps.values_mut().flatten().for_each(|d| d.rest());
                for (bus, level, _) in &i.tuned { i.levels.insert(*bus, *level); }
                if i.parent.is_none() { self.heard.entry(i.event).or_default(); }
                continue;
            }
            let instance = &self.instances[&id];
            let event = self.banks[instance.bank].model.events[&instance.event].clone();
            let parent = instance.parent;
            let target = instance.parent_track;
            let gain = instance.gain;
            let instance_event = instance.event;
            let mut root = id;
            while let Some(owner) = self.instances[&root].parent { root = owner; }
            let rel = self.relative(self.instances[&root].world_position);
            self.run_event_buses(id, &event, tracks, &mut scratch, rel);
            let dst = if let Some(owner) = parent {
                event_tracks.entry(owner).or_default().entry(target).or_insert_with(|| vec![0.0; out.len()])
            } else {
                self.bus_buffers.entry(event.input_bus).or_insert_with(|| vec![0.0; out.len()])
            };
            let from = self.instances.get_mut(&id).unwrap().last_gain.replace(gain).unwrap_or(gain);
            crate::dsp::ramp(&mut scratch, 2, [from; 2], [gain; 2]);
            let mut peak = 0f32;
            for (o, s) in dst.iter_mut().zip(&scratch) {
                *o += s;
                peak = peak.max(s.abs());
            }
            let i = self.instances.get_mut(&id).unwrap();
            i.peak = i.peak.max(peak);
            if parent.is_none() {
                let heard = self.heard.entry(instance_event).or_default();
                heard.1 = heard.1.max(peak * gain);
            }
        }
        // A parent remains playing until its last nested event finishes.
        let mut playing_parents = HashSet::new();
        for (&id, i) in self.instances.iter_mut().rev() {
            if i.timeline_finished && !playing_parents.contains(&id) { i.state = PlaybackState::Stopped; }
            if i.state != PlaybackState::Stopped {
                if let Some(parent) = i.parent { playing_parents.insert(parent); }
            }
        }
        self.forget_finished();
        self.process_buses(out);
        let listener = self.listener;
        self.channels.mix(out, |p| relative_to(listener, p));
        self.channels.reap();
    }

    pub fn lookup_event(&self, strings: &crate::strings::StringTable, path: &str) -> Option<Guid> {
        strings.lookup(path)
    }
}

impl Studio {
    /// How an event is put together, line by line, for the log: a sound that
    /// does not play as it should is only understood with its bank at hand.
    pub fn describe_event(&self, path: &str) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(event) = self.event_by_path(path) { self.describe(event, 0, &mut out); }
        out
    }

    fn describe(&self, id: Guid, depth: usize, out: &mut Vec<String>) {
        if depth > 8 || out.len() > 600 { return; }
        let Some((bank, event)) = self.banks.iter().enumerate().find_map(|(b, bank)| Some((b, bank.model.events.get(&id)?))) else { return };
        let pad = " ".repeat(depth);
        let name = |g: &Guid| self.find_parameter(g).map_or_else(|| "?".to_string(), |p| p.name.clone());
        let event_name = |g: &Guid| self.strings.path(g).map_or_else(|| g.to_string(), str::to_string);
        let ranges = |c: &[crate::bank::ParameterRange], known: bool| c.iter().map(|c| format!("{} {}..{}", name(&c.parameter), c.min, c.max))
            .chain((!known).then(|| "+?".to_string())).collect::<Vec<_>>().join(", ");
        let mut line = |text: String| out.push(format!("{pad}{text}"));
        line(event_name(&id));
        line(format!("event flags {} sheets {} direct {}", event.flags, event.parameter_sheets.len(), event.instruments.len()));
        let mut nested = Vec::new();
        let mut one = |g: &Guid, place: String, out: &mut dyn FnMut(String)| {
            let Some((_, i)) = self.find_instrument(g) else { return out(format!(" {place} unknown instrument")) };
            let kind = match &i.kind {
                InstrumentKind::Event { event, .. } => { nested.push(*event); format!("event {}", event_name(event)) }
                InstrumentKind::Command { raw } => crate::bank::Command::parse(raw).map_or_else(|_| "command ?".into(), |c| {
                    let on = if self.find_parameter(&c.target).is_some() { name(&c.target) } else { event_name(&c.target) };
                    format!("command {} on {on} {}", c.kind, c.value)
                }),
                InstrumentKind::Multi { playlist } => {
                    let of: Vec<String> = playlist.entries.iter().take(4).map(|(g, w)| match self.find_instrument(g).map(|(_, i)| &i.kind) {
                        Some(InstrumentKind::Event { event, .. }) => { if nested.len() < 24 { nested.push(*event); } format!("{} {w}", event_name(event)) }
                        Some(InstrumentKind::Silence { raw }) => format!("silence of {:?} {w}", silence_length(raw)),
                        Some(other) => format!("{} {w}", format!("{other:?}").split(' ').next().unwrap_or("?").to_lowercase()),
                        None => "?".into(),
                    }).collect();
                    format!("multi {} of {} ({})", playlist.mode, playlist.entries.len(), of.join(", "))
                }
                InstrumentKind::Scatterer { playlist, .. } => format!("scatterer of {}", playlist.entries.len()),
                InstrumentKind::Silence { raw } => format!("silence of {:?}", silence_length(raw)),
                other => format!("{other:?}").split(' ').next().unwrap_or("?").to_lowercase(),
            };
            out(format!(" {place} {kind} loop {} {} dB{}{} when [{}]", i.base.loop_count, i.base.volume_db,
                if i.base.delay_max > 0.0 { format!(" after {}..{} ms", i.base.delay_min, i.base.delay_max) } else { String::new() },
                if i.base.probability < 100.0 { format!(" {} %", i.base.probability) } else { String::new() },
                ranges(&i.base.conditions, i.base.conditions_known)));
        };
        for sheet in event.parameter_sheets.iter().filter_map(|s| self.banks.iter().find_map(|b| b.model.parameter_sheets.get(s))) {
            line(format!("sheet of {}", name(&sheet.parameter)));
            for g in &sheet.instruments { one(g, "-".into(), &mut line); }
        }
        for g in &event.instruments { one(g, "direct".into(), &mut line); }
        if let Some(t) = self.banks[bank].model.timelines.get(&event.timeline) {
            let free = t.instruments.len();
            for (k, p) in t.instruments.iter().chain(&t.instruments_2).enumerate() {
                one(&p.instrument, format!("{} {}+{}", if k < free { "at" } else { "locked" }, p.start, p.length), &mut line);
            }
            for m in &t.markers { line(format!(" marker {}+{} {}", m.position, m.length, m.name)); }
            for p in &t.sustain { line(format!(" waits at {} [{}]", p.position, ranges(&p.conditions, p.conditions_known))); }
            for m in &t.tempos { line(format!(" tempo at {}: {}/{} {}", m.position, m.signature.0, m.signature.1, m.beats_per_minute)); }
            for (r, to) in self.banks[bank].model.transitions.get(&event.timeline).into_iter().flatten() {
                line(format!(" from {}..{} to {to} every {:?} {} % [{}]", r.start, r.end, r.quantization, r.chance, ranges(&r.conditions, r.conditions_known)));
            }
            if let Some(c) = self.banks[bank].model.timeline_controllers.get(&event.timeline).filter(|c| !c.is_empty()) {
                line(format!(" {} curves over time, seconds {}", c.len(), self.banks[bank].model.timed_in_seconds.contains(&event.timeline)));
            }
        }
        let mut seen = HashSet::new();
        nested.retain(|e| seen.insert(*e));
        for event in nested { self.describe(event, depth + 1, out); }
    }

    /// What plays now: events, voices.
    pub fn playing(&self) -> (usize, usize) {
        let events = self.instances.values().filter(|i| i.state == PlaybackState::Playing).count();
        (events, self.instances.values().map(|i| i.voices.len()).sum())
    }

    /// What plays, for the log. The music as it is put together, and the
    /// rest by name: how many there are, how loud the loudest of them has
    /// been since last asked, how near the nearest is and what it is told.
    pub fn now_playing(&mut self) -> Vec<String> {
        let name = |g: &Guid| self.strings.path(g).map_or_else(|| g.to_string(), str::to_string);
        let db = |v: f32| 20.0 * v.max(1e-6).log10();
        let mut lines = Vec::new();
        let mut others: BTreeMap<String, (usize, usize, f32, f32, InstanceId)> = BTreeMap::new();
        for (&id, i) in self.instances.iter().filter(|(_, i)| i.state != PlaybackState::Stopped) {
            let mut root = id;
            while let Some(owner) = self.instances[&root].parent { root = owner; }
            let top = name(&self.instances[&root].event);
            if top.starts_with("event:/Music/") {
                lines.push(format!("{}{} at {:.1} s, {} voices, {:.0} dB{}", if i.parent.is_some() { "- " } else { "" }, name(&i.event),
                    i.position as f32 / SAMPLE_RATE as f32, i.voices.len(), db(i.peak), if i.sustaining { ", waiting" } else { "" }));
                continue;
            }
            let [x, y, z] = self.relative(self.instances[&root].world_position);
            let one = others.entry(top).or_insert((0, 0, 0.0, f32::MAX, root));
            one.0 += usize::from(root == id);
            one.1 += i.voices.len();
            one.2 = one.2.max(if root == id { i.peak } else { 0.0 });
            let away = (x * x + y * y + z * z).sqrt();
            if away < one.3 { (one.3, one.4) = (away, root); }
        }
        let mut others: Vec<_> = others.into_iter().collect();
        others.sort_by(|a, b| b.1 .2.total_cmp(&a.1 .2));
        for (name, (events, voices, peak, away, nearest)) in others {
            let i = &self.instances[&nearest];
            let mut told: Vec<String> = i.params.iter().filter_map(|(p, v)| Some(format!("{} {v}", self.find_parameter(p)?.name))).collect();
            told.sort_unstable();
            lines.push(format!("{name} x{events}, {voices} voices, {:.0} dB, {away:.1} away, gain {:.2}{}{}", db(peak), i.gain,
                if told.is_empty() { "" } else { ", " }, told.join(" ")));
        }
        for i in self.instances.values_mut() { i.peak = 0.0; }
        let heard = std::mem::take(&mut self.heard);
        let name = |g: &Guid| self.strings.path(g).map_or_else(|| g.to_string(), str::to_string);
        // What has come and gone since: a blow or a step is hardly ever
        // playing when it is asked.
        let mut started: Vec<_> = heard.into_iter().filter(|(_, (n, _))| *n > 0).collect();
        started.sort_by(|a, b| b.1 .1.total_cmp(&a.1 .1));
        for some in started.chunks(6) {
            let some: Vec<String> = some.iter().map(|(g, (n, peak))| format!("{} x{n} {}", name(g).trim_start_matches("event:/"),
                if *peak > 0.0 { format!("{:.0} dB", db(*peak)) } else { "silent".to_string() })).collect();
            lines.push(format!("started: {}", some.join(", ")));
        }
        let volumes: Vec<String> = self.vca_volumes.iter().map(|(g, v)| format!("{} {v:.2}", name(g).trim_start_matches("vca:/Settings_"))).collect();
        if !volumes.is_empty() { lines.push(format!("volumes: {}", volumes.join(", "))); }
        lines
    }

    /// The kinds of objects in the banks that are not read.
    pub fn unread(&self) -> std::collections::BTreeMap<String, usize> {
        let mut all = std::collections::BTreeMap::new();
        for (kind, n) in self.banks.iter().flat_map(|b| &b.model.unread) { *all.entry(kind.clone()).or_default() += n; }
        all
    }

    #[doc(hidden)]
    pub fn debug_instance(&self, id: InstanceId) -> String {
        let Some(i) = self.instances.get(&id) else { return "released".into() };
        let e = &self.banks[i.bank].model.events[&i.event];
        format!(
            "voices={} state={:?} pos={} route={} inst={} tl={:?}",
            i.voices.len(),
            i.state,
            i.position,
            self.event_gain(e),
            e.instruments.len(),
            self.banks[i.bank]
                .model
                .timelines
                .get(&e.timeline)
                .map(|t| t.instruments.len())
        )
    }
}

#[cfg(test)]
mod lifetime_tests {
    use super::*;

    #[test]
    #[ignore = "requires the installed World/Ambiance rain event"]
    fn rain_layers_follow_a_running_event_across_dry_and_wet_periods() {
        let game = std::path::PathBuf::from(std::env::var_os("PZ_GAME_DIR").unwrap());
        let mut studio = Studio::new(SetupHeaders::from_game_dir(&game).unwrap());
        for bank in crate::startup_bank_paths(&game) { studio.load_bank(&bank).unwrap(); }
        // The nested rainfall event stays playing when dry. Its concrete-only
        // child stops when started on dry ground, as in the native Studio runtime.
        let rain = Guid::parse("eaeac53f-f54d-45c9-a531-d1239487d504").unwrap();
        let concrete = Guid::parse("40842ae1-1dd2-424b-9ff3-57585934109e").unwrap();
        for event in [rain, concrete] { assert!(!studio.event_info(&event).unwrap().is_oneshot); }
        let id = studio.create_instance(rain).unwrap();
        let child = studio.create_instance(concrete).unwrap();
        assert!(studio.set_global_parameter("RainIntensity", 0.0));
        studio.start(id);
        studio.start(child);
        let mut block = vec![0.0; 2048];
        studio.mix(&mut block);
        assert_eq!(studio.state(id), PlaybackState::Playing);
        assert_eq!(studio.state(child), PlaybackState::Stopped);
        assert!(block.iter().all(|&sample| sample == 0.0));
        for _ in 0..2 {
            assert!(studio.set_global_parameter("RainIntensity", 1.0));
            studio.mix(&mut block);
            let voices = &studio.instances[&id].voices;
            for expected in ["world_ext_rain_concrete_very_strong", "world_ext_rain_general_very_strong", "world_ext_rain_general_rumble"] {
                assert!(voices.iter().any(|v| studio.samples.sample_of(&v.clip).is_some_and(|(bank, sample)|
                    studio.banks[bank].file.fsb.as_ref().unwrap()
                        .samples[sample as usize].name.as_deref() == Some(expected))), "{expected}");
            }
            // Advance each real voice across its authored end in the next block.
            let count = voices.len();
            for v in &mut studio.instances.get_mut(&id).unwrap().voices {
                assert!(v.loops_left < 0);
                v.pos = v.loop_end - 1;
            }
            block.fill(0.0);
            studio.mix(&mut block);
            assert_eq!(studio.instances[&id].voices.len(), count);
            assert!(studio.instances[&id].voices.iter().all(|v| v.pos == v.loop_start + 1023));
            assert!(block.iter().any(|sample| sample.abs() > 1e-6));
            assert!(studio.set_global_parameter("RainIntensity", 0.0));
            block.fill(0.0);
            studio.mix(&mut block);
            assert!(studio.instances[&id].voices.is_empty());
            assert_eq!(studio.state(id), PlaybackState::Playing);
        }
        studio.stop(id, true);
        assert_eq!(studio.state(id), PlaybackState::Stopped);
    }

    #[test]
    #[ignore = "requires installed FMOD banks in PZ_GAME_DIR"]
    fn nonfinite_camera_zoom_keeps_its_previous_global_value() {
        let game = std::path::PathBuf::from(std::env::var_os("PZ_GAME_DIR").unwrap());
        let mut studio = Studio::new(SetupHeaders::from_game_dir(&game).unwrap());
        for bank in crate::startup_bank_paths(&game) { studio.load_bank(&bank).unwrap(); }
        // Select an event actually using CameraZoom so both public instance
        // setters and both system setters address the same bank parameter.
        let (event, parameter) = studio.event_paths().iter().find_map(|path| {
            let event = studio.event_by_path(path)?;
            let zoom = studio.event_info(&event)?.parameters.into_iter().find(|p| p.name == "CameraZoom")?;
            Some((event, zoom))
        }).unwrap();
        let id = studio.create_instance(event).unwrap();
        studio.set_global_parameter_by_id(parameter.id, 0.375);
        for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(!studio.set_global_parameter("CameraZoom", invalid));
            assert!(!studio.set_parameter_by_name(id, "CameraZoom", invalid));
            studio.set_parameter_by_id(id, parameter.id, invalid);
            studio.set_global_parameter_by_id(parameter.id, invalid);
            assert_eq!(studio.global_params.get(&parameter.guid), Some(&0.375));
        }
    }

    #[test]
    #[ignore = "requires the installed Footsteps event and FSB samples"]
    fn footstep_parameter_sheets_select_the_native_sample_families() {
        let game = std::path::PathBuf::from(std::env::var_os("PZ_GAME_DIR").unwrap());
        let mut studio = Studio::new(SetupHeaders::from_game_dir(&game).unwrap());
        for bank in crate::startup_bank_paths(&game) { studio.load_bank(&bank).unwrap(); }
        let footsteps = studio.event_by_path("event:/Character/Foley/Footsteps").unwrap();
        let concrete = "Player_Fs_Concrete_Sneakers_Walk_";
        for (material, shoe, gait, overlay, base_family, layer_family) in [
            (2, 3, 3, 0, concrete, None),
            (0, 0, 0, 0, "Player_Fs_Wood_Loose_Barefoot_Sneak_", None),
            (7, 3, 3, 0, "Player_Fs_Wood_Loose_Sneakers_Walk_", None),
            (2, 3, 5, 0, "Player_Fs_Concrete_Sneakers_Sprint_", None),
            (12, 1, 1, 0, "Player_Fs_Metal_Boots_Sneak_", None),
            (2, 3, 3, 1, concrete, Some("Player_Fs_Glass_Walk_")),
            (2, 3, 3, 2, concrete, Some("Player_Fs_Water_Walk_")),
            (2, 3, 3, 3, concrete, Some("Player_Fs_Water_Walk_")),
            (2, 3, 3, 4, concrete, Some("Player_Fs_Garbage_Walk_")),
            (2, 3, 3, 5, concrete, Some("Player_Fs_Leaves_Walk_")),
        ] {
            let id = studio.create_instance(footsteps).unwrap();
            for (name, value) in [("FootstepMaterial", material), ("FootstepMaterial2", overlay),
                ("ShoeType", shoe), ("CharacterMovementSpeed", gait)] {
                assert!(studio.set_parameter_by_name(id, name, value as f32));
            }
            studio.start(id);
            let mut block = [0.0; 1024 * 2];
            studio.mix(&mut block);
            let playing: Vec<_> = studio.instances.values().flat_map(|i| &i.voices)
                .map(|voice| {
                    let (bank, sample) = studio.samples.sample_of(&voice.clip).unwrap();
                    studio.banks[bank].file.fsb.as_ref().unwrap().samples[sample as usize].name.as_deref().unwrap()
                }).collect();
            assert_eq!(playing.len(), 1 + usize::from(layer_family.is_some()), "{material}/{shoe}/{gait}/{overlay}: {playing:?}");
            for expected in [Some(base_family), layer_family].into_iter().flatten() {
                assert!(playing.iter().any(|s| s.starts_with(expected)), "{playing:?} expected {expected}");
            }
            let mut samples = vec![0.0; 12000 * 2];
            studio.mix(&mut samples);
            assert!(samples.iter().all(|s| s.is_finite()));
            let peak = samples.iter().chain(&block).fold(0.0_f32, |p, x| p.max(x.abs()));
            // The installed barefoot sneak sample peaks below -60 dBFS after routing.
            assert!(peak > 1e-6, "{material}/{shoe}/{gait} peak={peak}");
            studio.stop(id, true);
            studio.release(id);
            studio.mix(&mut block);
        }
        // The parent Footsteps event owns the spatializer. Reuse the same
        // random sequence so both placements select the very same waveform.
        let seed = studio.rng;
        let mut energy = Vec::new();
        for distance in [0.0, 64.0] {
            studio.rng = seed;
            let id = studio.create_instance(footsteps).unwrap();
            for (name, value) in [("FootstepMaterial", 2.0), ("ShoeType", 3.0), ("CharacterMovementSpeed", 3.0)] {
                studio.set_parameter_by_name(id, name, value);
            }
            studio.set_position(id, [0.0, 0.0, distance]);
            studio.start(id);
            let mut samples = vec![0.0; 24000 * 2];
            studio.mix(&mut samples);
            energy.push(samples.iter().map(|s| s * s).sum::<f32>());
            studio.stop(id, true);
            studio.release(id);
        }
        assert!(energy[0] > 0.0 && energy[1] < energy[0] * 0.01, "{energy:?}");

    }

    #[test]
    #[ignore = "requires installed FMOD banks in PZ_GAME_DIR"]
    fn nested_placement_starts_at_the_same_sample_across_callback_boundaries() {
        use crate::bank::{Placement, Timeline};
        let game = std::path::PathBuf::from(std::env::var_os("PZ_GAME_DIR").unwrap());
        let mut studio = Studio::new(SetupHeaders::from_game_dir(&game).unwrap());
        for bank in crate::startup_bank_paths(&game) {
            studio.load_bank(&bank).unwrap();
        }
        let smash = studio.event_by_path("event:/Object/Window/Smash").unwrap();
        let (bank, event) = studio.find_event(&smash).unwrap();
        let mut parent = event.clone();
        let parent_id = Guid([0xa1; 16]);
        let timeline = Guid([0xa2; 16]);
        let placement = Guid([0xa3; 16]);
        parent.id = parent_id;
        parent.timeline = timeline;
        parent.instruments.clear();
        let model = &mut studio.banks[bank].model;
        let mut instrument = model.instruments.values().next().unwrap().clone();
        instrument.id = placement;
        instrument.kind = InstrumentKind::Event { event: smash, raw: Vec::new() };
        instrument.base.volume_db = 0.0;
        instrument.base.probability = 100.0;
        instrument.base.delay_min = 0.5;
        instrument.base.delay_max = 0.5;
        assert!(model.instruments.insert(placement, instrument).is_none());
        assert!(model.events.insert(parent_id, parent).is_none());
        assert!(model.timelines.insert(timeline, Timeline {
            id: timeline,
            instruments: vec![Placement { instrument: placement, start: 77, length: 24000 }],
            instruments_2: vec![], sustain: vec![], markers: vec![], tempos: vec![],
        }).is_none());

        // 13 frames before the parent, 77 to the placement and 24 of
        // instrument delay put the child's first frame at sample frame 114.
        for sizes in [[64, 64, 256], [114, 1, 269], [121, 128, 135]] {
            let owner = studio.create_instance(parent_id).unwrap();
            studio.start(owner);
            studio.instances.get_mut(&owner).unwrap().start_delay = 13;
            let mut elapsed: usize = 0;
            for frames in sizes {
                let mut out = vec![0.0; frames * 2];
                studio.mix(&mut out);
                let silent = (114usize.saturating_sub(elapsed)).min(frames);
                assert!(out[..silent * 2].iter().all(|s| *s == 0.0));
                elapsed += frames;
                assert_eq!(studio.instances[&owner].position, (elapsed - 13) as u64);
                if elapsed > 90 {
                    let child = studio.instances.values().find(|i| i.parent == Some(owner)).unwrap();
                    assert_eq!(child.position, elapsed.saturating_sub(114) as u64);
                }
            }
            let mut samples = vec![0.0; 24000 * 2];
            studio.mix(&mut samples);
            assert!(samples.iter().all(|s| s.is_finite()));
            assert!(samples.iter().any(|s| s.abs() > 0.001));
            studio.stop(owner, true);
            studio.release(owner);
            studio.mix(&mut [0.0; 128]);
            // Separate the mixer bus effect histories of the three playbacks.
            studio.dsps.clear();
        }
    }

    #[test]
    #[ignore = "requires installed FMOD banks in PZ_GAME_DIR"]
    fn released_instances_and_nested_events_end_with_their_owner() {
        let game = std::path::PathBuf::from(std::env::var_os("PZ_GAME_DIR").expect("PZ_GAME_DIR"));
        let mut studio = Studio::new(SetupHeaders::from_game_dir(&game).unwrap());
        for bank in crate::startup_bank_paths(&game) { studio.load_bank(&bank).unwrap(); }
        let smash = studio.event_by_path("event:/Object/Window/Smash").unwrap();
        let nested = studio.banks.iter().flat_map(|bank| bank.model.instruments.values())
            .find_map(|instrument| match &instrument.kind {
                InstrumentKind::Event { event, .. } if *event != smash && instrument.base.probability >= 100.0
                    && studio.find_event(event).is_some() => Some(instrument.id),
                _ => None,
            }).expect("installed nested event instrument");
        let mut block = [0.0; 128];
        let parent = studio.create_instance(smash).unwrap();
        studio.start(parent);
        studio.start_instrument(parent, nested, None, 1024);
        let child = studio.instances.iter().find(|(_, i)| i.parent == Some(parent)).unwrap().0.to_owned();
        assert!(studio.instances[&child].start_delay >= 1024);
        studio.instances.get_mut(&parent).unwrap().timeline_finished = true;
        studio.release(parent);
        studio.mix(&mut block);
        assert_eq!(studio.state(parent), PlaybackState::Playing);
        assert_eq!(studio.state(child), PlaybackState::Playing);
        studio.stop(parent, true);
        studio.mix(&mut block);
        assert!(studio.instances.is_empty());
        let next = studio.create_instance(smash).unwrap();
        studio.start(next);
        studio.stop(parent, true);
        studio.set_volume(child, 0.0);
        assert_eq!(studio.state(next), PlaybackState::Playing);
        studio.stop_all();
        assert_eq!(studio.state(next), PlaybackState::Stopped);
        studio.release(next);
        studio.mix(&mut block);
        assert!(studio.instances.is_empty());
    }
}

/// Events made here, for what the game's music asks of a parameter sheet and
/// a timeline.
#[cfg(test)]
mod music_tests {
    use super::*;
    use crate::bank::{SustainPoint, Tempo, Transition, Bus, BusBody, BusKind, Instrument, InstrumentBase, Marker, Output, Parameter, ParameterRange, ParameterSheet, Placement, Playlist, Timeline, Waveform};

    fn g(n: u32) -> Guid {
        Guid::parse(&format!("{n:08x}-0000-0000-0000-000000000000")).unwrap()
    }

    const STATE: u32 = 1;
    const DANGER: u32 = 2;
    const SHEET: u32 = 3;
    const LINE: u32 = 4;
    const OUT: u32 = 5000;

    fn instrument(id: u32, loops: i32, kind: InstrumentKind, when: &[(u32, f32, f32)]) -> (Guid, Instrument) {
        let conditions = when.iter().map(|&(p, min, max)| ParameterRange::closed(g(p), min, max)).collect();
        let base = InstrumentBase {
            owner: Guid::NULL, volume_db: 0.0, unknown_14: 0.0, loop_count: loops, unknown_1c: 0, unknown_20: 0.0, probability: 100.0,
            delay_min: 0.0, delay_max: 0.0, max_voices: 0, conditions, conditions_known: true, output: None, left_trim: 0, raw: vec![],
        };
        (g(id), Instrument { id: g(id), base, kind })
    }

    fn command(kind: u32, target: Guid, value: f32) -> InstrumentKind {
        let mut raw = vec![0; 16];
        raw.extend(kind.to_le_bytes());
        raw.extend(target.0);
        raw.extend(value.to_le_bytes());
        InstrumentKind::Command { raw }
    }

    fn wave(id: u32, sample: u32, loops: i32, when: &[(u32, f32, f32)]) -> (Guid, Instrument) {
        instrument(id, loops, InstrumentKind::Single { waveform: g(1000 + sample) }, when)
    }

    fn event(id: u32, flags: u32, sheets: &[u32], timeline: u32) -> (Guid, Event) {
        (g(id), Event {
            id: g(id), parent: Guid::NULL, timeline: g(timeline), input_bus: g(OUT), master_bus: g(9000 + id), max_instances: 0,
            unknown_54: 0, unknown_58: 0, unknown_5c: 0, parameter_sheets: sheets.iter().map(|&s| g(s)).collect(), unknown_words: [0; 4],
            flags, tracks: vec![], parameter_ids: vec![], instruments: vec![], min_distance: 0.0, max_distance: 0.0,
        })
    }

    /// A studio whose samples hold 1000, 2000, ... (100, 200, ... times 10),
    /// each `frames` long.
    fn studio(name: &str, frames: usize, model: BankModel) -> Studio {
        let mut studio = Studio::new(SetupHeaders::default());
        let samples: Vec<(i16, usize)> = (1..=4).map(|n| (n * 1000, frames)).collect();
        let mut model = model;
        let output = Output { target: Guid::NULL, speaker_mode: 0, unknown: 0 };
        model.buses.insert(g(OUT), (BusKind::Group, Bus { id: g(OUT), output, body: BusBody::default() }));
        for n in 0..4 { model.waveforms.insert(g(1000 + n), Waveform { id: g(1000 + n), subsound: n, flags: 0 }); }
        for (id, name) in [(STATE, "MusicState"), (DANGER, "Danger")] {
            model.parameters.insert(g(id), Parameter {
                id: g(id), flags: Parameter::GLOBAL, kind: 0, name: name.into(), minimum: 0.0, maximum: 10.0, default: 0.0, unknown: 0.0, labels: vec![],
            });
        }
        studio.banks.push(LoadedBank { file: crate::samples::tests::steady_bank(name, &samples), model });
        studio
    }

    /// The level of the last frame of so many blocks, in the samples' units.
    fn level(studio: &mut Studio, id: InstanceId, blocks: usize) -> f32 {
        let _ = id;
        let mut block = vec![0.0; 2048];
        for _ in 0..blocks {
            block.fill(0.0);
            studio.mix(&mut block);
        }
        (block[2046] * 32768.0).round()
    }

    #[test]
    fn the_music_follows_the_state_of_the_game() {
        let mut model = BankModel::default();
        model.events.extend([event(10, 2, &[SHEET], LINE), event(11, 2, &[], 5)]);
        model.instruments.extend([
            // The menu: a list that goes on. Loading: one that does. The game: an event of its own.
            instrument(20, -1, InstrumentKind::Multi { playlist: Playlist { mode: 0, unknown: 0, entries: vec![(g(30), 1.0)] } }, &[(STATE, 0.0, 0.0)]),
            wave(21, 1, -1, &[(STATE, 1.0, 1.0)]),
            instrument(22, 0, InstrumentKind::Event { event: g(11), raw: vec![] }, &[(STATE, 2.0, 2.0), (DANGER, 0.0, 5.0)]),
            wave(30, 0, 0, &[]),
            wave(31, 2, -1, &[]),
        ]);
        model.parameter_sheets.insert(g(SHEET), ParameterSheet { id: g(SHEET), parameter: g(STATE), instruments: vec![g(20), g(21), g(22)], unknown: 0 });
        model.timelines.insert(g(5), Timeline {
            id: g(5), instruments: vec![Placement { instrument: g(31), start: 0, length: 1 << 30 }], instruments_2: vec![], sustain: vec![], markers: vec![], tempos: vec![],
        });
        let mut s = studio("state", 3000, model);
        let id = s.create_instance(g(10)).unwrap();
        s.start(id);
        let menu = level(&mut s, id, 2);
        assert_eq!(menu, 1000.0);
        // Longer than the sample: the list went on.
        assert_eq!(level(&mut s, id, 20), menu);
        assert_eq!(s.state(id), PlaybackState::Playing);
        s.set_global_parameter("MusicState", 1.0);
        // The old one leaves, the new one stays alone.
        assert_eq!(level(&mut s, id, 6), 2.0 * menu);
        s.set_global_parameter("MusicState", 2.0);
        assert_eq!(level(&mut s, id, 6), 3.0 * menu);
        // Both conditions of the last one must hold.
        s.set_global_parameter("Danger", 8.0);
        assert_eq!(level(&mut s, id, 6), 0.0);
        s.set_global_parameter("Danger", 0.0);
        assert_eq!(level(&mut s, id, 6), 3.0 * menu);
        // Not where one entry ends: the next starts with the block after.
        s.set_global_parameter("MusicState", 0.0);
        assert_eq!(level(&mut s, id, 5), menu);
        s.stop(id, false);
        assert_eq!((s.state(id), level(&mut s, id, 6)), (PlaybackState::Stopped, 0.0));
    }

    /// As the game's own `Music/Main` is: it does not persist, its flags say.
    #[test]
    fn music_that_does_not_persist_follows_the_game_while_it_plays() {
        let mut model = BankModel::default();
        model.events.extend([event(10, 0, &[SHEET], LINE), event(11, 0, &[], 5), event(12, 0, &[], 6), event(13, 0, &[8], 7)]);
        let nested = |id: u32, of: u32, when: &[(u32, f32, f32)]| instrument(id, 0, InstrumentKind::Event { event: g(of), raw: vec![] }, when);
        model.instruments.extend([
            nested(20, 11, &[(STATE, 0.0, 0.0)]), nested(21, 12, &[(STATE, 1.0, 1.0)]), nested(22, 13, &[(STATE, 2.0, 3.0)]),
            wave(31, 0, -1, &[]), wave(32, 1, -1, &[]), wave(33, 3, -1, &[(STATE, 2.0, 2.0)]),
        ]);
        // The sheet of the third names what waits on its timeline.
        for (sheet, names) in [(SHEET, vec![g(20), g(21), g(22)]), (8, vec![g(33)])] {
            model.parameter_sheets.insert(g(sheet), ParameterSheet { id: g(sheet), parameter: g(STATE), instruments: names, unknown: 0 });
        }
        let line = |id: u32, n: u32, start: u32| Timeline {
            id: g(id), instruments: vec![Placement { instrument: g(n), start, length: 1 << 30 }], instruments_2: vec![], sustain: vec![], markers: vec![], tempos: vec![],
        };
        model.timelines.extend([(g(5), line(5, 31, 0)), (g(6), line(6, 32, 0)), (g(7), line(7, 33, 40960))]);
        let mut s = studio("steady", 3000, model);
        let id = s.create_instance(g(10)).unwrap();
        s.start(id);
        let menu = level(&mut s, id, 20);
        assert_eq!(menu, 1000.0);
        s.set_global_parameter("MusicState", 1.0);
        assert_eq!(level(&mut s, id, 10), 2.0 * menu);
        s.set_global_parameter("MusicState", 2.0);
        // Not before its timeline gets there.
        assert_eq!(level(&mut s, id, 12), 0.0);
        assert_eq!(level(&mut s, id, 40), 4.0 * menu);
        s.set_global_parameter("MusicState", 0.0);
        assert_eq!(level(&mut s, id, 10), menu);
        // With nothing for its state it ends, for the game to start it again.
        s.set_global_parameter("MusicState", 7.0);
        level(&mut s, id, 10);
        assert_eq!(s.state(id), PlaybackState::Stopped);
    }

    /// The timer of a song of the game: silences, and then a command.
    #[test]
    fn silences_of_a_list_take_their_time() {
        for (length, seconds) in [(0.5f32, true), (500.0, false)] {
            let mut model = BankModel::default();
            model.events.extend([event(10, 0, &[], LINE)]);
            model.events.get_mut(&g(10)).unwrap().instruments = vec![g(20)];
            let silence = |id: u32| {
                let mut raw = vec![0; 16];
                raw.extend(length.to_le_bytes());
                instrument(id, 0, InstrumentKind::Silence { raw }, &[])
            };
            let list = Playlist { mode: 0, unknown: 0, entries: vec![(g(21), 1.0), (g(22), 1.0), (g(23), 1.0)] };
            model.instruments.extend([instrument(20, 2, InstrumentKind::Multi { playlist: list }, &[]), silence(21), silence(22),
                instrument(23, 0, command(1, g(DANGER), 1.0), &[]), wave(24, 0, -1, &[])]);
            model.timelines.insert(g(LINE), Timeline {
                id: g(LINE), instruments: vec![Placement { instrument: g(24), start: 0, length: 1 << 30 }], instruments_2: vec![], sustain: vec![], markers: vec![], tempos: vec![],
            });
            let mut s = studio(&format!("silence{seconds}"), 3000, model);
            let id = s.create_instance(g(10)).unwrap();
            s.start(id);
            assert_eq!(s.silences_in_seconds(), seconds);
            let mut blocks = 0;
            while s.global_params.get(&g(DANGER)).is_none() && blocks < 200 {
                level(&mut s, id, 1);
                blocks += 1;
            }
            // A second in all, to the block.
            assert!((47..=51).contains(&blocks), "{blocks}");
        }
    }

    #[test]
    fn a_change_of_music_does_not_click() {
        let mut model = BankModel::default();
        model.events.extend([event(10, 2, &[SHEET], LINE)]);
        model.instruments.extend([wave(20, 3, -1, &[(STATE, 0.0, 0.0)])]);
        model.parameter_sheets.insert(g(SHEET), ParameterSheet { id: g(SHEET), parameter: g(STATE), instruments: vec![g(20)], unknown: 0 });
        let mut s = studio("click", 3000, model);
        let id = s.create_instance(g(10)).unwrap();
        s.start(id);
        let top = level(&mut s, id, 2) / 32768.0;
        assert!(top > 0.1);
        s.set_global_parameter("MusicState", 1.0);
        let mut heard = vec![0.0; 8192];
        s.mix(&mut heard);
        let steps = heard.chunks_exact(2).map(|f| f[0]).collect::<Vec<_>>();
        assert!(steps.windows(2).all(|w| (w[1] - w[0]).abs() < top / 1000.0 + 1e-6));
        assert_eq!(*steps.last().unwrap(), 0.0);
    }

    #[test]
    fn layers_of_a_timeline_sound_only_when_they_should_and_its_region_repeats() {
        let mut model = BankModel::default();
        model.events.extend([event(10, 0, &[], LINE)]);
        model.instruments.extend([wave(20, 0, -1, &[]), wave(21, 1, -1, &[(DANGER, 5.0, 10.0)]), wave(22, 3, -1, &[])]);
        let at = |n: u32, start: u32, length: u32| Placement { instrument: g(n), start, length };
        model.timelines.insert(g(LINE), Timeline {
            id: g(LINE), instruments: vec![at(22, 0, 4096), at(20, 4096, 8192), at(21, 4096, 8192)], instruments_2: vec![], sustain: vec![],
            markers: vec![Marker { id: g(50), position: 4096, name: String::new(), length: 8192 }], tempos: vec![],
        });
        let mut s = studio("region", 3000, model);
        let id = s.create_instance(g(10)).unwrap();
        s.start(id);
        let intro = level(&mut s, id, 2);
        let calm = level(&mut s, id, 6);
        assert_eq!((calm, intro), (1000.0, 4000.0));
        // Long past the end of the region.
        assert_eq!(level(&mut s, id, 53), calm);
        assert_eq!(s.state(id), PlaybackState::Playing);
        s.set_global_parameter("Danger", 7.0);
        assert_eq!(level(&mut s, id, 6), 3.0 * calm);
        s.set_global_parameter("Danger", 0.0);
        assert_eq!(level(&mut s, id, 6), calm);
    }

    #[test]
    fn an_owner_waits_for_the_nested_events_on_their_way_out() {
        let mut model = BankModel::default();
        model.events.extend([event(10, 0, &[], LINE), event(11, 0, &[], 5)]);
        model.instruments.extend([instrument(20, 0, InstrumentKind::Event { event: g(11), raw: vec![] }, &[]), wave(21, 3, -1, &[])]);
        let at = |n: u32| vec![Placement { instrument: g(n), start: 0, length: 1 << 20 }];
        for (line, n) in [(LINE, 20), (5, 21)] {
            model.timelines.insert(g(line), Timeline { id: g(line), instruments: at(n), instruments_2: vec![], sustain: vec![], markers: vec![], tempos: vec![] });
        }
        let mut s = studio("owner", 3000, model);
        let id = s.create_instance(g(10)).unwrap();
        s.start(id);
        s.release(id);
        let mut block = vec![0.0; 128];
        for _ in 0..4 { s.mix(&mut block); }
        assert_eq!(s.instances.len(), 2);
        s.stop(id, false);
        assert_eq!(s.state(id), PlaybackState::Stopped);
        let mut loudest = 0f32;
        for _ in 0..4 {
            block.fill(0.0);
            s.mix(&mut block);
            loudest = block.iter().fold(loudest, |a, b| a.max(b.abs()));
        }
        // It dies away inside its owner instead of being cut, and then both go.
        assert!(loudest > 0.01);
        for _ in 0..2000 { s.mix(&mut block); }
        assert!(s.instances.is_empty());
    }

    /// Which entry each playlist plays, by its mode.
    #[test]
    fn playlists_go_in_order_or_play_all_before_any_again() {
        let mut model = BankModel::default();
        model.events.extend([event(10, 0, &[], LINE)]);
        let mut s = studio("lists", 100, model);
        let id = s.create_instance(g(10)).unwrap();
        let list = |mode: u32, weight: f32| Playlist { mode, unknown: 0, entries: (0..5).map(|k| (g(100 + k), weight)).collect() };
        for mode in [0, 3, 4] {
            let got: Vec<_> = (0..7).map(|_| s.next_entry(id, g(mode), &list(mode, 20.0)).unwrap()).collect();
            assert_eq!(got, [0, 1, 2, 3, 4, 0, 1]);
        }
        for weight in [20.0, 0.0, f32::NAN] {
            s.played.clear();
            for _ in 0..20 {
                let mut got: Vec<_> = (0..5).map(|_| s.next_entry(id, g(2), &list(2, weight)).unwrap()).collect();
                got.sort_unstable();
                assert_eq!(got, [0, 1, 2, 3, 4]);
            }
            assert!((0..50).all(|_| s.next_entry(id, g(1), &list(1, weight)).is_some_and(|k| k < 5)));
        }
        assert_eq!(s.next_entry(id, g(7), &Playlist { mode: 2, unknown: 0, entries: vec![] }), None);
    }

    /// What the game's own music does: a song that says when it ends, a
    /// stretch that goes round until then, and what comes after.
    #[test]
    fn a_song_plays_whole_and_what_follows_waits_for_it() {
        const OVER: u32 = 7;
        let mut model = BankModel::default();
        // The song is an event: its sound, and at its end a command.
        model.events.extend([event(10, 0, &[], LINE), event(11, 0, &[], 5)]);
        model.instruments.extend([
            instrument(20, 0, InstrumentKind::Event { event: g(11), raw: vec![] }, &[]), wave(21, 1, 0, &[]), wave(22, 3, 0, &[]),
            instrument(23, 0, command(1, g(OVER), 1.0), &[]), instrument(24, 0, command(1, g(OVER), 0.0), &[]),
        ]);
        let at = |n: u32, start: u32, length: u32| Placement { instrument: g(n), start, length };
        // The stretch is shorter than the song.
        model.timelines.insert(g(LINE), Timeline {
            id: g(LINE), instruments: vec![at(24, 0, 1), at(20, 2000, 6000), at(22, 8000, 1000)], instruments_2: vec![], sustain: vec![],
            markers: vec![Marker { id: g(50), position: 2000, name: String::new(), length: 6000 }], tempos: vec![],
        });
        model.timelines.insert(g(5), Timeline { id: g(5), instruments: vec![at(21, 0, 1000), at(23, 20000, 1)], instruments_2: vec![], sustain: vec![], markers: vec![], tempos: vec![] });
        model.transitions.insert(g(LINE), vec![(Transition {
            id: g(60), destination: g(50), start: 8000, end: 8000, conditions: vec![ParameterRange::closed(g(OVER), 0.0, 0.5)], conditions_known: true, quantization: (0, 1), chance: 100.0,
        }, 2000)]);
        model.parameters.insert(g(OVER), Parameter { id: g(OVER), flags: Parameter::GLOBAL, kind: 0, name: "Over".into(), minimum: 0.0, maximum: 1.0, default: 0.0, unknown: 0.0, labels: vec![] });
        let mut s = studio("song", 20000, model);
        let id = s.create_instance(g(10)).unwrap();
        s.start(id);
        let mut heard = Vec::new();
        for _ in 0..90 {
            let mut block = vec![0.0; 1024];
            s.mix(&mut block);
            heard.extend(block.chunks_exact(2).map(|f| (f[0] * 32768.0).round() as i32));
        }
        let first = heard.iter().position(|&v| v != 0).unwrap();
        let song = heard[first..].iter().take_while(|&&v| v == 2000).count();
        // Whole, once, though its place went round twice meanwhile; and then what follows.
        assert!((2000..2600).contains(&first) && song == 20000, "{first} {song}");
        assert_eq!(heard[first + song..].iter().filter(|&&v| v == 2000).count(), 0);
        assert!(heard[first + song..].iter().filter(|&&v| v == 4000).count() == 20000, "{:?}", heard.iter().filter(|&&v| v == 4000).count());
        assert_eq!(s.state(id), PlaybackState::Stopped);
    }

    /// Those locked to the timeline start where it is.
    #[test]
    fn a_locked_layer_joins_in_step_and_a_sustain_point_waits() {
        let mut model = BankModel::default();
        model.events.extend([event(10, 0, &[], LINE)]);
        model.instruments.extend([wave(20, 0, 0, &[(DANGER, 5.0, 10.0)])]);
        model.timelines.insert(g(LINE), Timeline {
            id: g(LINE), instruments: vec![], instruments_2: vec![Placement { instrument: g(20), start: 0, length: 20000 }],
            sustain: vec![SustainPoint { position: 19000, conditions: vec![], conditions_known: true }], markers: vec![], tempos: vec![],
        });
        let mut s = studio("locked", 20000, model);
        let id = s.create_instance(g(10)).unwrap();
        s.start(id);
        assert_eq!(level(&mut s, id, 10), 0.0);
        s.set_global_parameter("Danger", 6.0);
        assert_eq!(level(&mut s, id, 1), 1000.0);
        assert_eq!(s.instances[&id].voices[0].pos, 11 * 1024);
        level(&mut s, id, 30);
        assert_eq!((s.instances[&id].position, s.state(id)), (19000, PlaybackState::Playing));
        s.key_off(id);
        level(&mut s, id, 2);
        assert_eq!(s.state(id), PlaybackState::Stopped);
    }

    /// Whatever the banks hold and the game asks for, in any order.
    #[test]
    fn no_order_of_things_breaks_the_mixer() {
        for seed in 1..=60u64 {
            let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
            let mut below = |n: u32| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                ((state >> 32) as u32) % n.max(1)
            };
            const EVENTS: u32 = 7;
            let mut model = BankModel::default();
            let mut next = 100;
            for e in 0..EVENTS {
                let mut made = Vec::new();
                for _ in 0..1 + below(5) {
                    next += 1;
                    let when: Vec<(u32, f32, f32)> = (0..below(3)).map(|_| {
                        let from = below(6) as f32;
                        ([STATE, DANGER][below(2) as usize], from, from + below(4) as f32)
                    }).collect();
                    let loops = [-1, 0, 0, 2][below(4) as usize];
                    let kind = match below(9) {
                        8 => InstrumentKind::Silence { raw: [vec![0; 16], (below(30) as f32 / 1000.0).to_le_bytes().to_vec()].concat() },
                        6 | 7 => command(below(5), [g(STATE), g(DANGER), g(11 + e + below(EVENTS)), g(9999)][below(4) as usize], below(12) as f32),
                        0 => InstrumentKind::Single { waveform: g(1000 + below(5)) },
                        1 => InstrumentKind::Multi { playlist: Playlist { mode: 0, unknown: 0, entries: (0..below(4)).map(|_| (g(100 + below(20)), 1.0)).collect() } },
                        _ => InstrumentKind::Event { event: g(10 + below(EVENTS + 1)), raw: vec![] },
                    };
                    let (id, mut made_one) = instrument(next, loops, kind, &when);
                    made_one.base.delay_max = below(40) as f32;
                    made_one.base.left_trim = below(1200);
                    made_one.base.probability = [100.0, 60.0][below(2) as usize];
                    model.instruments.insert(id, made_one);
                    made.push(next);
                }
                let mut place = |n: usize| (0..n).map(|k| Placement { instrument: g(made[k % made.len()]), start: below(4000), length: below(6000) }).collect::<Vec<_>>();
                let (instruments, instruments_2) = (place(made.len()), place(2));
                let when = |n: u32| (0..n).map(|_| ParameterRange::closed(g(STATE), 1.0, 5.0)).collect::<Vec<_>>();
                let sustain = (0..below(3)).map(|_| SustainPoint { position: below(5000), conditions: when(below(2)), conditions_known: true }).collect();
                let tempos = (0..below(2)).map(|_| Tempo { position: below(900), signature: (4, 4), beats_per_minute: 60.0 + below(2000) as f32 }).collect();
                for _ in 0..below(4) {
                    let start = below(5000);
                    let end = start + below(3) * 1000;
                    let one = Transition { id: g(1), destination: g(2), start, end, conditions: when(below(2)), conditions_known: true, quantization: (below(4), below(3)), chance: [100.0, 50.0][below(2) as usize] };
                    if seed % 2 == 0 { model.transitions.entry(g(600 + e)).or_default().push((one, below(6000))); }
                }
                let markers = (0..below(3)).map(|k| Marker { id: g(8000 + e * 8 + k), position: below(5000), name: String::new(), length: below(3) * 3000 }).collect();
                model.timelines.insert(g(600 + e), Timeline { id: g(600 + e), instruments, instruments_2, sustain, markers, tempos });
                model.parameter_sheets.insert(g(700 + e), ParameterSheet { id: g(700 + e), parameter: g([STATE, DANGER][below(2) as usize]), instruments: made.iter().map(|&n| g(n)).collect(), unknown: 0 });
                let (id, mut one) = event(10 + e, below(4), &[700 + e], 600 + e);
                one.instruments = made.iter().take(below(3) as usize).map(|&n| g(n)).collect();
                model.events.insert(id, one);
            }
            let mut s = studio(&format!("fuzz{seed}"), 900, model);
            let mut mine: Vec<InstanceId> = Vec::new();
            let mut block = vec![0.0; 256];
            for _ in 0..500 {
                let one = mine.get(below(mine.len() as u32) as usize).copied();
                match (below(9), one) {
                    (0 | 1, _) if mine.len() < 12 => mine.extend(s.create_instance(g(10 + below(EVENTS))).inspect(|&id| s.start(id))),
                    (2, Some(id)) => s.stop(id, below(2) == 0),
                    (3, Some(id)) => {
                        s.release(id);
                        mine.retain(|&m| m != id);
                    }
                    (4, _) => { s.set_global_parameter(["MusicState", "Danger"][below(2) as usize], below(8) as f32); }
                    (5, Some(id)) => s.start(id),
                    (6, _) => s.set_bus_paused(g(OUT), below(3) == 0),
                    (7, Some(id)) if below(3) == 0 => s.key_off(id),
                    (7, _) if below(12) == 0 => s.stop_all(),
                    (8, _) if below(12) == 0 => {
                        s.recover();
                        assert!(s.instances.values().all(|i| i.parent.is_none()));
                    }
                    _ => {}
                }
                for _ in 0..below(6) {
                    block.fill(0.0);
                    s.mix(&mut block);
                    assert!(block.iter().all(|v| v.is_finite()));
                }
                assert!(s.instances.values().all(|i| i.parent.is_none_or(|p| s.instances.contains_key(&p))), "seed {seed}");
            }
            // Released and stopped, nothing is left behind.
            s.set_bus_paused(g(OUT), false);
            s.stop_all();
            for id in mine { s.release(id); }
            for _ in 0..40 { s.mix(&mut block); }
            assert!(s.instances.is_empty(), "seed {seed}: {} left", s.instances.len());
        }
    }

    /// A street full of sounds, in banks as large as the game's.
    fn crowd(sounds: u32) -> Studio {
        use crate::bank::{effect_type, CurvePoint, Curve, Effect, ParamValue, Property};
        let mut model = BankModel::default();
        let bus = |id: u32, to: u32, effects: &[u32]| {
            let output = Output { target: g(to), speaker_mode: 0, unknown: 0 };
            (g(id), (BusKind::Group, Bus { id: g(id), output, body: BusBody { effects: effects.iter().map(|&e| g(e)).collect(), ..Default::default() } }))
        };
        let effect = |id: u32, kind: u32, params: Vec<f32>| {
            (g(id), Effect { id: g(id), kind, params: params.into_iter().map(ParamValue::Float).collect(), bypass: false })
        };
        // What is not played but is looked through.
        for n in 0..16_000u32 {
            let id = 0x100_0000 + n * 0x9E37;
            model.instruments.extend([wave(id, 0, 0, &[])]);
            if n % 2 == 0 { model.buses.extend([bus(id, 1, &[])]); model.effects.extend([effect(id, effect_type::FADER, vec![0.0])]); }
            if n % 3 == 0 { model.events.extend([event(id, 0, &[], 1)]); }
        }
        model.curves.insert(g(700), Curve { id: g(700), controller: g(701), points: vec![
            CurvePoint { x: 0.0, y: -10.0, shape: 0.0, flags: 0 }, CurvePoint { x: 10.0, y: 0.0, shape: 0.0, flags: 0 }] });
        model.sheet_controllers.insert(g(SHEET), vec![g(701)]);
        model.parameter_sheets.insert(g(SHEET), ParameterSheet { id: g(SHEET), parameter: g(DANGER), instruments: vec![], unknown: 0 });
        let line = |id: u32, instruments: &[u32]| (g(id), Timeline {
            id: g(id), instruments: instruments.iter().map(|&n| Placement { instrument: g(n), start: 0, length: 1 << 30 }).collect(),
            instruments_2: vec![], sustain: vec![], markers: vec![], tempos: vec![],
        });
        let bands = [[1.0, 4000.0, 0.7, 0.0], [7.0, 200.0, 0.7, 3.0], [8.0, 3000.0, 0.7, -4.0], [9.0, 1000.0, 1.0, 2.0], [1.0, 9000.0, 0.7, 0.0]];
        // Each sound: four events in one, of which one is heard and two have
        // ended.
        for k in 0..sounds {
            let id = |n: u32| 0x40_0000 + k * 0x100 + n;
            for part in 0..5 {
                let e = id(part * 0x10);
                let master = 9000 + e;
                let (_, mut made) = event(e, 0, &[SHEET], e + 1);
                (made.min_distance, made.max_distance) = (1.0, 40.0);
                model.events.insert(g(e), made);
                model.buses.extend([bus(master, 0, &[e + 5, e + 6]), bus(e + 2, master, &[e + 3, e + 4]), bus(e + 7, master, &[e + 8])]);
                model.effects.extend([
                    effect(e + 3, effect_type::MULTIBAND_EQ, bands.concat()), effect(e + 4, effect_type::FADER, vec![-3.0]),
                    effect(e + 5, if part == 0 { effect_type::PAN } else { effect_type::FADER }, vec![0.0]), effect(e + 6, effect_type::FADER, vec![0.0]),
                    effect(e + 8, effect_type::FADER, vec![0.0]),
                ]);
                model.properties.insert(g(e + 4), vec![Property { property: 1000, unknown_a: 0, unknown_b: 0, mapping: Guid::NULL, curves: vec![g(700)], modulators: vec![] }]);
                if part == 0 {
                    let parts: Vec<u32> = (1..5).map(|p| id(0x90 + p)).collect();
                    model.instruments.extend((1..5).map(|p| instrument(id(0x90 + p), 0, InstrumentKind::Event { event: g(id(p * 0x10)), raw: vec![] }, &[])));
                    model.timelines.extend([line(e + 1, &parts)]);
                } else {
                    let (n, mut w) = wave(e + 9, part % 4, if part == 1 { -1 } else { 2 }, &[]);
                    w.base.output = Some(Output { target: g(e + 2), speaker_mode: 0, unknown: 0 });
                    model.instruments.insert(n, w);
                    model.timelines.extend([line(e + 1, &[e + 9])]);
                }
            }
        }
        let mut s = studio("steady", 30_000, model);
        for k in 0..sounds {
            let i = s.create_instance(g(0x40_0000 + k * 0x100)).unwrap();
            s.set_position(i, [k as f32 * 0.5 + 1.0, 2.0, 0.0]);
            s.start(i);
        }
        s
    }

    /// What is not worked on because nobody hears it is not missed.
    #[test]
    fn silence_costs_nothing_and_changes_nothing() {
        let (mut quick, mut thorough) = (crowd(12), crowd(12));
        thorough.thorough = true;
        let (mut a, mut b) = (vec![0.0; 2048], vec![0.0; 2048]);
        let (mut most, mut loudest) = (0f32, 0f32);
        for block in 0..160 {
            // Some walk out of hearing and back.
            let far = if block / 30 % 2 == 1 { 60.0 } else { 0.0 };
            for s in [&mut quick, &mut thorough] {
                let ids: Vec<InstanceId> = s.instances.iter().filter(|(_, i)| i.parent.is_none()).map(|(id, _)| *id).collect();
                for (n, id) in ids.into_iter().enumerate() {
                    s.set_position(id, [n as f32 * 0.5 + 1.0 + if n % 3 == 0 { far } else { 0.0 }, 2.0, 0.0]);
                }
                s.set_global_parameter("Danger", (block / 10 % 10) as f32);
            }
            a.fill(0.0);
            b.fill(0.0);
            quick.mix(&mut a);
            thorough.mix(&mut b);
            for (a, b) in a.iter().zip(&b) { (most, loudest) = (most.max((a - b).abs()), loudest.max(b.abs())); }
        }
        assert!(loudest > 0.01, "{loudest}");
        // Only while one comes back, as its filters find their place again.
        assert!(most < loudest * 0.02, "{most} of {loudest}");
    }

    /// `cargo test --release -p pz-audio crowd_cost -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn crowd_cost() {
        for sounds in [5, 20, 40] {
            let mut s = crowd(sounds);
            let mut block = vec![0.0; 2048];
            let mut mix = |blocks: u32| {
                let at = std::time::Instant::now();
                for _ in 0..blocks { block.fill(0.0); s.mix(&mut block); }
                at.elapsed().as_secs_f64() * 1000.0 / f64::from(blocks)
            };
            let new = mix(100);
            let later = mix(300);
            println!("{sounds} sounds: {new:.3} ms a block, {later:.3} later: {:.1} % of a core", later / (1024.0 / 48.0) * 100.0);
        }
    }
}
