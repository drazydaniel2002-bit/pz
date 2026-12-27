//! The Studio object model stored in a bank's `PROJ` list.
//!
//! Every object kind has a list (`LIST EVTS`) of per-object lists
//! (`LIST EVNT`), each holding the object's chunks (`EVTB`, `PRPS`, ...).
//! See `FORMAT.md` for the layouts; fields whose meaning is not yet known
//! keep a descriptive placeholder name.

use crate::reader::{Guid, Reader, Result, Truncated};
use crate::riff::Chunk;
use std::collections::HashMap;

/// The chunks of one object, by id.
#[derive(Default, Debug, Clone)]
pub struct RawObject<'a> {
    pub chunks: Vec<([u8; 4], &'a [u8])>,
}

impl<'a> RawObject<'a> {
    pub fn get(&self, id: &[u8; 4]) -> Option<&'a [u8]> {
        self.chunks.iter().find(|(i, _)| i == id).map(|(_, b)| *b)
    }
}

/// Group the objects of one kind: `LIST <group>` → `LIST <item>` → chunks.
pub fn raw_objects<'a>(file: &'a [u8], proj: &Chunk, group: &[u8; 4]) -> Vec<RawObject<'a>> {
    let Some(list) = proj
        .children
        .iter()
        .find(|c| c.list_type.as_ref() == Some(group))
    else {
        return Vec::new();
    };
    list.children
        .iter()
        .filter(|c| c.list_type.is_some())
        .map(|item| RawObject {
            chunks: item
                .children
                .iter()
                .map(|c| (c.list_type.unwrap_or(c.id), &file[c.body.clone()]))
                .collect(),
        })
        .collect()
}

/// Leaf chunks of a flat list (`LIST WAVS` → `WAV ` chunks).
pub fn raw_leaves<'a>(
    file: &'a [u8],
    proj: &Chunk,
    group: &[u8; 4],
    id: &[u8; 4],
) -> Vec<&'a [u8]> {
    proj.children
        .iter()
        .find(|c| c.list_type.as_ref() == Some(group))
        .map(|l| {
            l.children
                .iter()
                .filter(|c| &c.id == id)
                .map(|c| &file[c.body.clone()])
                .collect()
        })
        .unwrap_or_default()
}

/// Routing embedded in buses and instruments: where the signal goes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Output {
    pub target: Guid,
    pub speaker_mode: u32,
    pub unknown: i32,
}

fn read_output(r: &mut Reader) -> Result<Output> {
    let size = r.u16()? as usize;
    let mut s = Reader::new(r.bytes(size)?);
    Ok(Output {
        target: s.guid()?,
        speaker_mode: s.u32()?,
        unknown: s.i32()?,
    })
}

#[derive(Debug, Clone)]
pub struct Event {
    pub id: Guid,
    /// The snapshot record, for snapshot events.
    pub parent: Guid,
    pub timeline: Guid,
    pub input_bus: Guid,
    pub master_bus: Guid,
    pub max_instances: u32,
    pub unknown_54: u32,
    pub unknown_58: u32,
    pub unknown_5c: u8,
    pub parameter_sheets: Vec<Guid>,
    pub unknown_words: [u32; 2],
    /// What gives way when more than `max_instances` play: 0 the new one, 1
    /// the least heard goes on in silence, 2 the oldest, 3 the quietest, 4
    /// the furthest.
    pub stealing: u32,
    /// Seconds before it may start again.
    pub cooldown: f32,
    pub flags: u32,
    pub tracks: Vec<Guid>,
    pub parameter_ids: Vec<(u32, u32)>,
    pub instruments: Vec<Guid>,
    pub min_distance: f32,
    pub max_distance: f32,
}

