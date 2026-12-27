//! An [`AudioBackend`] that plays nothing and writes down what it is asked
//! to: every event that starts, how far from the listener, how loud and with
//! which parameters. Any event exists for it, so what the game asks to be
//! heard can be checked without its banks and without a device.

use crate::backend::{
    AudioBackend, ChannelHandle, EventDescription, InstanceHandle, ParameterDescription, PlaybackState, SoundHandle,
};
use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::rc::Rc;
use std::time::Instant;

/// What the system has once and not each event.
const GLOBAL: [&str; 31] = [
    "FogIntensity", "RainIntensity", "Season", "SnowIntensity", "Storm", "StreamerMode", "Temperature", "TimeOfDay",
    "WeatherEvent", "WindIntensity", "CharacterElevation", "RoomSize", "Electricity", "Water", "CameraZoom",
    "HardOfHearing", "MoodlePanic", "ZoneDeepForest", "ZoneFarm", "ZoneForest", "ZoneNav", "ZoneVegetation",
    "ZoneTown", "ZoneTrailerPark", "MusicState", "MusicLibrary", "MusicActionStyle", "MusicIntensity", "MusicThreat",
    "MusicZombiesTargeting", "MusicZombiesVisible",
];

/// What events are told one by one.
const LOCAL: [&str; 24] = [
    "Occlusion", "FootstepMaterial", "FootstepMaterial2", "ShoeType", "EquippedBaggageContainer", "CharacterMovementSpeed",
    "CharacterInside", "CharacterVoicePitch", "CharacterVoiceType", "ZombieState", "PlayerDistance", "BulletHitSurface",
    "MeleeHitSurface", "FenceTypeLow", "FenceTypeHigh", "TripObstacleType", "ObjectCondition", "Volume",
    "VehicleHitLocation", "ActionProgressPercent", "DeviceVolume", "Inside", "ClosestWallDistance", "RoomTypeEx",
];

struct Instance {
    path: String,
    volume: f32,
    at: [f32; 3],
    parameters: BTreeMap<usize, f32>,
    started: Option<Instant>,
    lasts: bool,
}

pub struct TraceBackend {
    out: Box<dyn Write>,
    since: Instant,
    parameters: Vec<ParameterDescription>,
    descriptions: HashMap<String, Rc<EventDescription>>,
    instances: HashMap<InstanceHandle, Instance>,
    next: InstanceHandle,
    listener: [f32; 3],
}

impl TraceBackend {
    pub fn new(out: Box<dyn Write>) -> Self {
        let parameters = GLOBAL.iter().map(|n| (n, 4)).chain(LOCAL.iter().map(|n| (n, 0))).enumerate()
            .map(|(i, (name, flags))| ParameterDescription {
                name: name.to_string(), id: (i as u32, 0), minimum: -1e6, maximum: 1e6, default: 0.0, kind: 0, flags, global_index: i,
            }).collect();
        TraceBackend {
            out, since: Instant::now(), parameters, descriptions: HashMap::new(), instances: HashMap::new(), next: 1, listener: [0.0; 3],
        }
    }

    pub fn parameter_count(&self) -> usize {
        self.parameters.len()
    }

    fn say(&mut self, line: &str) {
        let _ = writeln!(self.out, "{:8.2} {line}", self.since.elapsed().as_secs_f32());
        let _ = self.out.flush();
    }

    fn named(&self, parameters: &BTreeMap<usize, f32>) -> String {
        parameters.iter().map(|(&i, v)| format!("{} {v}", self.parameters[i].name)).collect::<Vec<_>>().join(" ")
    }

    /// Whether the event goes on until it is stopped: the voices, the
    /// ambience and the music.
    fn lasts(path: &str) -> bool {
        ["Music/", "Ambian", "Zombie/Voice/", "Loop", "Running", "Object/", "World/"].iter().any(|p| path.contains(p))
    }
}

