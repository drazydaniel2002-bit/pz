//! [`AudioBackend`] over `pz-audio`'s studio. The studio is shared with the
//! output thread, so calls take its lock briefly.
//!
//! Parameter descriptions get FMODManager's global indices: in the order
//! names are first seen while walking every event (paths sorted), which is
//! only used to index per-parameter tables.

use crate::backend::{
    AudioBackend, ChannelHandle, EventDescription, InstanceHandle, ParameterDescription, PlaybackState, MODE_2D, MODE_3D,
    MODE_LOOP_NORMAL,
};
use pz_audio::channels::Channels;
use pz_audio::reader::Guid;
use pz_audio::studio::{self, Studio};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

pub struct StudioBackend {
    pub studio: Arc<Mutex<Studio>>,
    descriptions: HashMap<String, Option<Rc<EventDescription>>>,
    parameters: HashMap<String, ParameterDescription>,
    guids: HashMap<u64, Guid>,
    /// FMODManager's resolved-path cache. The first load determines looping.
    /// A resolved file that failed to load is retained as 0.
    sounds: HashMap<String, u64>,
    /// Current `ZomboidFileSystem.getAbsolutePath` authority, called before cache lookup.
    resolve: Box<dyn Fn(&str) -> Option<String>>,
}

fn state(s: studio::PlaybackState) -> PlaybackState {
    match s {
        studio::PlaybackState::Playing => PlaybackState::Playing,
        studio::PlaybackState::Sustaining => PlaybackState::Sustaining,
        studio::PlaybackState::Stopped => PlaybackState::Stopped,
        studio::PlaybackState::Starting => PlaybackState::Starting,
        studio::PlaybackState::Stopping => PlaybackState::Stopping,
    }
}

/// Instance handles are the studio's ids plus one (0 means none).
fn id(h: InstanceHandle) -> Option<usize> {
    (h > 0).then(|| h as usize - 1)
}

/// What stands for an object's address.
fn address(g: &Guid) -> u64 {
    u64::from_le_bytes(g.0[0..8].try_into().unwrap()) | 1
}

impl StudioBackend {
    /// A bus or VCA by its path; 0 if there is none.
    fn mixer_object(&mut self, path: &str) -> u64 {
        let Some(g) = self.studio.lock().unwrap().mixer_object(path) else { return 0 };
        self.guids.insert(address(&g), g);
        address(&g)
    }

    pub fn new(studio: Arc<Mutex<Studio>>) -> Self {
        let mut b = StudioBackend {
            studio,
            descriptions: HashMap::new(),
            parameters: HashMap::new(),
            guids: HashMap::new(),
            sounds: HashMap::new(),
            resolve: Box::new(|_| None),
        };
        b.index_parameters();
        b
    }

    /// FMODManager's `parameterDescriptionMap`.
    fn index_parameters(&mut self) {
        let s = self.studio.lock().unwrap();
        for path in s.event_paths() {
            let Some(g) = s.event_by_path(&path) else { continue };
            let Some(info) = s.event_info(&g) else { continue };
            for p in info.parameters {
                let n = self.parameters.len();
                self.parameters.entry(p.name.clone()).or_insert(ParameterDescription {
                    name: p.name,
                    id: p.id,
                    minimum: p.minimum,
                    maximum: p.maximum,
                    default: p.default,
                    kind: p.kind as i32,
                    flags: p.flags,
                    global_index: n,
                });
            }
        }
    }

    /// Install the current `ZomboidFileSystem.getAbsolutePath` authority.
    /// Without one, loose paths are unresolved; there is no working-directory fallback.
    /// Keep its String result unchanged as the native cache key.
    pub fn with_file_resolver(mut self, f: impl Fn(&str) -> Option<String> + 'static) -> Self {
        self.resolve = Box::new(f);
        self
    }

    fn channel(&mut self, ch: ChannelHandle, f: impl FnOnce(&mut Channels, u64)) {
        if ch != 0 {
            f(&mut self.studio.lock().unwrap().channels, ch - 1);
        }
    }

    /// `FMODManager.getParameterCount()`.
    pub fn parameter_count(&self) -> usize {
        self.parameters.len()
    }

    /// Every event path (`FMODManager.getEventPathList()`).
    pub fn event_paths(&self) -> Vec<String> {
        self.studio.lock().unwrap().event_paths()
    }
}

