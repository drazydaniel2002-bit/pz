//! A Studio runtime in the shape of `FMOD::Studio::System`: load banks,
//! create event instances, and mix them to interleaved stereo at 48 kHz.
//!
//! It plays timelines, action and parameter sheets and nested instruments,
//! with their automation and modulators, through the buses of the event and
//! the mixer's: effects before and after the volume, sends, sidechains and
//! snapshots. Everything is mixed in mono or stereo, not in 5.1: what the
//! original does to all channels alike comes out the same.

use crate::automation::{self, value_of, Automation, Input, Life};
use crate::dsp::Spread;
use crate::bank::{property, BankModel, BusKind, Event, Instrument, InstrumentKind};
use crate::reader::Guid;
use crate::samples::{Clip, Decoding};
use crate::voice::{Layer, Spare, Voice, CUT, LONG_FADE, MIDDLE};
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
    bus_buffers: HashMap<Guid, Signal>,
    /// Paths of the loaded strings banks.
    strings: crate::strings::StringTable,
    /// Listener position, forward and up vectors.
    listener: [[f32; 3]; 3],
    /// Global parameter values by parameter GUID.
    /// `commands_of_parameters`, once asked for.
    parameter_commands: Option<Option<u32>>,
    /// Where each playlist that all instances share is, and what of the
    /// shuffled ones was played.
    sequence: HashMap<Guid, usize>,
    played: HashMap<Guid, Vec<usize>>,
    global_params: HashMap<Guid, f32>,
    /// Where the global parameters that take their time are now.
    global_now: HashMap<Guid, f32>,
    /// How much some parameters may move in a second, up and down, and those
    /// that change by themselves.
    seeks: HashMap<Guid, (f32, f32)>,
    drifting: Vec<Guid>,
    /// What each controller goes by.
    drivers: HashMap<Guid, Driver>,
    /// The sidechains each effect listens to.
    listeners: HashMap<Guid, Vec<Guid>>,
    /// What each of them carried, and in which block.
    sides: HashMap<Guid, (u64, Vec<f32>)>,
    /// Blocks and frames mixed so far.
    block: u64,
    clock: u64,
    /// What was put together from the banks, once it was needed.
    moves: HashMap<Guid, Arc<Vec<Automation>>>,
    strips: HashMap<Guid, Option<Arc<Strip>>>,
    ranks: HashMap<Guid, u32>,
    /// The mixer's buses at work: some keep an echo of what they heard.
    racks: HashMap<Guid, Rack>,
    /// What the snapshots that play say of each object of the mixer: the
    /// property, its value and how much of it applies.
    snapped: HashMap<Guid, Vec<(u32, f32, f32)>>,
    /// When each event last started, for those that have to wait.
    last_start: HashMap<Guid, u64>,
    spare: Spare,
    spare_block: Vec<f32>,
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
        /// How much of the rest is left out too.
        offset: f32,
        bank: usize,
        subsound: u32,
        layers: Vec<Layer>,
        delay_ms: f32,
        track: Guid,
    },
    Event {
        event: Guid,
        parameters: Vec<Guid>,
        track: Guid,
        layers: Vec<Layer>,
        delay_ms: f32,
    },
}

/// How long a silence (`SLNB`: GUID, f32) lasts, in ms.
fn silence_length(raw: &[u8]) -> Option<f32> {
    let v = f32::from_le_bytes(raw.get(16..20)?.try_into().ok()?);
    (v.is_finite() && v > 0.0).then_some(v)
}

/// What the value a curve is read at comes from.
#[derive(Clone, Copy)]
enum Driver {
    Timeline(Guid),
    Parameter(Guid),
}

/// What happens to the signal on its way through a bus, in order.
enum Stage {
    Volume,
    Effect { effect: crate::bank::Effect, moves: Vec<Automation>, keys: Vec<Guid> },
    Send { to: Guid, level_db: f32, moves: Vec<Automation> },
    Sidechain { id: Guid, gain: f32 },
}

/// A bus with everything it needs to work.
struct Strip {
    bus: Guid,
    output: Guid,
    /// It works in one channel until something spreads it.
    mono: bool,
    volume_db: f32,
    moves: Vec<Automation>,
    /// What turns it up or down with others: its volume in the bank, and
    /// what moves it.
    vcas: Vec<(Guid, f32, Vec<Automation>)>,
    stages: Vec<Stage>,
}

/// The state of a strip at work, stage by stage.
#[derive(Default)]
struct Rack {
    dsps: Vec<Option<Box<dyn crate::dsp::Dsp>>>,
    /// Gain of the volume and the sends: where the last block ended, and
    /// where this one goes.
    gains: Vec<(Option<f32>, f32)>,
    /// Nothing goes on from it, whatever comes in.
    mute: bool,
}

impl Rack {
    fn rest(&mut self, frames: usize) {
        self.dsps.iter_mut().flatten().for_each(|d| d.rest(frames));
        self.gains.iter_mut().for_each(|g| g.0 = Some(g.1));
    }

    fn settled(&self) -> bool {
        self.dsps.iter().flatten().all(|d| d.settled())
    }
}

/// A block of sound in one channel or two.
struct Signal {
    channels: usize,
    data: Vec<f32>,
    /// What it would be in the speakers the original mixes for, and the power
    /// of what was added so far, which says how much each counts.
    spread: Spread,
    energy: f32,
}

impl Signal {
    fn new(channels: usize, frames: usize) -> Signal {
        Signal { channels, data: vec![0.0; channels * frames], spread: Spread::default(), energy: 0.0 }
    }

    fn silent(&self) -> bool {
        self.data.iter().all(|s| *s == 0.0)
    }

    /// Add `from` with a gain that goes from one value to another.
    fn add(&mut self, from: &Signal, (first, last): (f32, f32)) {
        let (channels, from, spread) = (from.channels, &from.data[..], from.spread);
        let frames = (from.len() / channels).max(1);
        if self.channels == 2 {
            // One in the middle has a speaker for itself.
            let new = if channels == 1 { Spread { peak: std::f32::consts::SQRT_2, ..Spread::default() } } else { spread };
            let power = |s: &[f32]| s.chunks(8).map(|c| c.iter().map(|s| s * s).sum::<f32>()).sum::<f32>();
            // Only told apart when there are two kinds.
            if self.energy == 0.0 && new != self.spread { self.energy = power(&self.data).max(1.0e-12); }
            if self.energy > 0.0 {
                let more = power(from) * first.max(last).powi(2);
                let part = more / (self.energy + more);
                self.energy += more;
                let old = self.spread;
                self.spread = Spread {
                    power: old.power + (new.power - old.power) * part,
                    peak: old.peak + (new.peak - old.peak) * part,
                    placed: if part > 0.5 { new.placed } else { old.placed },
                };
            }
        }
        let step = (last - first) / frames as f32;
        let gain = |i: usize| first + step * (i + 1) as f32;
        match (channels, self.channels) {
            (a, b) if a == b && step == 0.0 => self.data.iter_mut().zip(from).for_each(|(o, s)| *o += s * last),
            (a, b) if a == b => for (i, (o, s)) in self.data.chunks_exact_mut(a).zip(from.chunks_exact(a)).enumerate() {
                let g = gain(i);
                o.iter_mut().zip(s).for_each(|(o, s)| *o += s * g);
            },
            (1, _) => for (i, (o, s)) in self.data.as_chunks_mut::<2>().0.iter_mut().zip(from).enumerate() {
                let s = s * gain(i) * MIDDLE;
                *o = [o[0] + s, o[1] + s];
            },
            _ => for (i, (o, s)) in self.data.iter_mut().zip(from.as_chunks::<2>().0).enumerate() {
                *o += (s[0] + s[1]) * MIDDLE * gain(i);
            },
        }
    }
}

/// An instrument that plays while its conditions hold: on a parameter sheet,
/// or on the timeline with conditions of its own.
struct Trigger {
    instrument: Guid,
    conditions: crate::bank::Conditions,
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
    /// What it has been through, for what its buses do with time.
    life: Life,
    /// The instruments of its owner that play it, and itself.
    layers: Vec<Layer>,
    /// How loud its instruments have it now, and how high.
    level: f32,
    semitones: f32,
    /// The level the last block ended with.
    last_gain: Option<f32>,
    /// Frames it still takes to leave once stopped, sounds or not.
    tail: usize,
    /// Its place among those of its event was looked at.
    admitted: bool,
    /// Too many play for it to be heard.
    hushed: bool,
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
    /// Between two places of its timeline.
    crossing: Option<Passage>,
    /// Where its playlists that go in order are.
    sequence: HashMap<Guid, usize>,
    /// Set for nested events: their output joins the parent's track.
    parent: Option<InstanceId>,
    /// World position of the event (FMOD's left-handed axes).
    pub world_position: [f32; 3],
    /// Its own buses at work.
    racks: HashMap<Guid, Rack>,
    /// Those that were told what this block wants of them, and whether
    /// nothing comes out.
    tuned: Vec<(Guid, bool)>,
    /// Local parameter values by parameter GUID, and where those that take
    /// their time are now.
    params: HashMap<Guid, f32>,
    params_now: HashMap<Guid, f32>,
    /// The ones it shares with its owner.
    inherits: Vec<Guid>,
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

/// A transition being taken that lasts: its timeline already stands where it
/// goes, and starts to run when `wait` is over.
struct Passage {
    how: std::sync::Arc<crate::bank::Crossing>,
    /// Frames since it began.
    age: u64,
    /// The starts of the place it leaves, and whether they were let go. Those
    /// that are locked to the timeline end there.
    leaving: Vec<(u32, bool)>,
    let_go: bool,
    /// The last start before it.
    before: u32,
}

impl Passage {
    fn wait(&self) -> u64 {
        u64::from(self.how.length - self.how.lead_in).saturating_sub(self.age)
    }