impl AudioBackend for TraceBackend {
    fn event_description(&mut self, path: &str) -> Option<Rc<EventDescription>> {
        if let Some(d) = self.descriptions.get(path) { return Some(d.clone()); }
        let d = Rc::new(EventDescription {
            address: self.descriptions.len() as u64 + 1,
            path: path.to_string(),
            length_ms: 1000,
            is_3d: true,
            is_oneshot: !Self::lasts(path),
            has_sustain_points: false,
            max_distance: 100.0,
            parameters: self.parameters.clone(),
        });
        self.descriptions.insert(path.to_string(), d.clone());
        Some(d)
    }
    fn parameter_description(&mut self, name: &str) -> Option<ParameterDescription> {
        let found = self.parameters.iter().find(|p| p.name == name).cloned();
        if found.is_none() { self.say(&format!("unknown parameter {name}")); }
        found
    }
    fn create_event_instance(&mut self, desc: &EventDescription) -> InstanceHandle {
        let h = self.next;
        self.next += 1;
        let lasts = Self::lasts(&desc.path);
        self.instances.insert(h, Instance {
            path: desc.path.clone(), volume: 1.0, at: [0.0; 3], parameters: BTreeMap::new(), started: None, lasts,
        });
        h
    }
    fn instance_set_volume(&mut self, inst: InstanceHandle, volume: f32) {
        if let Some(i) = self.instances.get_mut(&inst) { i.volume = volume; }
    }
    fn instance_set_parameter_by_name(&mut self, inst: InstanceHandle, name: &str, value: f32) {
        if let Some(p) = self.parameter_description(name) { self.instance_set_parameter_by_id(inst, p.id, value); }
    }
    fn instance_set_parameter_by_id(&mut self, inst: InstanceHandle, id: (u32, u32), value: f32) {
        let Some(i) = self.instances.get_mut(&inst) else { return };
        let was = i.parameters.insert(id.0 as usize, value);
        if i.started.is_some() && was != Some(value) {
            let line = format!("  {inst} {}: {} {value}", i.path, self.parameters[id.0 as usize].name);
            self.say(&line);
        }
    }
    fn system_set_parameter_by_id(&mut self, id: (u32, u32), value: f32) {
        // These change with every step, or with every frame.
        let name = &self.parameters[id.0 as usize].name;
        if name.starts_with("Zone") || ["TimeOfDay", "WindIntensity", "Temperature", "MusicIntensity", "MusicThreat"].contains(&name.as_str()) { return; }
        let line = format!("global {name} {value}");
        self.say(&line);
    }
    fn instance_start(&mut self, inst: InstanceHandle) {
        let Some(i) = self.instances.get_mut(&inst) else { return };
        i.started = Some(Instant::now());
        let i = &self.instances[&inst];
        let d: f32 = i.at.iter().zip(&self.listener).map(|(a, b)| (a - b) * (a - b)).sum::<f32>().sqrt();
        let line = format!("start {inst} {} volume {:.2}, {d:.1} away: {}", i.path, i.volume, self.named(&i.parameters));
        self.say(&line);
    }
    fn instance_stop(&mut self, inst: InstanceHandle, _immediate: bool) {
        if let Some(i) = self.instances.get_mut(&inst) {
            i.started = None;
            let line = format!("stop {inst} {}", i.path);
            self.say(&line);
        }
    }
    fn instance_release(&mut self, inst: InstanceHandle) {
        self.instances.remove(&inst);
    }
    fn instance_playback_state(&mut self, inst: InstanceHandle) -> PlaybackState {
        match self.instances.get(&inst) {
            Some(i) if i.started.is_some_and(|t| i.lasts || t.elapsed().as_millis() < 1000) => PlaybackState::Playing,
            _ => PlaybackState::Stopped,
        }
    }
    fn instance_set_3d_position(&mut self, inst: InstanceHandle, x: f32, y: f32, z: f32) {
        if let Some(i) = self.instances.get_mut(&inst) { i.at = [x, y, z]; }
    }
    fn listener_3d(&mut self, index: i32, pos: [f32; 3], _vel: [f32; 3], _forward: [f32; 3], _up: [f32; 3]) {
        if index == 0 { self.listener = pos; }
    }
    fn load_sound(&mut self, path: &str, _looped: bool) -> SoundHandle {
        self.say(&format!("file {path}"));
        0
    }
    fn play_sound(&mut self, _sound: SoundHandle, _paused: bool) -> ChannelHandle {
        0
    }
    fn channel_set_volume(&mut self, _ch: ChannelHandle, _volume: f32) {}
    fn channel_set_pitch(&mut self, _ch: ChannelHandle, _pitch: f32) {}
    fn channel_set_mode(&mut self, _ch: ChannelHandle, _mode: u64) {}
    fn channel_set_paused(&mut self, _ch: ChannelHandle, _paused: bool) {}
    fn channel_is_playing(&mut self, _ch: ChannelHandle) -> bool {
        false
    }
    fn channel_stop(&mut self, _ch: ChannelHandle) {}
    fn master_channel_group_set_volume(&mut self, _volume: f32) {}
    fn get_bus(&mut self, path: &str) -> u64 {
        self.say(&format!("bus {path}"));
        1 + path.len() as u64
    }
    fn bus_set_paused(&mut self, bus: u64, paused: bool) {
        self.say(&format!("bus {bus} paused {paused}"));
    }
    fn bus_set_mute(&mut self, bus: u64, mute: bool) {
        self.say(&format!("bus {bus} mute {mute}"));
    }
    fn get_vca(&mut self, path: &str) -> u64 {
        self.say(&format!("vca {path}"));
        1 + path.len() as u64
    }
    fn vca_set_volume(&mut self, vca: u64, volume: f32) {
        self.say(&format!("vca {vca} volume {volume}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Clone, Default)]
    struct Paper(Rc<RefCell<Vec<u8>>>);

    impl Write for Paper {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.borrow_mut().write(b)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn what_would_be_heard_is_written_down() {
        let paper = Paper::default();
        let mut b = TraceBackend::new(Box::new(paper.clone()));
        let d = b.event_description("event:/Zombie/Voice/MaleA").unwrap();
        let i = b.create_event_instance(&d);
        b.instance_set_3d_position(i, 3.0, 4.0, 0.0);
        b.instance_set_parameter_by_name(i, "ZombieState", 3.0);
        assert!(b.instance_playback_state(i) == PlaybackState::Stopped);
        b.instance_start(i);
        assert!(b.instance_playback_state(i) == PlaybackState::Playing);
        b.instance_set_parameter_by_name(i, "ZombieState", 3.0);
        b.instance_set_parameter_by_name(i, "ZombieState", 5.0);
        b.instance_stop(i, true);
        let said = String::from_utf8(paper.0.borrow().clone()).unwrap();
        let lines: Vec<&str> = said.lines().map(|l| l[8..].trim()).collect();
        assert_eq!(lines, [
            "start 1 event:/Zombie/Voice/MaleA volume 1.00, 5.0 away: ZombieState 3",
            "1 event:/Zombie/Voice/MaleA: ZombieState 5",
            "stop 1 event:/Zombie/Voice/MaleA",
        ], "{said}");
    }
}