impl AudioBackend for StudioBackend {
    fn event_description(&mut self, path: &str) -> Option<Rc<EventDescription>> {
        if let Some(d) = self.descriptions.get(&path.to_lowercase()) {
            return d.clone();
        }
        let s = self.studio.lock().unwrap();
        let d = s.event_by_path(path).and_then(|g| {
            let info = s.event_info(&g)?;
            let address = address(&g);
            self.guids.insert(address, g);
            Some(Rc::new(EventDescription {
                address,
                path: info.path,
                length_ms: info.length_ms as i32,
                is_3d: info.is_3d,
                is_oneshot: info.is_oneshot,
                has_sustain_points: false,
                max_distance: info.max_distance,
                parameters: info.parameters.iter().filter_map(|p| self.parameters.get(&p.name).cloned()).collect(),
            }))
        });
        drop(s);
        self.descriptions.insert(path.to_lowercase(), d.clone());
        d
    }

    fn parameter_description(&mut self, name: &str) -> Option<ParameterDescription> {
        self.parameters.get(name).cloned()
    }

    fn create_event_instance(&mut self, desc: &EventDescription) -> InstanceHandle {
        let Some(g) = self.guids.get(&desc.address).copied() else { return -1 };
        match self.studio.lock().unwrap().create_instance(g) {
            Some(i) => i as i64 + 1,
            None => -1,
        }
    }

    fn instance_set_volume(&mut self, inst: InstanceHandle, volume: f32) {
        if let Some(i) = id(inst) {
            self.studio.lock().unwrap().set_volume(i, volume);
        }
    }

    fn instance_set_parameter_by_name(&mut self, inst: InstanceHandle, name: &str, value: f32) {
        if let Some(i) = id(inst) {
            self.studio.lock().unwrap().set_parameter_by_name(i, name, value);
        }
    }

    fn instance_start(&mut self, inst: InstanceHandle) {
        if let Some(i) = id(inst) {
            self.studio.lock().unwrap().start(i);
        }
    }

    fn instance_stop(&mut self, inst: InstanceHandle, immediate: bool) {
        if let Some(i) = id(inst) {
            self.studio.lock().unwrap().stop(i, immediate);
        }
    }

    fn instance_release(&mut self, inst: InstanceHandle) {
        if let Some(i) = id(inst) {
            self.studio.lock().unwrap().release(i);
        }
    }

    fn instance_playback_state(&mut self, inst: InstanceHandle) -> PlaybackState {
        id(inst).map_or(PlaybackState::Stopped, |i| state(self.studio.lock().unwrap().state(i)))
    }

    fn load_event_sample_data(&mut self, desc: &EventDescription) {
        if let Some(g) = self.guids.get(&desc.address) {
            self.studio.lock().unwrap().load_sample_data(g);
        }
    }

    fn get_bus(&mut self, path: &str) -> u64 {
        self.mixer_object(path)
    }

    fn bus_set_mute(&mut self, bus: u64, mute: bool) {
        if let Some(g) = self.guids.get(&bus) {
            self.studio.lock().unwrap().set_bus_mute(*g, mute);
        }
    }

    fn bus_set_paused(&mut self, bus: u64, paused: bool) {
        if let Some(g) = self.guids.get(&bus) {
            self.studio.lock().unwrap().set_bus_paused(*g, paused);
        }
    }

    fn get_vca(&mut self, path: &str) -> u64 {
        self.mixer_object(path)
    }

    fn vca_set_volume(&mut self, vca: u64, volume: f32) {
        if let Some(g) = self.guids.get(&vca) {
            self.studio.lock().unwrap().set_vca_volume(*g, volume);
        }
    }

    fn listener_3d(&mut self, index: i32, pos: [f32; 3], _vel: [f32; 3], forward: [f32; 3], up: [f32; 3]) {
        if index == 0 {
            self.studio.lock().unwrap().set_listener(pos, forward, up);
        }
    }