impl Event {
    pub fn parse(b: &[u8]) -> Result<Event> {
        let mut r = Reader::new(b);
        Ok(Event {
            id: r.guid()?,
            parent: r.guid()?,
            timeline: r.guid()?,
            input_bus: r.guid()?,
            master_bus: r.guid()?,
            max_instances: r.u32()?,
            unknown_54: r.u32()?,
            unknown_58: r.u32()?,
            unknown_5c: r.u8()?,
            parameter_sheets: r.read_structs(|r| r.guid())?,
            unknown_words: [r.u32()?, r.u32()?],
            stealing: r.u32()?,
            cooldown: r.f32()?,
            flags: r.u32()?,
            tracks: r.read_structs(|r| r.guid())?,
            parameter_ids: r.read_structs(|r| Ok((r.u32()?, r.u32()?)))?,
            instruments: r.read_structs(|r| r.guid())?,
            min_distance: r.f32()?,
            max_distance: r.f32()?,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Parameter {
    pub id: Guid,
    pub flags: u32,
    pub kind: u32,
    pub name: String,
    pub minimum: f32,
    pub maximum: f32,
    pub default: f32,
    /// How much it changes by itself in a second.
    pub velocity: f32,
    pub labels: Vec<String>,
}

impl Parameter {
    pub const GLOBAL: u32 = 0x01;
    pub const DISCRETE: u32 = 0x08;
    pub const AUTOMATIC: u32 = 0x10;
    pub const LABELED: u32 = 0x20;

    pub fn parse(b: &[u8]) -> Result<Parameter> {
        let mut r = Reader::new(b);
        Ok(Parameter {
            id: r.guid()?,
            flags: r.u32()?,
            kind: r.u32()?,
            name: r.string()?,
            minimum: r.f32()?,
            maximum: r.f32()?,
            default: r.f32()?,
            velocity: r.f32()?,
            labels: r.read_structs(|r| r.string())?,
        })
    }

    /// FMOD_STUDIO_PARAMETER_FLAGS as reported by the Studio API.
    pub fn api_flags(&self) -> u32 {
        const READONLY: u32 = 1;
        const AUTOMATIC: u32 = 2;
        const GLOBAL: u32 = 4;
        const DISCRETE: u32 = 8;
        const LABELED: u32 = 16;
        let mut f = 0;
        if self.flags & Self::GLOBAL != 0 {
            f |= GLOBAL | READONLY;
        }
        if self.flags & Self::AUTOMATIC != 0 {
            f |= AUTOMATIC | READONLY;
        }
        if self.flags & Self::DISCRETE != 0 {
            f |= DISCRETE;
        }
        if self.flags & Self::LABELED != 0 {
            f |= LABELED;
        }
        f
    }
}

/// `PMLB`: an event's use of a parameter, with the instruments on its sheet.
#[derive(Debug, Clone)]
pub struct ParameterSheet {
    pub id: Guid,
    pub parameter: Guid,
    pub instruments: Vec<Guid>,
    pub unknown: u32,
}

impl ParameterSheet {
    pub fn parse(b: &[u8]) -> Result<ParameterSheet> {
        let mut r = Reader::new(b);
        Ok(ParameterSheet {
            id: r.guid()?,
            parameter: r.guid()?,
            instruments: r.read_structs(|r| r.guid())?,
            unknown: r.u32()?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    pub instrument: Guid,
    pub start: u32,
    pub length: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Marker {
    pub id: Guid,
    pub position: u32,
    pub name: String,
    /// Non-zero for regions.
    pub length: u32,
}

/// Where the timeline waits until it is told to go on, or while its
/// conditions hold.
#[derive(Debug, Clone)]
pub struct SustainPoint {
    pub position: u32,
    pub conditions: Conditions,
    pub conditions_known: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct Tempo {
    pub position: u32,
    /// Beats of a bar, and what a beat is (4 is a quarter note).
    pub signature: (u32, u32),
    pub beats_per_minute: f32,
}

/// `TRNB`: from any point of a stretch of the timeline (a single one for the
/// end of a loop) to a marker, while the conditions hold.
#[derive(Debug, Clone)]
pub struct Transition {
    pub id: Guid,
    pub destination: Guid,
    pub start: u32,
    pub end: u32,
    pub conditions: Conditions,
    pub conditions_known: bool,
    /// 0 at once, 1 on a bar, 2 on an eighth note; every so many of them.
    pub quantization: (u32, u32),
    pub chance: f32,
}

impl Transition {
    pub fn parse(b: &[u8]) -> Result<Transition> {
        let mut r = Reader::new(b);
        let (id, destination, start, end) = (r.guid()?, r.guid()?, r.u32()?, r.u32()?);
        let (conditions, conditions_known) = Conditions::read(&mut r);
        let unit = r.u32()?;
        let quantization = (unit, if unit <= 2 { r.u32()? } else { 0 });
        Ok(Transition { id, destination, start, end, conditions, conditions_known, quantization, chance: r.f32().unwrap_or(100.0) })
    }
}

/// `TRTL`: how long going from one place to another takes. What was playing
/// goes on for a while, what follows comes in before that is over, and each
/// track has a curve for the one and another for the other. Most transitions
/// have none and are taken at once.
#[derive(Debug, Clone)]
pub struct Crossing {
    pub length: u32,
    /// How far what was playing goes on.
    pub lead_out: u32,
    /// How long before the end what follows starts.
    pub lead_in: u32,
    /// By track, how loud what was there is, and what comes.
    pub out: Vec<(Guid, Curve)>,
    pub into: Vec<(Guid, Curve)>,
}

impl Crossing {
    fn parse(b: &[u8], curves: &HashMap<Guid, Curve>) -> Result<Crossing> {
        let mut r = Reader::new(b);
        let length = r.u32()?;
        r.u32()?;
        r.u16()?;
        let (lead_out, lead_in) = (r.u32()?.min(length), r.u32()?.min(length));
        let mut list = || -> Result<Vec<(Guid, Curve)>> {
            let all = r.read_structs(|r| Ok((r.guid()?, r.guid()?)))?;
            Ok(all.into_iter().filter_map(|(track, curve)| Some((track, curves.get(&curve)?.clone()))).collect())
        };
        Ok(Crossing { length, lead_out, lead_in, out: list()?, into: list()? })
    }
}

#[derive(Debug, Clone)]
pub struct Timeline {
    pub id: Guid,
    /// Triggered as the timeline enters them; what they start plays whole.
    pub instruments: Vec<Placement>,
    /// Locked to the timeline: heard only within their place in it.
    pub instruments_2: Vec<Placement>,
    pub sustain: Vec<SustainPoint>,
    pub markers: Vec<Marker>,
    pub tempos: Vec<Tempo>,
}

impl Timeline {
    pub fn parse(b: &[u8]) -> Result<Timeline> {
        let mut r = Reader::new(b);
        let placement = |r: &mut Reader| {
            Ok(Placement {
                instrument: r.guid()?,
                start: r.u32()?,
                length: r.u32()?,
            })
        };
        Ok(Timeline {
            id: r.guid()?,
            instruments: r.read_structs(placement)?,
            instruments_2: r.read_structs(placement)?,
            sustain: r.read_structs(|r| {
                let position = r.u32()?;
                let (conditions, conditions_known) = Conditions::read(r);
                Ok(SustainPoint { position, conditions, conditions_known })
            })?,
            markers: r.read_structs(|r| {
                Ok(Marker {
                    id: r.guid()?,
                    position: r.u32()?,
                    name: r.string()?,
                    length: r.u32()?,
                })
            })?,
            tempos: r.read_structs(|r| {
                r.guid()?;
                let signature = (r.u32()?, r.u32()?);
                Ok(Tempo { position: r.u32()?, signature, beats_per_minute: r.f32()? })
            })?,
        })
    }

    /// End of the last instrument or region, in 48 kHz samples.
    pub fn end(&self) -> u32 {
        let inst = self
            .instruments
            .iter()
            .chain(&self.instruments_2)
            .map(|p| p.start.saturating_add(p.length));
        let regions = self
            .markers
            .iter()
            .map(|m| m.position.saturating_add(m.length));
        let c = self.sustain.iter().map(|p| p.position);
        inst.chain(regions).chain(c).max().unwrap_or(0)
    }
}

/// `WAV `: a waveform, i.e. one FSB5 sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Waveform {
    pub id: Guid,
    pub subsound: u32,
    /// 0x20000 on waveforms the bank streams (music).
    pub flags: u32,
}

impl Waveform {
    pub fn parse(b: &[u8]) -> Result<Waveform> {
        let mut r = Reader::new(b);
        let id = r.guid()?;
        let size = r.u16()? as usize;
        let mut s = Reader::new(r.bytes(size)?);
        let _unknown = s.u32()?;
        Ok(Waveform {
            id,
            subsound: s.u32()?,
            flags: s.u32()?,
        })
    }
}

/// What a parameter has to be for something to play.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParameterRange {
    pub parameter: Guid,
    pub(crate) min: f32,
    pub(crate) max: f32,
    /// The top of the range is out of it.
    open: bool,
    /// The parameter has to be out of it.
    not: bool,
}

impl ParameterRange {
    #[cfg(test)]
    pub(crate) fn closed(parameter: Guid, min: f32, max: f32) -> Self {
        Self { parameter, min, max, open: false, not: false }
    }

    fn read(r: &mut Reader<'_>) -> Result<Self> {
        let parameter = r.guid()?;
        let (open, not) = match r.u32()? {
            0x5020 => (false, false),
            0x5120 => (false, true),
            0x5220 => (true, false),
            _ => return Err(Truncated),
        };
        Ok(Self { parameter, min: r.f32()?, max: r.f32()?, open, not })
    }

    pub(crate) fn describe(&self, name: &str) -> String {
        format!("{name}{} {}..{}{}", if self.not { " not" } else { "" }, self.min, self.max, if self.open { "<" } else { "" })
    }

    pub fn contains(self, value: f32) -> bool {
        (value >= self.min && (value < self.max || value == self.max && !self.open)) != self.not
    }
}

/// A step of an expression: what comes before `And` or `Or` is joined to what
/// follows, up to its `End`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Step {
    Range(ParameterRange),
    And,
    Or,
    End,
}

/// What has to hold for an instrument, a transition or a sustain point.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Conditions(pub Vec<Step>);

impl Conditions {
    /// The conditions, and whether they were all understood.
    fn read(tail: &mut Reader<'_>) -> (Self, bool) {
        // An expression, its length first.
        let mut all = Vec::new();
        let Some(bytes) = tail.u32().ok().and_then(|n| tail.bytes(n as usize).ok()) else { return (Self(all), true) };
        let mut r = Reader::new(bytes);
        while r.remaining() >= 4 {
            all.push(match (r.u32(), &mut r) {
                (Ok(0x11), r) => match ParameterRange::read(r) {
                    Ok(one) => Step::Range(one),
                    Err(_) => return (Self(all), false),
                },
                (Ok(0x1002), _) => Step::And,
                (Ok(0x1102), _) => Step::Or,
                (Ok(0x30), _) => Step::End,
                _ => return (Self(all), false),
            });
        }
        (Self(all), true)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn ranges(&self) -> impl Iterator<Item = &ParameterRange> {
        self.0.iter().filter_map(|s| match s { Step::Range(r) => Some(r), _ => None })
    }

    /// Whether they hold when each range does or not.
    pub fn hold(&self, mut holds: impl FnMut(&ParameterRange) -> bool) -> bool {
        let (mut now, mut waiting) = (true, Vec::new());
        for step in &self.0 {
            match step {
                Step::Range(r) => now = holds(r),
                Step::And | Step::Or => waiting.push((*step, now)),
                Step::End => now = match waiting.pop() {
                    Some((Step::And, before)) => before && now,
                    Some((_, before)) => before || now,
                    None => now,
                },
            }
        }
        now
    }
}

impl From<Vec<ParameterRange>> for Conditions {
    /// All of them.
    fn from(all: Vec<ParameterRange>) -> Self {
        let n = all.len().saturating_sub(1);
        let mut steps: Vec<Step> = all.into_iter().flat_map(|r| [Step::And, Step::Range(r)]).skip(1).collect();
        steps.extend(vec![Step::End; n]);
        Self(steps)
    }
}

/// Fields shared by every instrument (`INST`).
#[derive(Debug, Clone)]
pub struct InstrumentBase {
    pub owner: Guid,
    pub volume_db: f32,
    /// In semitones.
    pub pitch: f32,
    pub loop_count: i32,
    pub unknown_1c: u32,
    pub unknown_20: f32,
    pub probability: f32,
    pub delay_min: f32,
    pub delay_max: f32,
    pub max_voices: u32,
    /// All of them must hold.
    pub conditions: Conditions,
    pub conditions_known: bool,
    pub output: Option<Output>,
    /// Frames of its sound left out at the start.
    pub left_trim: u32,
    /// How far into its sound it starts, in hundredths of it.
    pub start_offset: f32,
    pub raw: Vec<u8>,
}

impl InstrumentBase {
    pub fn parse(b: &[u8]) -> Result<InstrumentBase> {
        let mut r = Reader::new(b);
        let owner = r.guid()?;
        let volume_db = r.f32()?;
        let pitch = r.f32()?;
        let loop_count = r.i32()?;
        let unknown_1c = r.u32()?;
        let unknown_20 = r.f32()?;
        let probability = r.f32()?;
        let delay_min = r.f32()?;
        let delay_max = r.f32()?;
        let mut tail = Reader::new(b);
        tail.pos = 0x50;
        let max_voices = tail.u32()?;
        let output = read_output(&mut tail).ok();
        // How it steals voices, the trim, a random start and the auto pitch.
        let left_trim = tail.u32().and_then(|_| tail.u32()).unwrap_or(0);
        let start_offset = tail.f32().unwrap_or(0.0);
        let _ = tail.u32();
        let (conditions, conditions_known) = Conditions::read(&mut tail);
        Ok(InstrumentBase {
            owner,
            volume_db,
            pitch,
            loop_count,
            unknown_1c,
            unknown_20,
            probability,
            delay_min,
            delay_max,
            max_voices,
            conditions,
            conditions_known,
            output,
            left_trim,
            start_offset,
            raw: b.to_vec(),
        })
    }
}

/// What a command instrument (`CMDB`) does.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Command {
    pub kind: u32,
    /// The event or the parameter it is for.
    pub target: Guid,
    pub value: f32,
}

impl Command {
    pub fn parse(raw: &[u8]) -> Result<Command> {
        let mut r = Reader::new(raw);
        r.guid()?;
        Ok(Command { kind: r.u32()?, target: r.guid()?, value: r.f32().unwrap_or(0.0) })
    }
}

#[derive(Debug, Clone)]
pub enum InstrumentKind {
    /// `WAIB`: plays one waveform.
    Single { waveform: Guid },
    /// `MUIB`: plays one entry of its playlist.
    Multi { playlist: Playlist },
    /// `SPIB`: scatterer over its playlist.
    Scatterer { playlist: Playlist, raw: Vec<u8> },
    /// `EVIB`: a nested or referenced event.
    Event { event: Guid, raw: Vec<u8> },
    /// `SLNB`: silence.
    Silence { raw: Vec<u8> },
    /// `CMDB`: command instrument.
    Command { raw: Vec<u8> },
}

#[derive(Debug, Clone)]
pub struct Playlist {
    pub mode: u32,
    pub unknown: u32,
    pub entries: Vec<(Guid, f32)>,
}

impl Playlist {
    pub fn parse(b: &[u8]) -> Result<Playlist> {
        let mut r = Reader::new(b);
        Ok(Playlist {
            mode: r.u32()?,
            unknown: r.u32()?,
            entries: r.read_structs(|r| Ok((r.guid()?, r.f32()?)))?,
        })
    }
}

#[derive(Debug, Clone)]
pub struct Instrument {
    pub id: Guid,
    pub base: InstrumentBase,
    pub kind: InstrumentKind,
}

#[derive(Debug, Clone)]
pub struct Bus {
    pub id: Guid,
    pub output: Output,
    pub body: BusBody,
}

/// `BUS `: fields every bus kind shares.
#[derive(Debug, Clone, Default)]
pub struct BusBody {
    pub unknown_0: u32,
    pub speaker_mode: u32,
    /// Effect chain, in order (`BEFF`, `SEFF`, ...).
    pub effects: Vec<Guid>,
    pub effects_2: Vec<Guid>,
    pub volume_db: f32,
    pub unknown_vol_2: f32,
    pub vcas: Vec<Guid>,
    pub unknown_max: u32,
    pub unknown_e: u32,
    pub effect_speaker_modes: Vec<u32>,
    pub effect_speaker_modes_2: Vec<u32>,
}

impl BusBody {
    pub fn parse(b: &[u8]) -> Result<BusBody> {
        let mut r = Reader::new(b);
        let unknown_0 = r.u32()?;
        let speaker_mode = r.u32()?;
        let effects = r.read_structs(|r| r.guid())?;
        let effects_2 = r.read_structs(|r| r.guid())?;
        let size = r.u16()? as usize;
        let mut v = Reader::new(r.bytes(size)?);
        Ok(BusBody {
            unknown_0,
            speaker_mode,
            effects,
            effects_2,
            volume_db: v.f32()?,
            unknown_vol_2: v.f32()?,
            vcas: r.read_structs(|r| r.guid())?,
            unknown_max: r.u32()?,
            unknown_e: r.u32()?,
            effect_speaker_modes: r.read_structs(|r| r.u32())?,
            effect_speaker_modes_2: r.read_structs(|r| r.u32())?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BusKind {
    Group,
    Master,
    Input,
    Return,
}

/// A value from an effect's `PMEF` parameter list.
#[derive(Debug, Clone, PartialEq)]
pub enum ParamValue {
    Float(f32),
    Int(i32),
    Bool(bool),
    Data(Vec<u8>),
}

impl ParamValue {
    pub fn as_f32(&self) -> f32 {
        match self {
            ParamValue::Float(v) => *v,
            ParamValue::Int(v) => *v as f32,
            ParamValue::Bool(v) => *v as u8 as f32,
            ParamValue::Data(_) => 0.0,
        }
    }
}

fn read_params(b: &[u8]) -> Result<Vec<ParamValue>> {
    let mut r = Reader::new(b);
    let n = r.u32()? as usize;
    let mut out = Vec::with_capacity(n.min(64));
    for _ in 0..n {
        out.push(match r.u32()? {
            0 => ParamValue::Float(r.f32()?),
            1 => ParamValue::Int(r.i32()?),
            2 => ParamValue::Bool(r.u8()? != 0),
            _ => {
                let size = r.u16()? as usize;
                ParamValue::Data(r.bytes(size)?.to_vec())
            }
        });
    }
    Ok(out)
}

/// Studio effect types (`BEFB`), named after the core DSP they run.
pub mod effect_type {
    pub const ECHO: u32 = 6;
    pub const FADER: u32 = 7;
    pub const LIMITER: u32 = 11;
    pub const COMPRESSOR: u32 = 18;
    pub const SFX_REVERB: u32 = 19;
    pub const PAN: u32 = 27;
    pub const THREE_EQ: u32 = 28;
    pub const LOUDNESS_METER: u32 = 30;
    pub const TRANSCEIVER: u32 = 34;
    pub const MULTIBAND_EQ: u32 = 36;
}

/// A built-in effect (`BEFF`).
#[derive(Debug, Clone)]
pub struct Effect {
    pub id: Guid,
    pub kind: u32,
    pub params: Vec<ParamValue>,
    pub bypass: bool,
}

/// A send to a return bus (`SEFF`).
#[derive(Debug, Clone)]
pub struct Send {
    pub id: Guid,
    pub return_bus: Guid,
    pub level_db: f32,
    pub bypass: bool,
}

fn read_bypass(b: Option<&[u8]>) -> bool {
    b.and_then(|b| b.get(0..4))
        .is_some_and(|w| u32::from_le_bytes(w.try_into().unwrap()) != 0)
}

/// `SCEF`: passes on what a bus carries to the compressors that listen to it.
#[derive(Debug, Clone)]
pub struct Sidechain {
    pub id: Guid,
    /// The effects that hear it.
    pub targets: Vec<Guid>,
    pub level_db: f32,
    pub bypass: bool,
}

/// `VCAB`: turns several buses up or down at once.
#[derive(Debug, Clone)]
pub struct Vca {
    pub id: Guid,
    pub volume_db: f32,
    /// Those that turn it too.
    pub vcas: Vec<Guid>,
}

/// `SNAB`: values a snapshot gives to properties of the mixer.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub id: Guid,
    pub values: Vec<(Guid, u32, f32)>,
}

/// `MODB`: what moves a property by itself.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ModulatorKind {
    /// Chosen anew at each start. For levels, up to so many dB less; for the
    /// rest, up to so many hundredths of the scale to either side.
    Random { amount: f32 },
    /// Attack, hold, decay, sustain and release, in ms.
    Envelope { initial: f32, peak: f32, sustain: f32, attack: f32, hold: f32, decay: f32, release: f32, shapes: [f32; 3], last: f32 },
    Wave { shape: u32, hz: f32, depth: f32, phase: f32, direction: f32 },
    /// How much a value may change in a second, up and down; 0 is at once.
    Seek { up: f32, down: f32 },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Modulator {
    pub id: Guid,
    pub property: u32,
    /// Its values are in dB.
    pub decibels: bool,
    pub kind: ModulatorKind,
}

impl Modulator {
    pub fn parse(b: &[u8]) -> Result<Modulator> {
        let mut r = Reader::new(b);
        let size = r.u16()? as usize;
        let mut r = Reader::new(b.get(2..).ok_or(Truncated)?);
        if size != 48 { return Err(Truncated); }
        let id = r.guid()?;
        r.guid()?;
        let (property, kind, decibels, _) = (r.u32()?, r.u32()?, r.u32()? != 0, r.u32()?);
        let kind = match kind {
            0 => ModulatorKind::Envelope {
                initial: r.f32()?, peak: r.f32()?, sustain: r.f32()?, attack: r.f32()?, hold: r.f32()?, decay: r.f32()?, release: r.f32()?,
                shapes: [r.f32()?, r.f32()?, r.f32()?], last: r.f32()?,
            },
            1 => ModulatorKind::Random { amount: r.f32()? },
            3 => {
                let shape = r.u32()?;
                r.u32()?;
                ModulatorKind::Wave { shape, hz: r.f32()?, depth: r.f32()?, phase: r.f32()?, direction: r.f32()? }
            }
            4 => {
                let (apart, up, down) = (r.u32()? != 0, r.f32()?, r.f32()?);
                ModulatorKind::Seek { up, down: if apart { down } else { up } }
            }
            _ => return Err(Truncated),
        };
        Ok(Modulator { id, property, decibels, kind })
    }
}

/// `CTRL`: automation of one property of `target` by a curve.
#[derive(Debug, Clone, Copy)]
pub struct Controller {
    pub id: Guid,
    pub target: Guid,
    pub curve: Guid,
    pub property: u32,
}

/// `CURV` point: x, y, shape (curvature of the segment that follows), flags.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CurvePoint {
    pub x: f32,
    pub y: f32,
    pub shape: f32,
    pub flags: u32,
}

#[derive(Debug, Clone)]
pub struct Curve {
    pub id: Guid,
    pub controller: Guid,
    pub points: Vec<CurvePoint>,
}

/// How far along a segment bent by `shape` a value is after `t` of it.
pub fn bent(t: f32, shape: f32) -> f32 {
    let k = 6.9522 * shape;
    if k.abs() < 1.0e-4 { t } else { (k * t).exp_m1() / k.exp_m1() }
}

impl CurvePoint {
    /// The points of a curve over the timeline count frames: the integer is
    /// where the others have a float.
    fn frame(&self) -> u32 {
        self.x.to_bits()
    }

    /// The way from this point to the next after `t` of the segment.
    fn way(&self, t: f32) -> f32 {
        match self.flags {
            // A step, for parameters that only take whole values.
            f if f & 2 != 0 => if t >= 1.0 { 1.0 } else { 0.0 },
            // Leaves and arrives level.
            f if f & 1 != 0 => if t < 0.5 { 2.0 * t * t } else { 1.0 - 2.0 * (1.0 - t) * (1.0 - t) },
            _ => bent(t, self.shape),
        }
    }
}

impl Curve {
    /// Value at `x`, clamped to the end points.
    pub fn eval(&self, x: f32) -> f32 {
        self.along(f64::from(x), |p| f64::from(p.x))
    }

    /// The same for a curve over the timeline.
    pub fn eval_frame(&self, frame: u32) -> f32 {
        self.along(f64::from(frame), |p| f64::from(p.frame()))
    }

    fn along(&self, x: f64, place: impl Fn(&CurvePoint) -> f64) -> f32 {
        let (Some(first), Some(last)) = (self.points.first(), self.points.last()) else { return 0.0 };
        if x <= place(first) { return first.y; }
        for w in self.points.windows(2) {
            let (from, to) = (place(&w[0]), place(&w[1]));
            if x <= to {
                let t = if to > from { ((x - from) / (to - from)) as f32 } else { 1.0 };
                return w[0].y + (w[1].y - w[0].y) * w[0].way(t);
            }
        }
        last.y
    }
}

/// `MAP `: piecewise-linear map from a property's automation scale to its
/// value (for example the fader's display scale to dB).
#[derive(Debug, Clone)]
pub struct Mapping {
    pub id: Guid,
    pub points: Vec<(f32, f32)>,
}

impl Mapping {
    pub fn apply(&self, x: f32) -> f32 {
        let p = &self.points;
        if p.is_empty() {
            return x;
        }
        if x <= p[0].0 {
            return p[0].1;
        }
        for w in p.windows(2) {
            if x <= w[1].0 {
                let t = if w[1].0 > w[0].0 {
                    (x - w[0].0) / (w[1].0 - w[0].0)
                } else {
                    1.0
                };
                return w[0].1 + (w[1].1 - w[0].1) * t;
            }
        }
        p[p.len() - 1].1
    }

    /// Where on the scale a value is.
    pub fn invert(&self, y: f32) -> f32 {
        let p = &self.points;
        let (Some(first), Some(last)) = (p.first(), p.last()) else { return y };
        if first.1 == last.1 { return first.0; }
        let up = last.1 > first.1;
        if (y <= first.1) == up { return first.0; }
        for w in p.windows(2) {
            if (y <= w[1].1) == up || y == w[1].1 {
                let t = if w[1].1 != w[0].1 { (y - w[0].1) / (w[1].1 - w[0].1) } else { 1.0 };
                return w[0].0 + (w[1].0 - w[0].0) * t;
            }
        }
        last.0
    }
}

/// `PROP` in an object's `PRPS` list: an automated or modulated property.
#[derive(Debug, Clone)]
pub struct Property {
    pub property: u32,
    /// How its curves are put together: 1 the highest, 2 their sum once in
    /// the property's unit, 3 their mean, 4 their product.
    pub combine: u16,
    pub unknown_b: u16,
    pub mapping: Guid,
    pub curves: Vec<Guid>,
    pub modulators: Vec<Guid>,
}

impl Property {
    pub fn parse(b: &[u8]) -> Result<Property> {
        let mut r = Reader::new(b);
        Ok(Property {
            property: r.u32()?,
            combine: r.u16()?,
            unknown_b: r.u16()?,
            mapping: r.guid()?,
            curves: r.read_structs(|r| r.guid())?,
            modulators: r.read_structs(|r| r.guid())?,
        })
    }
}

/// Property ids on buses, events and instruments.
pub mod property {
    pub const VOLUME: u32 = 0;
    /// In semitones, on instruments and the master bus of an event.
    pub const PITCH: u32 = 1;
    /// How much of a snapshot applies, in hundredths.
    pub const INTENSITY: u32 = 3;
    /// Fades drawn on an instrument.
    pub const FADE: u32 = 4;
    pub const PROBABILITY: u32 = 8;
    /// How far into its sound an instrument starts, in hundredths.
    pub const START_OFFSET: u32 = 11;
    pub const SILENCE: u32 = 29;
    /// Effect parameters are `EFFECT_PARAMETER + index`.
    pub const EFFECT_PARAMETER: u32 = 1000;
}

/// Every object of one bank file.
#[derive(Default, Debug)]
pub struct BankModel {
    pub events: HashMap<Guid, Event>,
    pub parameters: HashMap<Guid, Parameter>,
    pub parameter_sheets: HashMap<Guid, ParameterSheet>,
    pub timelines: HashMap<Guid, Timeline>,
    pub waveforms: HashMap<Guid, Waveform>,
    pub instruments: HashMap<Guid, Instrument>,
    pub buses: HashMap<Guid, (BusKind, Bus)>,
    pub effects: HashMap<Guid, Effect>,
    pub sends: HashMap<Guid, Send>,
    pub controllers: HashMap<Guid, Controller>,
    pub curves: HashMap<Guid, Curve>,
    pub mappings: HashMap<Guid, Mapping>,
    /// Automated properties of each object, keyed by the object's GUID.
    pub properties: HashMap<Guid, Vec<Property>>,
    /// Controllers each parameter sheet drives (`CTRO` of `PMLO`).
    pub sheet_controllers: HashMap<Guid, Vec<Guid>>,
    /// Controllers each timeline drives (`CTRO` of `TMLN`).
    pub timeline_controllers: HashMap<Guid, Vec<Guid>>,
    /// How many objects of the kinds that are not read the bank has.
    pub unread: Vec<(String, usize)>,
    /// The transitions of each timeline, with where they go.
    pub transitions: HashMap<Guid, Vec<(Transition, u32)>>,
    /// The transitions that take their time, by their id.
    pub crossings: HashMap<Guid, std::sync::Arc<Crossing>>,
    pub modulators: HashMap<Guid, Modulator>,
    pub sidechains: HashMap<Guid, Sidechain>,
    pub snapshots: HashMap<Guid, Snapshot>,
    pub vcas: HashMap<Guid, Vca>,
}

impl BankModel {
    pub fn parse(file: &[u8], root: &Chunk) -> Result<BankModel> {
        let proj = root.find(b"PROJ").ok_or(Truncated)?;
        let mut m = BankModel::default();
        let objects = |g: &[u8; 4]| raw_objects(file, proj, g);
        const READ: [&[u8; 4]; 25] = [
            b"EVTS", b"PRMS", b"PMLS", b"TLNS", b"CTRS", b"CRVS", b"MPGS", b"WAVS", b"WAIS", b"MUIS", b"SPIS",
            b"EVIS", b"SLNS", b"CMDS", b"BEFX", b"SEFX", b"GBSS", b"MBSS", b"IBSS", b"RBSS", b"VCAS", b"TRNS", b"SCFX", b"SNAS", b"MODS",
        ];
        m.unread = proj.children.iter().filter_map(|c| Some((c.list_type?, c.children.iter().filter(|c| &c.id != b"LCNT").count())))
            .filter(|(kind, n)| *n > 0 && !READ.contains(&kind))
            .map(|(kind, n)| (String::from_utf8_lossy(&kind).into_owned(), n)).collect();

        // They may hang from their timeline or have a list of their own.
        fn all<'a>(file: &'a [u8], c: &Chunk, id: &[u8; 4], out: &mut Vec<&'a [u8]>) {
            for c in &c.children {
                if c.list_type.is_none() && &c.id == id { out.extend(file.get(c.body.clone())); }
                all(file, c, id, out);
            }
        }
        let mut bodies = Vec::new();
        all(file, proj, b"TRNB", &mut bodies);
        let transitions: Vec<Transition> = bodies.iter().filter_map(|b| Transition::parse(b).ok()).collect();
        // Next to each, how long it takes.
        fn crossings<'a>(file: &'a [u8], c: &Chunk, out: &mut Vec<(Guid, &'a [u8])>) {
            let mut of = None;
            for c in &c.children {
                if c.list_type.is_none() && &c.id == b"TRNB" { of = file.get(c.body.clone()).and_then(|b| Reader::new(b).guid().ok()); }
                if c.list_type.is_none() && &c.id == b"TRTL" {
                    if let (Some(of), Some(b)) = (of, file.get(c.body.clone()).filter(|b| !b.is_empty())) { out.push((of, b)); }
                }
                crossings(file, c, out);
            }
        }
        let mut slow = Vec::new();
        crossings(file, proj, &mut slow);
        let mut bodies = Vec::new();
        all(file, proj, b"MODB", &mut bodies);
        m.modulators = bodies.iter().filter_map(|b| Modulator::parse(b).ok()).map(|x| (x.id, x)).collect();
        for o in objects(b"SCFX") {
            let mut r = Reader::new(o.get(b"SCEF").ok_or(Truncated)?);
            let id = r.guid()?;
            r.u8()?;
            let targets = r.read_structs(|r| r.guid())?;
            r.u16()?;
            m.sidechains.insert(id, Sidechain { id, targets, level_db: r.f32()?, bypass: read_bypass(o.get(b"EFFB")) });
        }
        for o in objects(b"VCAS") {
            let mut r = Reader::new(o.get(b"VCAB").ok_or(Truncated)?);
            let id = r.guid()?;
            r.read_structs(|r| r.guid())?;
            r.u16()?;
            let volume_db = r.f32()?;
            r.f32()?;
            m.vcas.insert(id, Vca { id, volume_db, vcas: r.read_structs(|r| r.guid())? });
        }
        for o in objects(b"SNAS") {
            let mut r = Reader::new(o.get(b"SNAB").ok_or(Truncated)?);
            let id = r.guid()?;
            r.u32()?;
            let values = r.read_structs(|r| {
                r.u32()?;
                Ok((r.guid()?, r.u32()?, r.f32()?))
            })?;
            m.snapshots.insert(id, Snapshot { id, values });
        }

        for o in objects(b"EVTS") {
            let e = Event::parse(o.get(b"EVTB").ok_or(Truncated)?)?;
            m.events.insert(e.id, e);
        }
        for o in objects(b"PRMS") {
            let p = Parameter::parse(o.get(b"PRMB").ok_or(Truncated)?)?;
            m.parameters.insert(p.id, p);
        }
        let guid_list = |b: Option<&[u8]>| -> Result<Vec<Guid>> {
            match b {
                Some(b) => Reader::new(b).read_structs(|r| r.guid()),
                None => Ok(Vec::new()),
            }
        };
        for o in objects(b"PMLS") {
            let p = ParameterSheet::parse(o.get(b"PMLB").ok_or(Truncated)?)?;
            m.sheet_controllers.insert(p.id, guid_list(o.get(b"CTRO"))?);
            m.parameter_sheets.insert(p.id, p);
        }
        for o in objects(b"TLNS") {
            let t = Timeline::parse(o.get(b"TLNB").ok_or(Truncated)?)?;
            m.timeline_controllers
                .insert(t.id, guid_list(o.get(b"CTRO"))?);
            m.timelines.insert(t.id, t);
        }
        let markers: HashMap<Guid, (Guid, u32)> = m.timelines.values().flat_map(|t| t.markers.iter().map(|k| (k.id, (t.id, k.position)))).collect();
        for t in transitions {
            if let Some(&(timeline, to)) = markers.get(&t.destination) { m.transitions.entry(timeline).or_default().push((t, to)); }
        }
        for b in raw_leaves(file, proj, b"CTRS", b"CTRL") {
            let mut r = Reader::new(b);
            let c = Controller {
                id: r.guid()?,
                target: r.guid()?,
                curve: r.guid()?,
                property: r.u32()?,
            };
            m.controllers.insert(c.id, c);
        }
        for b in raw_leaves(file, proj, b"CRVS", b"CURV") {
            let mut r = Reader::new(b);
            let id = r.guid()?;
            let controller = r.guid()?;
            let points = r.read_structs(|r| {
                Ok(CurvePoint {
                    x: r.f32()?,
                    y: r.f32()?,
                    shape: r.f32()?,
                    flags: r.u32()?,
                })
            })?;
            m.curves.insert(
                id,
                Curve {
                    id,
                    controller,
                    points,
                },
            );
        }
        m.crossings = slow.into_iter().filter_map(|(of, b)| Some((of, std::sync::Arc::new(Crossing::parse(b, &m.curves).ok().filter(|c| c.length > 0)?)))).collect();
        for b in raw_leaves(file, proj, b"MPGS", b"MAP ") {
            let mut r = Reader::new(b);
            let id = r.guid()?;
            let points = r.read_structs(|r| Ok((r.f32()?, r.f32()?)))?;
            m.mappings.insert(id, Mapping { id, points });
        }
        // Every object list may carry a PRPS list of automated properties.
        for list in &proj.children {
            for item in list.children.iter().filter(|c| c.list_type.is_some()) {
                let Some(prps) = item
                    .children
                    .iter()
                    .find(|c| c.list_type.as_ref() == Some(b"PRPS"))
                else {
                    continue;
                };
                // The owner is the GUID at the start of the object's first data chunk.
                let Some(first) = item
                    .children
                    .iter()
                    .find(|c| c.list_type.is_none() && c.body.len() >= 16)
                else {
                    continue;
                };
                let owner = Reader::new(&file[first.body.clone()]).guid()?;
                let props = prps
                    .children
                    .iter()
                    .filter(|c| &c.id == b"PROP")
                    .map(|c| Property::parse(&file[c.body.clone()]))
                    .collect::<Result<Vec<_>>>()?;
                if !props.is_empty() {
                    m.properties.insert(owner, props);
                }
            }
        }
        for b in raw_leaves(file, proj, b"WAVS", b"WAV ") {
            let w = Waveform::parse(b)?;
            m.waveforms.insert(w.id, w);
        }

        let instrument_lists: [(&[u8; 4], &[u8; 4]); 6] = [
            (b"WAIS", b"WAIB"),
            (b"MUIS", b"MUIB"),
            (b"SPIS", b"SPIB"),
            (b"EVIS", b"EVIB"),
            (b"SLNS", b"SLNB"),
            (b"CMDS", b"CMDB"),
        ];
        for (group, body) in instrument_lists {
            for o in objects(group) {
                let b = o.get(body).ok_or(Truncated)?;
                let base = InstrumentBase::parse(o.get(b"INST").ok_or(Truncated)?)?;
                let playlist = || Playlist::parse(o.get(b"PLST").ok_or(Truncated)?);
                let mut r = Reader::new(b);
                let id = r.guid()?;
                let kind = match body {
                    b"WAIB" => InstrumentKind::Single {
                        waveform: r.guid()?,
                    },
                    b"MUIB" => InstrumentKind::Multi {
                        playlist: playlist()?,
                    },
                    b"SPIB" => InstrumentKind::Scatterer {
                        playlist: playlist()?,
                        raw: b.to_vec(),
                    },
                    b"EVIB" => InstrumentKind::Event {
                        event: r.guid()?,
                        raw: b.to_vec(),
                    },
                    b"SLNB" => InstrumentKind::Silence { raw: b.to_vec() },
                    _ => InstrumentKind::Command { raw: b.to_vec() },
                };
                m.instruments.insert(id, Instrument { id, base, kind });
            }
        }

        for o in objects(b"BEFX") {
            let b = o.get(b"BEFB").ok_or(Truncated)?;
            let mut r = Reader::new(b);
            let id = r.guid()?;
            let kind = r.u32()?;
            let params = o
                .get(b"PMEF")
                .map(read_params)
                .transpose()?
                .unwrap_or_default();
            m.effects.insert(
                id,
                Effect {
                    id,
                    kind,
                    params,
                    bypass: read_bypass(o.get(b"EFFB")),
                },
            );
        }
        for o in objects(b"SEFX") {
            let mut r = Reader::new(o.get(b"SEFB").ok_or(Truncated)?);
            let id = r.guid()?;
            let return_bus = r.guid()?;
            let level_db = r.f32()?;
            m.sends.insert(
                id,
                Send {
                    id,
                    return_bus,
                    level_db,
                    bypass: read_bypass(o.get(b"EFFB")),
                },
            );
        }

        let bus_lists: [(&[u8; 4], &[u8; 4], BusKind); 4] = [
            (b"GBSS", b"GBSB", BusKind::Group),
            (b"MBSS", b"MBSB", BusKind::Master),
            (b"IBSS", b"IBSB", BusKind::Input),
            (b"RBSS", b"RBSB", BusKind::Return),
        ];
        for (group, body, kind) in bus_lists {
            for o in objects(group) {
                let b = o.get(body).ok_or(Truncated)?;
                let mut r = Reader::new(b);
                let id = r.guid()?;
                let output = read_output(&mut r)?;
                let body = o
                    .get(b"BUS ")
                    .map(BusBody::parse)
                    .transpose()?
                    .unwrap_or_default();
                m.buses.insert(id, (kind, Bus { id, output, body }));
            }
        }
        Ok(m)
    }
}

/// `FMOD_STUDIO_PARAMETER_DESCRIPTION` for one of an event's parameters.
#[derive(Debug, Clone, PartialEq)]
pub struct ParameterDescription {
    pub name: String,
    pub id: (u32, u32),
    pub minimum: f32,
    pub maximum: f32,
    pub default: f32,
    pub kind: u32,
    pub flags: u32,
    pub guid: Guid,
}

impl BankModel {
    /// `EventDescription::getLength`, in milliseconds.
    pub fn event_length_ms(&self, e: &Event) -> u32 {
        let end = self.timelines.get(&e.timeline).map_or(0, Timeline::end);
        (end as u64 * 1000 / 48000) as u32
    }

    /// `EventDescription::getParameterDescriptionByIndex`, in index order.
    /// Parameters defined in another bank are looked up in `others`.
    pub fn event_parameters(&self, e: &Event, others: &[&BankModel]) -> Vec<ParameterDescription> {
        let find_sheet = |g: &Guid| {
            std::iter::once(self)
                .chain(others.iter().copied())
                .find_map(|m| m.parameter_sheets.get(g))
        };
        let find_param = |g: &Guid| {
            std::iter::once(self)
                .chain(others.iter().copied())
                .find_map(|m| m.parameters.get(g))
        };
        e.parameter_sheets
            .iter()
            .zip(&e.parameter_ids)
            .filter_map(|(sheet, id)| {
                let p = find_param(&find_sheet(sheet)?.parameter)?;
                Some(ParameterDescription {
                    name: p.name.clone(),
                    id: *id,
                    minimum: p.minimum,
                    maximum: p.maximum,
                    default: p.default,
                    kind: p.kind,
                    flags: p.api_flags(),
                    guid: p.id,
                })
            })
            .collect()
    }
}