    fn curve(curves: &[(Guid, crate::bank::Curve)], track: &Guid, age: u64) -> f32 {
        let at = age.clamp(1, u64::from(u32::MAX)) as u32;
        curves.iter().find(|c| c.0 == *track).map_or(1.0, |c| c.1.eval_frame(at))
    }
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

/// What a parameter on its way from `now` to `to` is worth. One of whole
/// numbers keeps the last one it reached: nothing is ever half way between
/// two of them (two layers of the music, for one, at once).
fn step_of(p: &crate::bank::Parameter, now: f32, to: f32) -> f32 {
    if p.flags & crate::bank::Parameter::DISCRETE == 0 { return now; }
    const NEAR: f32 = 1.0e-3;
    let (now, to) = (if now == to { to.floor() } else { now }, to.floor());
    if now > to { (now - NEAR).ceil() } else { (now + NEAR).floor() }
}

fn whole_of(p: &crate::bank::Parameter, v: f32) -> f32 {
    if p.flags & crate::bank::Parameter::DISCRETE == 0 { v } else { v.floor() }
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
            sequence: HashMap::new(),
            played: HashMap::new(),
            global_params: HashMap::new(),
            global_now: HashMap::new(),
            seeks: HashMap::new(),
            drifting: Vec::new(),
            drivers: HashMap::new(),
            listeners: HashMap::new(),
            sides: HashMap::new(),
            block: 0,
            clock: 0,
            moves: HashMap::new(),
            strips: HashMap::new(),
            ranks: HashMap::new(),
            racks: HashMap::new(),
            snapped: HashMap::new(),
            last_start: HashMap::new(),
            spare: Spare::default(),
            spare_block: Vec::new(),
            channels: Default::default(),
            strings: crate::strings::StringTable::default(),
        }
    }

    /// `Studio::System::getEvent(path)` (case-insensitive).
    pub fn event_by_path(&self, path: &str) -> Option<Guid> {
        // As the original, also by its id.
        if path.starts_with('{') {
            return self.banks.iter().flat_map(|b| b.model.events.keys()).find(|g| g.to_string().eq_ignore_ascii_case(path)).copied();
        }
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
    /// playing takes the time its envelopes say.
    pub fn stop(&mut self, id: InstanceId, immediate: bool) {
        self.stop_within(id, immediate, 0);
    }

    /// The same, inside something that takes `around` frames to leave.
    fn stop_within(&mut self, id: InstanceId, immediate: bool, around: usize) {
        let Some(event) = self.instances.get(&id).map(|i| i.event) else { return };
        let own = if immediate { 0 } else { self.way_out(&event).max(around) };
        let i = self.instances.get_mut(&id).unwrap();
        let playing = i.state != PlaybackState::Stopped;
        i.state = PlaybackState::Stopped;
        i.triggers.clear();
        i.repeats.clear();
        i.rests.clear();
        let own = if playing { i.layers.iter().map(Layer::way_out).max().unwrap_or(0).max(own) } else { own };
        i.life.release();
        i.layers.iter_mut().for_each(|l| l.life.release());
        for v in &mut i.voices { if immediate { v.leave(CUT) } else { v.release(own) } }
        i.voices.retain(|v| !v.finished());
        i.tail = if immediate { 0 } else if playing { own } else { i.tail };
        // Children are allocated after their parents.
        let children: Vec<InstanceId> = self.instances.range(id + 1..).filter(|(_, c)| c.parent == Some(id)).map(|(&k, _)| k).collect();
        for child in children {
            if immediate || self.instances[&child].state != PlaybackState::Stopped { self.stop_within(child, immediate, own); }
        }
    }

    /// Frames the buses of an event take to leave.
    fn way_out(&mut self, event: &Guid) -> usize {
        let Some((_, e)) = self.find_event(event) else { return 0 };
        let buses: Vec<Guid> = std::iter::once(e.master_bus).chain(e.tracks.iter().copied()).collect();
        buses.iter().filter_map(|b| self.strip(b)).map(|strip| {
            let effects = strip.stages.iter().map(|s| match s {
                Stage::Effect { effect, moves, .. } if effect.kind == crate::bank::effect_type::FADER => automation::way_out(moves),
                _ => 0,
            });
            effects.max().unwrap_or(0).max(automation::way_out(&strip.moves))
        }).max().unwrap_or(0)
    }

    /// The core master channel group owns Studio events and loose channels.
    pub fn stop_all(&mut self) {
        let all: Vec<InstanceId> = self.instances.iter().filter(|(_, i)| i.parent.is_none()).map(|(&k, _)| k).collect();
        for id in all { self.stop(id, true); }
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
            _ if p.flags & crate::bank::Parameter::GLOBAL != 0 => self.global_value(p),
            _ => {
                // One shared with the owner is the owner's.
                let mut i = &self.instances[&id];
                while let Some(owner) = i.parent.filter(|_| i.inherits.contains(&p.id)) { i = &self.instances[&owner]; }
                let to = *i.params.get(&p.id).unwrap_or(&p.default);
                step_of(p, *i.params_now.get(&p.id).unwrap_or(&to), to)
            }
        };
        v.clamp(p.minimum, p.maximum)
    }

    fn global_value(&self, p: &crate::bank::Parameter) -> f32 {
        let to = *self.global_params.get(&p.id).unwrap_or(&p.default);
        step_of(p, *self.global_now.get(&p.id).unwrap_or(&to), to)
    }

    /// What a curve that a controller drives is read at, for an instance.
    fn input_of(&self, id: InstanceId, e: &Event, rel: [f32; 3], controller: &Guid) -> Option<Input> {
        match self.drivers.get(controller)? {
            Driver::Timeline(t) => (*t == e.timeline).then(|| Input::Frame(self.instances[&id].position.min(u64::from(u32::MAX)) as u32)),
            Driver::Parameter(p) => Some(Input::Value(self.parameter_value(id, self.find_parameter(p)?, e, rel))),
        }
    }

    /// The same for the mixer, where only the global parameters count.
    fn global_input(&self, controller: &Guid) -> Option<Input> {
        let Driver::Parameter(p) = self.drivers.get(controller)? else { return None };
        let p = self.find_parameter(p)?;
        (p.flags & crate::bank::Parameter::GLOBAL != 0).then(|| Input::Value(self.global_value(p)))
    }

    /// What moves an instrument, a bus or an effect.
    fn moves(&mut self, target: &Guid) -> Arc<Vec<Automation>> {
        if let Some(m) = self.moves.get(target) { return m.clone(); }
        let models: Vec<&BankModel> = self.banks.iter().map(|b| &b.model).collect();
        let found = Arc::new(Automation::all_of(target, &models));
        self.moves.insert(*target, found.clone());
        found
    }

    /// A bus put together with its effects, its sends and what moves them.
    fn strip(&mut self, bus: &Guid) -> Option<Arc<Strip>> {
        if let Some(s) = self.strips.get(bus) { return s.clone(); }
        let models: Vec<&BankModel> = self.banks.iter().map(|b| &b.model).collect();
        let made = models.iter().find_map(|m| m.buses.get(bus)).map(|(_, b)| {
            let mut stages = Vec::new();
            let stage = |g: &Guid| -> Option<Stage> {
                if let Some(x) = models.iter().find_map(|m| m.effects.get(g)) {
                    if x.bypass { return None; }
                    let keys = self.listeners.get(g).cloned().unwrap_or_default();
                    return Some(Stage::Effect { effect: x.clone(), moves: Automation::all_of(g, &models), keys });
                }
                if let Some(x) = models.iter().find_map(|m| m.sends.get(g)) {
                    return (!x.bypass).then(|| Stage::Send { to: x.return_bus, level_db: x.level_db, moves: Automation::all_of(g, &models) });
                }
                let x = models.iter().find_map(|m| m.sidechains.get(g))?;
                (!x.bypass).then(|| Stage::Sidechain { id: x.id, gain: db_to_gain(x.level_db) })
            };
            stages.extend(b.body.effects.iter().filter_map(&stage));
            stages.push(Stage::Volume);
            stages.extend(b.body.effects_2.iter().filter_map(&stage));
            let (mut vcas, mut next) = (Vec::new(), b.body.vcas.clone());
            while let Some(g) = next.pop() {
                if vcas.len() > 32 { break; }
                let known = models.iter().find_map(|m| m.vcas.get(&g));
                vcas.push((g, known.map_or(0.0, |v| v.volume_db), Automation::all_of(&g, &models)));
                next.extend(known.into_iter().flat_map(|v| v.vcas.iter().copied()));
            }
            Arc::new(Strip {
                bus: b.id, output: b.output.target, mono: b.body.speaker_mode == 2, volume_db: b.body.volume_db,
                moves: Automation::all_of(bus, &models), vcas, stages,
            })
        });
        self.strips.insert(*bus, made.clone());
        made
    }