    /// `FMODManager.loadSound`: resolve first, then consult the resolved String cache.
    fn load_sound(&mut self, path: &str, looped: bool) -> u64 {
        let Some(resolved) = (self.resolve)(path) else { return 0 };
        if let Some(&h) = self.sounds.get(&resolved) {
            return h;
        }
        let file = std::fs::read(&resolved).ok()
            .and_then(|b| pz_audio::sound_file::decode(&b).ok());
        let h = match file {
            // The native createSound modes are 16 or 18: both include FMOD_3D.
            Some(f) => self.studio.lock().unwrap().channels.add_sound(f, looped, true) as u64 + 1,
            None => 0,
        };
        self.sounds.insert(resolved, h);
        h
    }
    fn play_sound(&mut self, sound: u64, paused: bool) -> ChannelHandle {
        if sound == 0 {
            return 0;
        }
        self.studio.lock().unwrap().channels.play(sound as usize - 1, paused).map_or(0, |c| c + 1)
    }
    fn channel_set_volume(&mut self, ch: ChannelHandle, volume: f32) {
        self.channel(ch, |c, i| c.set_volume(i, volume));
    }
    fn channel_set_pitch(&mut self, ch: ChannelHandle, pitch: f32) {
        self.channel(ch, |c, i| c.set_pitch(i, pitch));
    }
    fn channel_set_mode(&mut self, ch: ChannelHandle, mode: u64) {
        self.channel(ch, |c, i| {
            if mode & MODE_LOOP_NORMAL != 0 {
                c.set_looped(i, true);
            }
            if mode & MODE_2D != 0 {
                c.set_3d(i, false);
            }
            if mode & MODE_3D != 0 {
                c.set_3d(i, true);
            }
        });
    }
    fn channel_set_paused(&mut self, ch: ChannelHandle, paused: bool) {
        self.channel(ch, |c, i| c.set_paused(i, paused));
    }
    fn channel_is_playing(&mut self, ch: ChannelHandle) -> bool {
        ch != 0 && self.studio.lock().unwrap().channels.is_playing(ch - 1)
    }
    fn channel_stop(&mut self, ch: ChannelHandle) {
        self.channel(ch, |c, i| c.stop(i));
    }
    fn master_channel_group_set_volume(&mut self, volume: f32) {
        self.studio.lock().unwrap().channels.master_volume = Some(volume);
    }
    fn master_channel_group_stop(&mut self) {
        self.studio.lock().unwrap().stop_all();
    }
    fn channel_set_non_bank_group(&mut self, ch: ChannelHandle) {
        self.channel(ch, |c, i| c.set_non_bank(i));
    }
    fn non_bank_group_set_paused(&mut self, paused: bool) {
        self.studio.lock().unwrap().channels.non_bank_paused = paused;
    }
    fn channel_set_3d_attributes(&mut self, ch: ChannelHandle, pos: [f32; 3], _vel: [f32; 3]) {
        self.channel(ch, |c, i| c.set_position(i, pos));
    }
    fn channel_set_3d_level(&mut self, ch: ChannelHandle, level: f32) {
        self.channel(ch, |c, i| c.set_3d_level(i, level));
    }
    fn channel_set_3d_min_max_distance(&mut self, ch: ChannelHandle, min: f32, max: f32) {
        self.channel(ch, |c, i| c.set_min_max_distance(i, min, max));
    }
    fn channel_position_ms(&mut self, ch: ChannelHandle) -> u32 {
        if ch == 0 {
            return 0;
        }
        self.studio.lock().unwrap().channels.position_ms(ch - 1)
    }

    fn instance_set_parameter_by_id(&mut self, inst: InstanceHandle, pid: (u32, u32), value: f32) {
        if let Some(i) = id(inst) {
            self.studio.lock().unwrap().set_parameter_by_id(i, pid, value);
        }
    }

    fn system_set_parameter_by_id(&mut self, pid: (u32, u32), value: f32) {
        self.studio.lock().unwrap().set_global_parameter_by_id(pid, value);
    }

    fn instance_set_property(&mut self, inst: InstanceHandle, property: i32, value: f32) {
        let Some(i) = id(inst) else { return };
        let mut s = self.studio.lock().unwrap();
        match property {
            crate::backend::EVENT_PROPERTY_MINIMUM_DISTANCE => s.set_distance_override(i, Some(value), None),
            crate::backend::EVENT_PROPERTY_MAXIMUM_DISTANCE => s.set_distance_override(i, None, Some(value)),
            _ => {}
        }
    }

    fn instance_watch_timeline_markers(&mut self, handle: InstanceHandle) {
        if let Some(id) = id(handle) {
            self.studio.lock().unwrap().watch_timeline_markers(id);
        }
    }

    fn take_timeline_markers(&mut self) -> Vec<(InstanceHandle, String, i32)> {
        self.studio.lock().unwrap().take_timeline_markers().into_iter()
            .map(|(id, name, ms)| (id as InstanceHandle + 1, name, ms)).collect()
    }

    fn instance_timeline_position(&mut self, inst: InstanceHandle) -> i64 {
        id(inst).map_or(0, |i| self.studio.lock().unwrap().timeline_position_ms(i))
    }

    fn instance_set_timeline_position(&mut self, inst: InstanceHandle, ms: i32) {
        if let Some(i) = id(inst) {
            self.studio.lock().unwrap().set_timeline_position_ms(i, ms);
        }
    }

    fn instance_set_3d_position(&mut self, inst: InstanceHandle, x: f32, y: f32, z: f32) {
        if let Some(i) = id(inst) {
            self.studio.lock().unwrap().set_position(i, [x, y, z]);
        }
    }
}