    /// Looks up what goes by what, once the banks have changed.
    fn wire(&mut self) {
        self.drivers.clear();
        self.listeners.clear();
        self.seeks.clear();
        self.moves.clear();
        self.strips.clear();
        self.ranks.clear();
        let models: Vec<&BankModel> = self.banks.iter().map(|b| &b.model).collect();
        for m in &models {
            for (t, controllers) in &m.timeline_controllers {
                self.drivers.extend(controllers.iter().map(|c| (*c, Driver::Timeline(*t))));
            }
            for (sheet, controllers) in &m.sheet_controllers {
                let Some(p) = m.parameter_sheets.get(sheet).map(|s| s.parameter) else { continue };
                self.drivers.extend(controllers.iter().map(|c| (*c, Driver::Parameter(p))));
            }
            for s in m.sidechains.values().filter(|s| !s.bypass) {
                for effect in &s.targets { self.listeners.entry(*effect).or_default().push(s.id); }
            }
            for p in m.parameters.values() {
                let Some((up, down)) = Automation::all_of(&p.id, &models).iter().find_map(Automation::seek) else { continue };
                let whole = p.maximum - p.minimum;
                self.seeks.insert(p.id, (up * whole, down * whole));
            }
        }
        self.drifting = models.iter().flat_map(|m| m.parameters.values()).filter(|p| p.velocity != 0.0 && p.velocity.is_finite()).map(|p| p.id).collect();
    }

    /// Time passes for the parameters that take theirs to change.
    fn advance_parameters(&mut self, frames: usize) {
        use crate::bank::Parameter;
        let dt = frames as f32 / SAMPLE_RATE as f32;
        let toward = |now: f32, to: f32, (up, down): (f32, f32)| {
            let speed = if to > now { up } else { down };
            if speed <= 0.0 { to } else { now + (to - now).clamp(-speed * dt, speed * dt) }
        };
        let drifting: Vec<Parameter> = self.drifting.iter().filter_map(|g| self.find_parameter(g)).cloned().collect();
        for p in &drifting {
            let on = |v: f32| (v + p.velocity * dt).clamp(p.minimum, p.maximum);
            if p.flags & Parameter::GLOBAL != 0 {
                let v = self.global_params.entry(p.id).or_insert(p.default);
                *v = on(*v);
                continue;
            }
            for i in self.instances.values_mut().filter(|i| i.state == PlaybackState::Playing) {
                let bank = &self.banks[i.bank].model;
                let sheets = &bank.events[&i.event].parameter_sheets;
                if !i.params.contains_key(&p.id) && !sheets.iter().any(|s| bank.parameter_sheets.get(s).is_some_and(|s| s.parameter == p.id)) { continue; }
                let v = i.params.entry(p.id).or_insert(p.default);
                *v = on(*v);
            }
        }
        for (g, speed) in &self.seeks {
            let Some(p) = self.banks.iter().find_map(|b| b.model.parameters.get(g)).filter(|p| p.flags & Parameter::GLOBAL != 0) else { continue };
            let to = whole_of(p, self.global_params.get(g).copied().unwrap_or(p.default));
            let now = self.global_now.entry(*g).or_insert(p.default);
            *now = toward(*now, to, *speed);
        }
        for i in self.instances.values_mut().filter(|i| i.state == PlaybackState::Playing) {
            for (g, to) in &i.params {
                let Some(speed) = self.seeks.get(g) else { continue };
                let to = &self.banks.iter().find_map(|b| b.model.parameters.get(g)).map_or(*to, |p| whole_of(p, *to));
                // What it is told before it starts holds from the start.
                let now = i.params_now.entry(*g).or_insert(*to);
                *now = if i.started { toward(*now, *to, *speed) } else { *to };
            }
        }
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
        self.wire();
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
    fn controlled_gain(&self, strip: &Strip) -> f32 {
        if self.muted_buses.contains(&strip.bus) { return 0.0; }
        let life = Life::default();
        strip.vcas.iter().map(|(id, db, moves)| {
            let own = db_to_gain(value_of(moves, property::VOLUME, *db, &life, |c| self.global_input(c)));
            own * self.vca_volumes.get(id).copied().unwrap_or(1.0)
        }).product()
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
        let own = self.moves(&event);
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
            life: Life::default(),
            layers: vec![Layer { moves: own, volume_db: 0.0, pitch: 0.0, life: Life::default() }],
            level: 1.0,
            semitones: 0.0,
            last_gain: None,
            tail: 0,
            admitted: false,
            hushed: false,
            peak: 0.0,
            gain: 1.0,
            triggered: vec![false; n],
            placed: vec![None; n],
            foreseen: vec![false; n],
            keys: 0,
            passed: None,
            sustaining: false,
            crossing: None,
            sequence: HashMap::new(),
            parent: None,
            world_position: [0.0; 3],
            racks: HashMap::new(),
            tuned: Vec::new(),
            params: HashMap::new(),
            params_now: HashMap::new(),
            inherits: Vec::new(),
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
        let seed = self.seed();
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
        i.crossing = None;
        i.repeats.clear();
        i.rests.clear();
        i.last_gain = None;
        i.life = Life::new(seed);
        i.layers.iter_mut().for_each(|l| l.life = Life::new(seed));
        (i.tail, i.admitted, i.hushed) = (0, false, false);
        i.params_now.clear();
        i.racks.clear();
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

    /// What the numbers drawn at a start come from.
    fn seed(&mut self) -> u64 {
        // xorshift64*: deterministic, good enough for playlist choices.
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        self.rng.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn random(&mut self) -> f32 {
        (self.seed() >> 40) as f32 / (1u64 << 24) as f32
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

    /// Resolve an instrument to the voices it starts, within `layers` others.
    #[allow(clippy::too_many_arguments)]
    fn instrument_voices(
        &mut self,
        of: InstanceId,
        id: &Guid,
        layers: &[Layer],
        track: Guid,
        parent_delay_ms: f32,
        skip: usize,
        out: &mut Vec<Start>,
    ) {
        if layers.len() > 8 {
            return;
        }
        let Some((bank, inst)) = self.find_instrument(id) else {
            return;
        };
        let inst = inst.clone();
        let life = Life { seed: self.seed(), age: skip as u64, released: None };
        let moves = self.moves(id);
        let now = |studio: &Studio, which: u32, base: f32| {
            if moves.is_empty() { return base; }
            let event = &studio.banks[studio.instances[&of].bank].model.events[&studio.instances[&of].event];
            let rel = studio.relative_of(of);
            value_of(&moves, which, base, &life, |c| studio.input_of(of, event, rel, c))
        };
        let probability = now(self, property::PROBABILITY, inst.base.probability);
        if probability < 100.0 && self.random() * 100.0 >= probability {
            return;
        }
        let offset = now(self, property::START_OFFSET, inst.base.start_offset);
        let silence = match &inst.kind {
            InstrumentKind::Silence { raw } => now(self, property::SILENCE, silence_length(raw).unwrap_or(0.0)),
            _ => 0.0,
        };
        let mut layers = layers.to_vec();
        layers.push(Layer { moves: moves.clone(), volume_db: inst.base.volume_db, pitch: inst.base.pitch, life });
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
                        offset,
                        bank,
                        subsound: w.subsound,
                        layers,
                        delay_ms,
                        track,
                    });
                }
            }
            InstrumentKind::Multi { playlist } | InstrumentKind::Scatterer { playlist, .. } => {
                if let Some(k) = self.next_entry(of, *id, playlist) {
                    self.instrument_voices(of, &playlist.entries[k].0, &layers, track, delay_ms, skip, out);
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
                out.push(Start::Event { event: *event, parameters, track, layers, delay_ms });
            }
            InstrumentKind::Command { raw } => out.extend(crate::bank::Command::parse(raw).ok().map(Start::Command)),
            InstrumentKind::Silence { .. } if silence > 0.0 => {
                out.push(Start::Silence(((delay_ms + silence).clamp(0.0, 3.6e6) * SAMPLE_RATE as f32 / 1000.0) as usize));
            }
            InstrumentKind::Silence { .. } => {}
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
        self.instrument_voices(inst, &id, &[], Guid::NULL, 0.0, skip, &mut v);
        let delay_frames = |ms: f32| block_offset.saturating_add((ms.max(0.0) * SAMPLE_RATE as f32 / 1000.0) as usize);
        for start in v {
            match start {
                Start::Command(command) => self.obey(inst, command),
                Start::Silence(frames) => self.instances.get_mut(&inst).unwrap().rests.push((serial, frames)),
                Start::Wave { loop_count, trim, offset, bank, subsound, layers, delay_ms, track } => {
                    if let Some(clip) = self.clip(bank, subsound) {
                        // One that could not be decoded has nothing to play.
                        if clip.frames == 0 || clip.audio().is_some_and(<[i16]>::is_empty) { continue; }
                        let (loop_start, loop_end) = clip.loop_points.unwrap_or((0, clip.frames));
                        let trim = if trim < clip.frames { trim } else { 0 };
                        let trim = trim + ((clip.frames - trim) as f32 * (offset * 0.01).clamp(0.0, 0.999)) as usize;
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
                        self.instances.get_mut(&inst).unwrap().voices.push(
                            Voice::new(clip, stream, track, from, loop_count, serial, layers, delay, remaining));
                    }
                }
                Start::Event { event, parameters, track, mut layers, delay_ms } => {
                    let mut ancestor = Some(inst);
                    while let Some(i) = ancestor {
                        if self.instances[&i].event == event { break; }
                        ancestor = self.instances[&i].parent;
                    }
                    if ancestor.is_some() { continue; }
                    let Some(child) = self.create_instance(event) else {
                        continue;
                    };
                    let seed = self.seed();
                    let c = self.instances.get_mut(&child).unwrap();
                    c.life = Life::new(seed);
                    c.layers.iter_mut().for_each(|l| l.life = c.life);
                    // The last is always its own.
                    layers.append(&mut c.layers);
                    c.layers = layers;
                    c.inherits = parameters;
                    c.parent = Some(inst);
                    c.parent_track = track;
                    c.parent_serial = serial;
                    c.released = true;
                    c.start_delay = delay_frames(delay_ms);
                    c.state = PlaybackState::Playing;
                    self.heard.entry(event).or_default();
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
            if v.layers.iter().any(|l| l.way_out() > 0) { v.release(0); }
            else if v.stream.is_some() { v.leave(LONG_FADE); }
            else { v.loops_left = 0; }
        }
        // A snapshot has no end of its own.
        for child in self.children(id, Some(serial)) {
            if self.is_snapshot(child) { self.stop(child, false); }
        }
    }

    /// The events nested in one that still play, all or those of one start.
    fn children(&self, id: InstanceId, serial: Option<u32>) -> Vec<InstanceId> {
        self.instances.range(id + 1..)
            .filter(|(_, c)| c.parent == Some(id) && serial.is_none_or(|s| c.parent_serial == s) && c.state != PlaybackState::Stopped)
            .map(|(&k, _)| k).collect()
    }

    fn is_snapshot(&self, id: InstanceId) -> bool {
        let i = &self.instances[&id];
        let model = &self.banks[i.bank].model;
        model.snapshots.contains_key(&model.events[&i.event].parent)
    }

    /// Where the event a (nested) one belongs to is, for the listener.
    fn relative_of(&self, id: InstanceId) -> [f32; 3] {
        let mut root = id;
        while let Some(parent) = self.instances[&root].parent { root = parent; }
        self.relative(self.instances[&root].world_position)
    }

    fn hold(&self, id: InstanceId, event: &Event, conditions: &crate::bank::Conditions, relative: [f32; 3]) -> bool {
        conditions.hold(|c| self.find_parameter(&c.parameter).is_none_or(|p| c.contains(self.parameter_value(id, p, event, relative))))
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
                // One with conditions on several parameters is on the sheet of each.
                if found.iter().any(|t: &Trigger| t.instrument == key) { continue; }
                let Some((_, instrument)) = self.find_instrument(&key) else { continue };
                let conditions = &instrument.base.conditions;
                if !conditions.ranges().any(|c| c.parameter == sheet.parameter) { continue; }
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
        for v in i.voices.iter_mut().filter(|v| v.serial == serial) { v.release(0); }
        i.voices.retain(|v| !v.finished());
        for child in self.children(id, Some(serial)) { self.stop(child, false); }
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

    /// Runs what comes into an event's tracks through them and its master
    /// bus. What comes out, if anything does.
    fn run_event_buses(&mut self, id: InstanceId, e: &Event, mut bufs: HashMap<Guid, Signal>, frames: usize) -> Option<Signal> {
        // The deepest first; each once, however many tracks there are.
        let mut pending: Vec<(usize, Guid)> = bufs.keys().filter(|g| **g != e.master_bus).map(|g| (self.depth(g), *g)).collect();
        while let Some(k) = (0..pending.len()).max_by_key(|&k| pending[k]) {
            let (_, g) = pending.swap_remove(k);
            let Some(mut buf) = bufs.remove(&g) else { continue };
            let target = match self.strip(&g) {
                Some(strip) if strip.output != Guid::NULL => {
                    self.run_event_strip(id, &strip, &mut buf);
                    strip.output
                }
                _ => e.master_bus,
            };
            if target != e.master_bus && !bufs.contains_key(&target) { pending.push((self.depth(&target), target)); }
            let mono = self.strip(&target).is_some_and(|s| s.mono);
            bufs.entry(target).or_insert_with(|| Signal::new(if mono { 1 } else { 2 }, frames)).add(&buf, (1.0, 1.0));
            if pending.len() > 512 { break; }
        }
        let mut buf = bufs.remove(&e.master_bus)?;
        if let Some(strip) = self.strip(&e.master_bus) { self.run_event_strip(id, &strip, &mut buf); }
        Some(buf)
    }

    fn run_event_strip(&mut self, id: InstanceId, strip: &Strip, buf: &mut Signal) {
        let Some(mut rack) = self.instances.get_mut(&id).and_then(|i| i.racks.remove(&strip.bus)) else { return };
        self.run_strip(strip, &mut rack, buf);
        self.instances.get_mut(&id).unwrap().racks.insert(strip.bus, rack);
    }

    /// A block through a bus: its effects, its volume and its sends in order.
    fn run_strip(&mut self, strip: &Strip, rack: &mut Rack, buf: &mut Signal) {
        let frames = buf.data.len() / buf.channels;
        let silent = buf.silent();
        // What nobody hears is not worth its work.
        if !self.thorough && (rack.mute || silent) && rack.settled() {
            if !silent { buf.data.fill(0.0); }
            rack.rest(frames);
            return;
        }
        let (block, listened) = (self.block, &mut Vec::new());
        for (k, stage) in strip.stages.iter().enumerate() {
            let mut gains = || {
                let (from, to) = &mut rack.gains[k];
                (from.replace(*to).unwrap_or(*to), *to)
            };
            match stage {
                Stage::Volume => {
                    let (from, to) = gains();
                    crate::dsp::ramp(&mut buf.data, buf.channels, [from; 2], [to; 2]);
                }
                Stage::Effect { keys, .. } => {
                    let Some(d) = &mut rack.dsps[k] else { continue };
                    if d.keyed() {
                        listened.clear();
                        for (at, side) in keys.iter().filter_map(|g| self.sides.get(g)) {
                            if at + 1 < block { continue; }
                            listened.resize(listened.len().max(side.len()), 0.0);
                            listened.iter_mut().zip(side).for_each(|(o, s)| *o += s);
                        }
                        d.set_key(listened);
                    }
                    d.set_input(if buf.channels == 2 { buf.spread } else { Spread::default() });
                    buf.channels = d.process(&mut buf.data, buf.channels);
                    if let Some(spread) = d.spread() { buf.spread = spread; }
                }
                Stage::Send { to, .. } => {
                    let gains = gains();
                    if gains == (0.0, 0.0) { continue; }
                    self.bus_buffers.entry(*to).or_insert_with(|| Signal::new(2, frames)).add(buf, gains);
                }
                Stage::Sidechain { id, gain } => {
                    let side = self.sides.entry(*id).or_default();
                    if buf.silent() { side.0 = 0; continue; }
                    side.0 = block;
                    let mut heard = Signal { data: std::mem::take(&mut side.1), ..Signal::new(2, 0) };
                    heard.data.clear();
                    heard.data.resize(frames * 2, 0.0);
                    let gain = gain * buf.spread.power.sqrt();
                    heard.add(buf, (gain, gain));
                    side.1 = heard.data;
                }
            }
        }
    }

    /// Tells a bus and its effects what this block wants of them.
    fn plan(&self, strip: &Strip, rack: &mut Rack, life: &Life, rel: [f32; 3], range: (f32, f32), input: &dyn Fn(&Guid) -> Option<Input>) {
        if rack.gains.len() != strip.stages.len() {
            rack.gains = vec![(None, 0.0); strip.stages.len()];
            rack.dsps = strip.stages.iter().map(|s| match s {
                Stage::Effect { effect, .. } => crate::dsp::from_effect(effect, SAMPLE_RATE, range),
                _ => None,
            }).collect();
        }
        // Whether something still comes along, and whether any of it went out.
        let (mut alive, mut out) = (true, false);
        for (k, stage) in strip.stages.iter().enumerate() {
            match stage {
                Stage::Volume => {
                    let mut db = value_of(&strip.moves, property::VOLUME, strip.volume_db, life, input);
                    for &(which, value, much) in self.snapped.get(&strip.bus).into_iter().flatten() {
                        if which == property::VOLUME { db += automation::part_of(value, much); }
                    }
                    let gain = db_to_gain(db) * self.controlled_gain(strip);
                    rack.gains[k].1 = gain;
                    alive &= gain != 0.0 || rack.gains[k].0.is_some_and(|g| g != 0.0);
                }
                Stage::Effect { effect, moves, .. } => {
                    let Some(d) = &mut rack.dsps[k] else { continue };
                    for a in moves.iter().filter(|a| a.property >= property::EFFECT_PARAMETER) {
                        let i = (a.property - property::EFFECT_PARAMETER) as usize;
                        let base = effect.params.get(i).map_or(0.0, crate::bank::ParamValue::as_f32);
                        d.set_param(i, a.value(base, life, input));
                    }
                    for &(which, value, much) in self.snapped.get(&effect.id).into_iter().flatten() {
                        let Some(i) = which.checked_sub(property::EFFECT_PARAMETER).map(|i| i as usize) else { continue };
                        let base = effect.params.get(i).map_or(0.0, crate::bank::ParamValue::as_f32);
                        let base = value_of(moves, which, base, life, input);
                        d.set_param(i, base + (value - base) * much);
                    }
                    d.set_position(rel);
                    alive &= !d.mutes();
                }
                Stage::Send { level_db, moves, .. } => {
                    let gain = db_to_gain(value_of(moves, property::VOLUME, *level_db, life, input));
                    rack.gains[k].1 = gain;
                    out |= alive && (gain != 0.0 || rack.gains[k].0.is_some_and(|g| g != 0.0));
                }
                Stage::Sidechain { .. } => out |= alive,
            }
        }
        rack.mute = !(alive || out);
    }

    /// [`Studio::plan`] for one of an instance's buses, once in a block.
    /// Whether nothing comes out of it, whatever goes in.
    fn tune_bus(&mut self, id: InstanceId, e: &Event, bus: &Guid, rel: [f32; 3]) -> bool {
        if let Some(t) = self.instances[&id].tuned.iter().find(|t| t.0 == *bus) { return t.1; }
        let Some(strip) = self.strip(bus) else { return false };
        let i = self.instances.get_mut(&id).unwrap();
        let life = i.life;
        let mut rack = i.racks.remove(bus).unwrap_or_default();
        self.plan(&strip, &mut rack, &life, rel, self.distances(id, e), &|c| self.input_of(id, e, rel, c));
        let mute = rack.mute;
        let i = self.instances.get_mut(&id).unwrap();
        i.racks.insert(*bus, rack);
        i.tuned.push((*bus, mute));
        mute
    }

    /// Whether what goes into a bus of an event is lost on its way out of it.
    fn way_is_mute(&mut self, id: InstanceId, e: &Event, bus: Guid, rel: [f32; 3]) -> bool {
        let (mut at, mut mute) = (bus, false);
        for _ in 0..64 {
            mute |= self.tune_bus(id, e, &at, rel);
            if at == e.master_bus { return mute; }
            at = self.strip(&at).map(|s| s.output).filter(|t| *t != Guid::NULL).unwrap_or(e.master_bus);
        }
        mute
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

    /// Buses a bus goes through at most, by its output or its sends: those
    /// with more are worked first.
    fn rank(&mut self, bus: &Guid, depth: u32) -> u32 {
        if let Some(r) = self.ranks.get(bus) { return *r; }
        if depth > 64 { return 0; }
        let Some(strip) = self.strip(bus) else { return 0 };
        let sends = strip.stages.iter().filter_map(|s| match s { Stage::Send { to, .. } => Some(*to), _ => None });
        let next: Vec<Guid> = sends.chain([strip.output]).filter(|g| *g != Guid::NULL).collect();
        let rank = 1 + next.iter().map(|g| self.rank(g, depth + 1)).max().unwrap_or(0);
        self.ranks.insert(*bus, rank);
        rank
    }

    /// Run the mixer's buses, each after all that go into it. The root's
    /// result goes to `out`.
    fn process_buses(&mut self, out: &mut [f32]) {
        let frames = out.len() / 2;
        let mut waiting: std::collections::BTreeSet<(u32, Guid)> = Default::default();
        let unsettled = self.racks.iter().filter(|(_, r)| !r.settled()).map(|(g, _)| *g);
        for g in self.bus_buffers.keys().copied().chain(unsettled).collect::<Vec<_>>() { waiting.insert((self.rank(&g, 0), g)); }
        while let Some((_, g)) = waiting.pop_last() {
            let mut buf = self.bus_buffers.remove(&g).unwrap_or_else(|| Signal::new(2, frames));
            let Some(strip) = self.strip(&g) else { continue };
            let mut rack = self.racks.remove(&g).unwrap_or_default();
            let life = Life { seed: 1, age: self.clock, released: None };
            self.plan(&strip, &mut rack, &life, [0.0; 3], (1.0, 20.0), &|c| self.global_input(c));
            let root = strip.output == Guid::NULL;
            self.run_strip(&strip, &mut rack, &mut buf);
            self.racks.insert(g, rack);
            for s in &strip.stages {
                let Stage::Send { to, .. } = s else { continue };
                if self.bus_buffers.contains_key(to) { waiting.insert((self.rank(to, 0), *to)); }
            }
            if root {
                let volume = self.channels.master_volume.unwrap_or(1.0);
                let mut whole = Signal { data: std::mem::take(&mut self.spare_block), ..Signal::new(2, 0) };
                whole.data.clear();
                whole.data.resize(out.len(), 0.0);
                whole.add(&buf, (volume, volume));
                out.iter_mut().zip(&whole.data).for_each(|(o, s)| *o += s);
                self.spare_block = whole.data;
            } else if !buf.silent() {
                let to = strip.output;
                self.bus_buffers.entry(to).or_insert_with(|| Signal::new(2, frames)).add(&buf, (1.0, 1.0));
                waiting.insert((self.rank(&to, 0), to));
            }
        }
        self.bus_buffers.clear();
    }

    /// The jump the timeline takes within `frames` of `pos`: from where, and
    /// to where.
    fn next_jump(&mut self, id: InstanceId, event: &Event, pos: u64, frames: u64, relative: [f32; 3]) -> Option<(u64, u64, Option<Guid>)> {
        let bank = self.instances[&id].bank;
        let model = &self.banks[bank].model;
        let t = model.timelines.get(&event.timeline)?;
        let last = pos + frames;
        let mut found: Option<(u64, u64, f32, Option<Guid>)> = None;
        if self.banks.iter().any(|b| !b.model.transitions.is_empty()) {
            for (tr, to) in model.transitions.get(&event.timeline)? {
                // The point it starts from was already looked at.
                let from = u64::from(tr.start).max(if pos == 0 { 0 } else { pos + 1 });
                let at = on_the_beat(t, from, tr.quantization);
                if at > u64::from(tr.end) || at > last || found.is_some_and(|f| f.0 <= at) { continue; }
                if self.hold(id, event, &tr.conditions, relative) { found = Some((at, u64::from(*to), tr.chance, Some(tr.id))); }
            }
        } else {
            // Without them, the regions go round. The innermost of those that end here.
            found = t.markers.iter().filter(|m| m.length >= SAMPLE_RATE / 20)
                .map(|m| (u64::from(m.position) + u64::from(m.length), u64::from(m.position), 100.0, None))
                .filter(|r| (pos + 1..=last).contains(&r.0)).max_by_key(|r| r.1);
        }
        let (at, to, chance, how) = found?;
        (chance >= 100.0 || self.random() * 100.0 < chance).then_some((at, to, how))
    }

    /// Moves the timeline from one point to another. What plays on its own
    /// goes on if its place holds both.
    fn jump(&mut self, id: InstanceId, event: &Event, from: u64, to: u64, how: Option<Guid>) {
        let bank = self.instances[&id].bank;
        let how = how.and_then(|h| self.banks[bank].model.crossings.get(&h)).cloned();
        let mut leaving = Vec::new();
        let Some(t) = self.banks[bank].model.timelines.get(&event.timeline) else { return };
        let free = t.instruments.len();
        let places: Vec<(u64, u64)> = t.instruments.iter().chain(&t.instruments_2)
            .map(|p| (u64::from(p.start), u64::from(p.start) + u64::from(p.length))).collect();
        for (k, (start, end)) in places.into_iter().enumerate() {
            let within = |x: u64| (start..end).contains(&x);
            let i = &self.instances[&id];
            if k < free && i.triggered[k] && within(from.saturating_sub(1)) && within(to) { continue; }
            match i.placed[k] {
                Some(serial) if how.is_some() => leaving.push((serial, k < free)),
                Some(serial) if k < free => self.untrigger(id, serial),
                Some(serial) => self.stop_start(id, serial),
                None => {}
            }
            let i = self.instances.get_mut(&id).unwrap();
            (i.placed[k], i.triggered[k], i.foreseen[k]) = (None, false, false);
        }
        let i = self.instances.get_mut(&id).unwrap();
        i.passed = None;
        if let Some(how) = how { i.crossing = Some(Passage { how, age: i.position - to, leaving, let_go: false, before: i.next_serial }); }
        if let Some(c) = &i.crossing { if c.wait() > 0 { i.position = to; } }
    }

    /// How loud the transition being taken has one start on a track, `ago`
    /// frames ago.
    fn crossing_level(&self, id: InstanceId, serial: u32, track: &Guid, ago: u64) -> f32 {
        let i = &self.instances[&id];
        let Some(c) = &i.crossing else { return 1.0 };
        let track = if *track == Guid::NULL { &self.banks[i.bank].model.events[&i.event].master_bus } else { track };
        let age = c.age.saturating_sub(ago);
        if c.leaving.iter().any(|l| l.0 == serial) { return Passage::curve(&c.how.out, track, age); }
        if serial > c.before && i.placed.contains(&Some(serial)) { return Passage::curve(&c.how.into, track, age); }
        1.0
    }

    /// Goes on with the transition being taken: what the place it left was
    /// playing comes to its end when its time is over.
    fn cross(&mut self, id: InstanceId) {
        let Some(mut c) = self.instances.get_mut(&id).unwrap().crossing.take() else { return };
        let over = c.age >= u64::from(c.how.length);
        if !c.let_go && c.age >= u64::from(c.how.lead_out) {
            c.let_go = true;
            for &(serial, free) in &c.leaving {
                if free { self.untrigger(id, serial); } else { self.stop_start(id, serial); }
            }
        }
        if !over { self.instances.get_mut(&id).unwrap().crossing = Some(c); return; }
        // What faded away does not come back.
        let i = &self.instances[&id];
        let master = self.banks[i.bank].model.events[&i.event].master_bus;
        let quiet = |track: &Guid| Passage::curve(&c.how.out, if *track == Guid::NULL { &master } else { track }, u64::from(c.how.length)) <= 0.001;
        for &(serial, _) in &c.leaving {
            let children: Vec<InstanceId> = self.children(id, Some(serial)).into_iter().filter(|k| quiet(&self.instances[k].parent_track)).collect();
            for k in children { self.stop(k, true); }
            self.instances.get_mut(&id).unwrap().voices.retain(|v| v.serial != serial || !quiet(&v.track));
        }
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
            if i.released && i.state == PlaybackState::Stopped && i.voices.is_empty() && i.tail == 0 && i.racks.values().all(Rack::settled) && !owners.contains(&id) {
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
            i.racks.clear();
            i.tail = 0;
        }
        self.instances.retain(|_, i| i.parent.is_none() && !i.released);
        self.bus_buffers.clear();
        self.racks.clear();
        self.sides.clear();
        self.channels.stop_all();
    }

    /// Whether an event that starts now may play: some have to wait after
    /// each time, and of most only a few play at once.
    fn admit(&mut self, id: InstanceId) -> bool {
        let i = &self.instances[&id];
        let event = i.event;
        let e = &self.banks[i.bank].model.events[&event];
        let (most, stealing, cooldown) = (e.max_instances as usize, e.stealing, e.cooldown);
        if cooldown > 0.0 {
            let wait = (cooldown.min(3600.0) * SAMPLE_RATE as f32) as u64;
            if self.last_start.get(&event).is_some_and(|last| self.clock - last < wait) { return false; }
            self.last_start.insert(event, self.clock);
        }
        let others = || self.instances.iter().filter(|(k, i)| **k != id && i.event == event && i.admitted && i.state == PlaybackState::Playing);
        if most == 0 || most > 4096 || others().count() < most { return true; }
        let away = |id: InstanceId| self.relative_of(id).iter().map(|v| v * v).sum::<f32>();
        let gives_way = match stealing {
            0 => return false,
            1 => return true,
            3 => others().min_by(|a, b| (a.1.peak * a.1.gain).total_cmp(&(b.1.peak * b.1.gain))).map(|(k, _)| *k),
            4 => {
                let Some((k, far)) = others().map(|(k, _)| (*k, away(*k))).max_by(|a, b| a.1.total_cmp(&b.1)) else { return true };
                if away(id) >= far { return false; }
                Some(k)
            }
            _ => others().max_by_key(|(_, i)| i.life.age).map(|(k, _)| *k),
        };
        if let Some(k) = gives_way { self.stop(k, false); }
        true
    }

    /// Of the events that go on unheard when too many play, those that are.
    fn hush(&mut self) {
        let mut crowds: HashMap<Guid, Vec<(f32, InstanceId)>> = HashMap::new();
        for (&id, i) in self.instances.iter().filter(|(_, i)| i.state == PlaybackState::Playing) {
            let e = &self.banks[i.bank].model.events[&i.event];
            if e.stealing != 1 || e.max_instances > 4096 { continue; }
            crowds.entry(i.event).or_default().push((self.relative_of(id).iter().map(|v| v * v).sum(), id));
        }
        for (event, mut all) in crowds {
            let most = self.find_event(&event).map_or(0, |(_, e)| e.max_instances as usize);
            all.sort_by(|a, b| a.0.total_cmp(&b.0));
            for (k, (_, id)) in all.into_iter().enumerate() { self.instances.get_mut(&id).unwrap().hushed = k >= most.max(1); }
        }
    }

    /// Mix `frames` frames of stereo into `out` (interleaved, added).
    pub fn mix(&mut self, out: &mut [f32]) {
        let frames = out.len() / 2;
        if frames == 0 { return; }
        self.block += 1;
        self.advance_parameters(frames);
        self.hush();
        let held = self.held_instances();
        self.instances.values_mut().for_each(|i| i.tuned.clear());
        let mut tracks: BTreeMap<InstanceId, HashMap<Guid, Signal>> = BTreeMap::new();
        let mut unheard = HashSet::new();
        let mut cursor = 0;
        while let Some((&id, instance)) = self.instances.range(cursor..).next() {
            cursor = id + 1;
            if instance.state != PlaybackState::Playing {
                // Stopped: only its way out is left.
                self.play_voices(id, frames, &mut tracks, &mut unheard);
                let i = self.instances.get_mut(&id).unwrap();
                i.tail = i.tail.saturating_sub(frames);
                continue;
            }
            if held.contains(&id) { continue; }
            if instance.start_delay >= frames {
                self.instances.get_mut(&id).unwrap().start_delay -= frames;
                continue;
            }
            if !instance.admitted {
                self.instances.get_mut(&id).unwrap().admitted = true;
                if !self.admit(id) {
                    self.instances.get_mut(&id).unwrap().state = PlaybackState::Stopped;
                    continue;
                }
            }
            if self.instances[&id].timeline_finished {
                self.play_voices(id, frames, &mut tracks, &mut unheard);
            } else {
                self.play_timeline(id, frames, &mut tracks, &mut unheard);
            }
        }
        self.look_at_snapshots();

        // Child instances have higher IDs. Mix them first, into the track
        // that owns the event instrument. This lets the parent's spatializer,
        // automation and volume act on its own voices and its children together.
        while let Some((id, bufs)) = tracks.pop_last() {
            let i = &self.instances[&id];
            let event = self.banks[i.bank].model.events[&i.event].clone();
            let (parent, target) = (i.parent, i.parent_track);
            let Some(buf) = self.run_event_buses(id, &event, bufs, frames) else { continue };
            let i = self.instances.get_mut(&id).unwrap();
            let to = i.level;
            let from = i.last_gain.replace(to).unwrap_or(to);
            let peak = buf.data.iter().fold(0f32, |m, s| m.max(s.abs())) * to;
            i.peak = i.peak.max(peak);
            let dst = if let Some(owner) = parent {
                let e = &self.banks[self.instances[&owner].bank].model.events[&self.instances[&owner].event];
                let track = if self.find_bus(&target).is_some() { target } else { e.master_bus };
                let mono = self.strip(&track).is_some_and(|s| s.mono);
                tracks.entry(owner).or_default().entry(track).or_insert_with(|| Signal::new(if mono { 1 } else { 2 }, frames))
            } else {
                let heard = self.heard.entry(event.id).or_default();
                heard.1 = heard.1.max(peak);
                self.bus_buffers.entry(event.input_bus).or_insert_with(|| Signal::new(2, frames))
            };
            dst.add(&buf, (from, to));
        }
        // A parent remains playing until its last nested event finishes.
        let mut playing_parents = HashSet::new();
        let mut over = Vec::new();
        for &id in self.instances.keys().rev() {
            let i = &self.instances[&id];
            if i.state == PlaybackState::Stopped { continue; }
            if i.timeline_finished && !playing_parents.contains(&id) { over.push(id); }
            else if let Some(parent) = i.parent.filter(|_| !self.is_snapshot(id)) { playing_parents.insert(parent); }
        }
        for id in over {
            self.instances.get_mut(&id).unwrap().state = PlaybackState::Stopped;
            for child in self.children(id, None) { self.stop(child, false); }
        }
        self.forget_finished();
        self.process_buses(out);
        self.clock += frames as u64;
        let listener = self.listener;
        self.channels.mix(out, |p| relative_to(listener, p));
        self.channels.reap();
    }

    /// A block of an event that plays: starts what its timeline comes to and
    /// what its parameters ask for, and plays it.
    fn play_timeline(&mut self, id: InstanceId, frames: usize, tracks: &mut BTreeMap<InstanceId, HashMap<Guid, Signal>>, unheard: &mut HashSet<InstanceId>) {
        let leading_silence = std::mem::take(&mut self.instances.get_mut(&id).unwrap().start_delay);
        let active_frames = frames - leading_silence;
        let (bank, event) = {
            let i = &self.instances[&id];
            (i.bank, self.banks[i.bank].model.events[&i.event].clone())
        };
        // Between two places it stands still until the next one comes in.
        let mut waits = 0;
        if let Some(c) = &mut self.instances.get_mut(&id).unwrap().crossing {
            waits = c.wait().min(active_frames as u64) as usize;
            c.age += active_frames as u64;
        }
        let (leading_silence, active_frames) = (leading_silence + waits, active_frames - waits);
        let waiting = waits > 0 && active_frames == 0;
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
            .filter(|_| !waiting)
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
                // One at a time.
                if self.instances[&id].crossing.is_none() { leap = self.next_jump(id, &event, pos, steps, relative); }
            }
            let until = leap.map_or(pos + steps.max(1), |(at, ..)| at);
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
        let now = inst.position + steps;
        inst.position = leap.map_or(now, |(at, to, _)| to + (now - at));
        self.play_voices(id, frames, tracks, unheard);
        let inst = self.instances.get_mut(&id).unwrap();
        for rest in &mut inst.rests { rest.1 = rest.1.saturating_sub(active_frames + waits); }
        inst.rests.retain(|rest| rest.1 > 0);
        self.cross(id);
        if let Some((at, to, how)) = leap { self.jump(id, &event, at, to, how); }
        self.follow_repeats(id);
        let inst = &self.instances[&id];
        let end = self.banks[bank]
            .model
            .timelines
            .get(&event.timeline)
            .map_or(0, |t| t.end() as u64);
        // A persistent parameter event can start another layer after silence.
        let waiting_for_parameter = event.flags & 2 != 0 && inst.triggers.iter().any(|t| !t.once);
        if inst.voices.is_empty() && inst.repeats.is_empty() && inst.rests.is_empty() && inst.position >= end && !waiting_for_parameter && !inst.sustaining && inst.crossing.is_none()
            && !self.is_snapshot(id) {
            // While something nested in it plays, it goes on following its
            // parameters: the music changes with the state of the game.
            let nested = self.children(id, None).into_iter().any(|c| !self.is_snapshot(c));
            self.instances.get_mut(&id).unwrap().timeline_finished = !nested;
        }
    }

    /// Whether what an instance plays gets out of the event it is in, and of
    /// itself: it may be too far, or turned down by the rain that does not
    /// fall.
    fn is_unheard(&mut self, id: InstanceId, e: &Event, rel: [f32; 3], unheard: &HashSet<InstanceId>) -> bool {
        let i = &self.instances[&id];
        let (owner, track, hushed) = (i.parent, i.parent_track, i.hushed);
        let mut lost = hushed;
        if let Some(p) = owner {
            let i = &self.instances[&p];
            let of = self.banks[i.bank].model.events[&i.event].clone();
            lost |= unheard.contains(&p) || self.way_is_mute(p, &of, track, rel);
        }
        self.way_is_mute(id, e, e.master_bus, rel) || lost
    }

    /// How loud an instance is by the instruments that play it, and how high.
    fn level_of(&self, id: InstanceId, e: &Event, rel: [f32; 3], pitch: &[Automation]) -> (f32, f32) {
        let i = &self.instances[&id];
        let (mut gain, mut semitones) = (i.gain, 0.0);
        let owner = i.parent.map(|p| (p, &self.banks[self.instances[&p].bank].model.events[&self.instances[&p].event]));
        if let Some((p, _)) = owner { semitones += self.instances[&p].semitones; }
        let (own, others) = i.layers.split_last().unwrap();
        for l in others {
            let Some((p, of)) = owner else { break };
            let mut input = |c: &Guid| self.input_of(p, of, rel, c);
            gain *= l.level(&mut input);
            semitones += l.semitones(&mut input);
        }
        if let Some((p, _)) = owner { gain *= self.crossing_level(p, i.parent_serial, &i.parent_track, 0); }
        let mut input = |c: &Guid| self.input_of(id, e, rel, c);
        gain *= own.level(&mut input);
        semitones += own.semitones(&mut input) + value_of(pitch, property::PITCH, 0.0, &i.life, &mut input);
        (gain, semitones)
    }

    /// A block of what an instance has started, into its tracks.
    fn play_voices(&mut self, id: InstanceId, frames: usize, tracks: &mut BTreeMap<InstanceId, HashMap<Guid, Signal>>, unheard: &mut HashSet<InstanceId>) {
        let i = self.instances.get_mut(&id).unwrap();
        if i.state != PlaybackState::Playing && i.voices.is_empty() && i.tail == 0 && i.racks.values().all(Rack::settled)
            && !self.instances.range(id + 1..).any(|(_, c)| c.parent == Some(id)) { return; }
        let i = self.instances.get_mut(&id).unwrap();
        i.life.age += frames as u64;
        i.layers.iter_mut().for_each(|l| l.life.age += frames as u64);
        let mut voices = std::mem::take(&mut i.voices);
        let e = self.banks[i.bank].model.events[&i.event].clone();
        let rel = self.relative_of(id);
        let lost = self.is_unheard(id, &e, rel, unheard) && !self.thorough;
        let master = self.strip(&e.master_bus);
        let (level, semitones) = self.level_of(id, &e, rel, master.as_ref().map_or(&[], |m| &m.moves));
        let i = self.instances.get_mut(&id).unwrap();
        (i.level, i.semitones) = (level, semitones);
        if lost {
            unheard.insert(id);
            i.last_gain = Some(level);
            i.racks.values_mut().for_each(|r| r.rest(frames));
            if i.parent.is_none() { self.heard.entry(i.event).or_default(); }
        } else {
            // What an effect of its own still has to say.
            let left: Vec<Guid> = i.racks.iter().filter(|(_, r)| !r.settled()).map(|(g, _)| *g).collect();
            for bus in left {
                let mono = self.strip(&bus).is_some_and(|s| s.mono);
                tracks.entry(id).or_default().entry(bus).or_insert_with(|| Signal::new(if mono { 1 } else { 2 }, frames));
            }
        }
        let mut spare = std::mem::take(&mut self.spare);
        let mut ways: Vec<(Guid, bool, bool)> = Vec::new();
        for v in &mut voices {
            // One locked to the timeline whose place ends goes on while its
            // envelope takes it out.
            if let Some(r) = v.remaining.filter(|r| *r <= frames.saturating_sub(v.delay) && v.dies.is_none()) {
                let out = v.layers.iter().map(Layer::way_out).max().unwrap_or(0);
                if out > 0 {
                    v.layers.iter_mut().for_each(|l| { l.life.released.get_or_insert(l.life.age + r as u64); });
                    (v.remaining, v.dies) = (None, Some(r + out));
                }
            }
            let of = |layers: &[Layer], studio: &Studio| {
                let mut input = |c: &Guid| studio.input_of(id, &e, rel, c);
                layers.iter().map(|l| l.level(&mut input)).product::<f32>()
            };
            if v.gain.is_none() { v.gain = Some(of(&v.layers, self) * self.crossing_level(id, v.serial, &v.track, frames as u64)); }
            v.layers.iter_mut().for_each(|l| l.life.age += frames as u64);
            let gain = of(&v.layers, self) * self.crossing_level(id, v.serial, &v.track, 0);
            let mut input = |c: &Guid| self.input_of(id, &e, rel, c);
            let high = semitones + v.layers.iter().map(|l| l.semitones(&mut input)).sum::<f32>();
            let rate = if high == 0.0 { 1.0 } else { (high.clamp(-48.0, 48.0) / 12.0).exp2() };
            let track = if self.find_bus(&v.track).is_some() { v.track } else { e.master_bus };
            let (_, mute, mono) = match ways.iter().find(|w| w.0 == track) {
                Some(w) => *w,
                None => {
                    let mute = lost || self.way_is_mute(id, &e, track, rel) && !self.thorough;
                    let w = (track, mute, self.strip(&track).is_some_and(|s| s.mono));
                    ways.push(w);
                    w
                }
            };
            if mute || gain == 0.0 && v.gain == Some(0.0) {
                v.skip(frames, rate, &mut spare);
                v.gain = Some(gain);
                continue;
            }
            let channels = if mono { 1 } else { 2 };
            let buf = tracks.entry(id).or_default().entry(track).or_insert_with(|| Signal::new(channels, frames));
            v.play(&mut buf.data, channels, gain, rate, &mut spare);
        }
        self.spare = spare;
        voices.retain(|v| !v.finished());
        let i = self.instances.get_mut(&id).unwrap();
        voices.append(&mut i.voices);
        i.voices = voices;
    }

    /// Takes note of what the snapshots that play ask of the mixer.
    fn look_at_snapshots(&mut self) {
        self.snapped.clear();
        let playing: Vec<InstanceId> = self.instances.iter().filter(|(_, i)| i.state == PlaybackState::Playing && i.started || i.tail > 0).map(|(&k, _)| k).collect();
        for id in playing {
            if !self.is_snapshot(id) { continue; }
            let i = &self.instances[&id];
            let rel = self.relative_of(id);
            let model = &self.banks[i.bank].model;
            let own = &model.events[&i.event];
            let (last, others) = i.layers.split_last().unwrap();
            let mut much = last.intensity(&mut |c: &Guid| self.input_of(id, own, rel, c));
            if let Some(p) = i.parent {
                let of = &self.banks[self.instances[&p].bank].model.events[&self.instances[&p].event];
                for l in others { much *= l.intensity(&mut |c: &Guid| self.input_of(p, of, rel, c)); }
            }
            if much <= 0.0 { continue; }
            for (target, which, value) in &model.snapshots[&own.parent].values {
                self.snapped.entry(*target).or_default().push((*which, *value, much));
            }
        }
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
        let ranges = |c: &crate::bank::Conditions, known: bool| c.0.iter().map(|s| match s {
            crate::bank::Step::Range(r) => r.describe(&name(&r.parameter)),
            step => format!("{step:?}").to_lowercase(),
        }).chain((!known).then(|| "+?".to_string())).collect::<Vec<_>>().join(" ");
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
                line(format!(" {} curves over time", c.len()));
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
            studio.racks.clear();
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
    use crate::bank::{Conditions, SustainPoint, Tempo, Transition, Bus, BusBody, BusKind, Instrument, InstrumentBase, Marker, Output, Parameter, ParameterRange, ParameterSheet, Placement, Playlist, Timeline, Waveform};

    fn g(n: u32) -> Guid {
        Guid::parse(&format!("{n:08x}-0000-0000-0000-000000000000")).unwrap()
    }

    const STATE: u32 = 1;
    const DANGER: u32 = 2;
    const SHEET: u32 = 3;
    const LINE: u32 = 4;
    const OUT: u32 = 5000;

    fn instrument(id: u32, loops: i32, kind: InstrumentKind, when: &[(u32, f32, f32)]) -> (Guid, Instrument) {
        let conditions = when.iter().map(|&(p, min, max)| ParameterRange::closed(g(p), min, max)).collect::<Vec<_>>().into();
        let base = InstrumentBase {
            owner: Guid::NULL, volume_db: 0.0, pitch: 0.0, loop_count: loops, unknown_1c: 0, unknown_20: 0.0, probability: 100.0,
            delay_min: 0.0, delay_max: 0.0, max_voices: 0, conditions, conditions_known: true, output: None, left_trim: 0, start_offset: 0.0, raw: vec![],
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
            unknown_54: 0, unknown_58: 0, unknown_5c: 0, parameter_sheets: sheets.iter().map(|&s| g(s)).collect(), unknown_words: [0; 2], stealing: 0, cooldown: 0.0,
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
                id: g(id), flags: Parameter::GLOBAL, kind: 0, name: name.into(), minimum: 0.0, maximum: 10.0, default: 0.0, velocity: 0.0, labels: vec![],
            });
        }
        studio.banks.push(LoadedBank { file: crate::samples::tests::steady_bank(name, &samples), model });
        studio
    }

    /// The level of the last frame of so many blocks, in the samples' units.
    /// One channel gives each of the two sides half its power.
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
        assert_eq!(menu, 707.0);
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
        assert_eq!(menu, 707.0);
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
        let length = 500.0f32;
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
        let mut s = studio("silence", 3000, model);
        let id = s.create_instance(g(10)).unwrap();
        s.start(id);
        let mut blocks = 0;
        while s.global_params.get(&g(DANGER)).is_none() && blocks < 200 {
            level(&mut s, id, 1);
            blocks += 1;
        }
        // A second in all, to the block.
        assert!((47..=51).contains(&blocks), "{blocks}");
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
        assert!(top > 0.08);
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
        assert_eq!((calm, intro), (707.0, 2828.0));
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
            id: g(60), destination: g(50), start: 8000, end: 8000, conditions: vec![ParameterRange::closed(g(OVER), 0.0, 0.5)].into(), conditions_known: true, quantization: (0, 1), chance: 100.0,
        }, 2000)]);
        model.parameters.insert(g(OVER), Parameter { id: g(OVER), flags: Parameter::GLOBAL, kind: 0, name: "Over".into(), minimum: 0.0, maximum: 1.0, default: 0.0, velocity: 0.0, labels: vec![] });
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
        let song = heard[first..].iter().take_while(|&&v| v == 1414).count();
        // Whole, once, though its place went round twice meanwhile; and then what follows.
        assert!((2000..2600).contains(&first) && song == 20000, "{first} {song}");
        assert_eq!(heard[first + song..].iter().filter(|&&v| v == 1414).count(), 0);
        assert!(heard[first + song..].iter().filter(|&&v| v == 2828).count() == 20000, "{:?}", heard.iter().filter(|&&v| v == 2828).count());
        assert_eq!(s.state(id), PlaybackState::Stopped);
    }

    /// What was playing fades away while what follows is already heard.
    #[test]
    fn a_transition_with_a_length_lets_one_song_into_the_other() {
        let at = |n: u32, start: u32, length: u32| Placement { instrument: g(n), start, length };
        let mut model = BankModel::default();
        model.instruments.extend([wave(20, 0, -1, &[]), wave(21, 1, -1, &[])]);
        model.events.extend([event(10, 0, &[], LINE)]);
        model.timelines.insert(g(LINE), Timeline {
            id: g(LINE), instruments: vec![at(20, 0, 4000), at(21, 8000, 96000)], instruments_2: vec![], sustain: vec![],
            markers: vec![Marker { id: g(50), position: 8000, name: String::new(), length: 0 }], tempos: vec![],
        });
        model.transitions.insert(g(LINE), vec![(Transition {
            id: g(60), destination: g(50), start: 2000, end: 2000, conditions: vec![].into(), conditions_known: true, quantization: (0, 1), chance: 100.0,
        }, 8000)]);
        let curve = |points: &[(u32, f32)]| crate::bank::Curve { id: g(70), controller: g(71),
            points: points.iter().map(|&(x, y)| crate::bank::CurvePoint { x: f32::from_bits(x), y, shape: 0.0, flags: 0 }).collect() };
        let master = model.events[&g(10)].master_bus;
        model.crossings.insert(g(60), std::sync::Arc::new(crate::bank::Crossing { length: 24000, lead_out: 24000, lead_in: 14400,
            out: vec![(master, curve(&[(0, 1.0), (24000, 0.0)]))], into: vec![(master, curve(&[(0, 0.0), (0, 1.0)]))] }));
        let mut s = studio("crossing", 400, model);
        let id = s.create_instance(g(10)).unwrap();
        s.start(id);
        let mut heard = Vec::new();
        for _ in 0..80 {
            let mut block = vec![0.0; 1024];
            s.mix(&mut block);
            heard.extend(block.chunks_exact(2).map(|f| (f[0] * 32768.0).round() as i32));
        }
        // Whole, half way down before the next comes in, both, and the next alone.
        let near = |k: usize, want: f32| assert!((heard[k] as f32 - want).abs() < 60.0, "{k}: {} {want}", heard[k]);
        near(1500, heard[100] as f32);
        let one = heard[1500] as f32;
        near(2000 + 6000, one * 0.75);
        near(2000 + 9000, one * 0.625);
        let two = *heard.last().unwrap() as f32;
        assert!(two > one * 1.5, "{one} {two}");
        near(2000 + 12000, one * 0.5 + two);
        near(2000 + 24000 + 600, two);
        assert_eq!(s.instances[&id].voices.len(), 1);
        assert!(s.instances[&id].crossing.is_none());
    }

    /// Those locked to the timeline start where it is.
    #[test]
    fn a_locked_layer_joins_in_step_and_a_sustain_point_waits() {
        let mut model = BankModel::default();
        model.events.extend([event(10, 0, &[], LINE)]);
        model.instruments.extend([wave(20, 0, 0, &[(DANGER, 5.0, 10.0)])]);
        model.timelines.insert(g(LINE), Timeline {
            id: g(LINE), instruments: vec![], instruments_2: vec![Placement { instrument: g(20), start: 0, length: 20000 }],
            sustain: vec![SustainPoint { position: 19000, conditions: Conditions::default(), conditions_known: true }], markers: vec![], tempos: vec![],
        });
        let mut s = studio("locked", 20000, model);
        let id = s.create_instance(g(10)).unwrap();
        s.start(id);
        assert_eq!(level(&mut s, id, 10), 0.0);
        s.set_global_parameter("Danger", 6.0);
        assert_eq!(level(&mut s, id, 1), 707.0);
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
                let when = |n: u32| (0..n).map(|_| ParameterRange::closed(g(STATE), 1.0, 5.0)).collect::<Vec<_>>().into();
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
                model.properties.insert(g(e + 4), vec![Property { property: 1000, combine: 2, unknown_b: 0, mapping: Guid::NULL, curves: vec![g(700)], modulators: vec![] }]);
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
