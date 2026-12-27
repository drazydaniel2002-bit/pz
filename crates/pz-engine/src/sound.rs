//! `SoundManager` / `FMODManager.init` for the windowed client: the FMOD
//! Studio banks through the pz-audio studio, played on the system's
//! audio device.

pub(crate) mod ambient;
mod grid_power;
pub(crate) mod house_alarms;

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The same backend construction used by install, without starting a device.
/// Resolve each load against the live GameFs, including subsequent mod overrides.
fn backend_with_game_fs(
    studio: Arc<Mutex<pz_audio::studio::Studio>>,
    fs: Rc<RefCell<pz_fs::GameFs>>,
) -> pz_sound::studio_backend::StudioBackend {
    pz_sound::studio_backend::StudioBackend::new(studio)
        .with_file_resolver(move |path| fs.borrow().absolute_path(path).map(str::to_owned))
}

/// What the Vorbis samples need from the game's own FMOD library, which may
/// also be inside its jar.
fn setup_packets(game_dir: &Path, wanted: &std::collections::HashSet<u32>) -> pz_audio::vorbis_setup::SetupHeaders {
    let (mut setups, from) = pz_audio::vorbis_setup::SetupHeaders::find(game_dir, wanted);
    let mut from: Vec<String> = from.iter().map(|p| p.display().to_string()).collect();
    if !setups.has_all(wanted) {
        if let Ok(jar) = pz_classfile::Jar::open(game_dir.join("projectzomboid.jar")) {
            for name in jar.names().filter(|n| n.to_lowercase().contains("fmod") && !n.ends_with(".class")) {
                if jar.read(name).is_ok_and(|b| setups.add_from(&b, wanted)) {
                    from.push(name.to_string());
                }
            }
        }
    }
    let missing = wanted.iter().filter(|c| setups.get(**c).is_none()).count();
    println!("audio: {} of {} Vorbis setups from {}", wanted.len() - missing, wanted.len(), if from.is_empty() { "nowhere".into() } else { from.join(", ") });
    if missing > 0 {
        eprintln!("audio: {missing} Vorbis setups are not in the game's FMOD library: the sounds that use them stay silent");
    }
    setups
}

/// Volumes of the settings, each given to the sound manager when it changes
/// (`Core.setOption*Volume` calls it in the original).
#[derive(Default)]
pub(crate) struct OptionVolumes([Option<i32>; 4]);

impl OptionVolumes {
    pub(crate) fn follow(&mut self, core: &pz_core::core::Core, manager: &mut pz_sound::sound_manager::SoundManager, backend: &mut dyn pz_sound::backend::AudioBackend) {
        let now = [
            core.get_option_sound_volume(), core.get_option_music_volume(),
            core.get_option_ambient_volume(), core.get_option_vehicle_engine_volume(),
        ];
        for (i, v) in now.into_iter().enumerate() {
            if self.0[i].replace(v) == Some(v) { continue; }
            let volume = v as f32 / 10.0;
            match i {
                0 => manager.set_sound_volume(volume, backend),
                1 => manager.set_music_volume(volume, backend),
                2 => manager.set_ambient_volume(volume, backend),
                _ => manager.set_vehicle_engine_volume(volume, backend),
            }
        }
    }
}

/// Build the studio, start output and install the shared sound system.
/// Returns the output stream, which plays for as long as it is kept.
/// On failure the sound system stays silent and the error is returned.
pub fn install(game_dir: &Path, cache_dir: &Path, fs: Rc<RefCell<pz_fs::GameFs>>, core: &pz_core::core::Core) -> Result<Sound, String> {
    if core.sound_disabled {
        return Err("sound disabled".into());
    }
    let mut studio = pz_audio::studio::Studio::new(Default::default());
    for path in pz_audio::startup_bank_paths(game_dir) {
        // A single bank failure does not disable the other native banks.
        if let Err(error) = studio.load_bank(&path) {
            eprintln!("sound bank {}: {error}", path.display());
        }
    }
    println!("audio: {} ({})", studio.contents(), pz_audio::game_bank_dir(game_dir).display());
    studio.set_setups(setup_packets(game_dir, &studio.setups_wanted()));
    if let Err(error) = studio.decode_in_background() {
        eprintln!("audio: no decoding thread: {error}");
    }
    // What the music is made of, and what of the banks is not read.
    for line in studio.describe_event("event:/Music/Main") {
        println!("music: {line}");
    }
    println!("audio: not read: {:?}", studio.unread());
    let studio = Arc::new(Mutex::new(studio));
    let output = pz_audio::output::Output::start(studio.clone(), pz_jobs::raise_priority)?;
    println!("audio: playing on {:?}, {} Hz, {} channels, {:?}", output.device_name, output.device_rate, output.device_channels, output.device_format);
    let sound = Sound { output, studio: studio.clone(), said: Instant::now(), times: 0 };
    let backend = backend_with_game_fs(studio, fs.clone());
    let count = backend.parameter_count();
    install_system(Box::new(backend), count, cache_dir, fs, core);
    Ok(sound)
}

/// Writes in `file` every sound the game asks for, in place of playing it.
pub fn install_trace(file: &Path, cache_dir: &Path, fs: Rc<RefCell<pz_fs::GameFs>>, core: &pz_core::core::Core) -> std::io::Result<()> {
    let backend = pz_sound::trace_backend::TraceBackend::new(Box::new(std::fs::File::create(file)?));
    let count = backend.parameter_count();
    install_system(Box::new(backend), count, cache_dir, fs, core);
    Ok(())
}

fn install_system(backend: Box<dyn pz_sound::backend::AudioBackend>, count: usize, cache_dir: &Path, fs: Rc<RefCell<pz_fs::GameFs>>, core: &pz_core::core::Core) {
    let env = pz_sound::game_sounds::SoundEnv {
        server: false,
        client: false,
        debug: core.get_debug(),
        sound_disabled: false,
        advanced_sound_options: false,
        cache_dir: cache_dir.to_path_buf(),
    };
    let mut system = pz_sound::system::SoundSystem::new(backend, env, count);
    system.world = Box::new(pz_lua_api::bind_audio::GameEmitterWorld);
    system.rand_next = Box::new(pz_core::random::next);
    system.media_file_exists = Box::new(move |p| fs.borrow().absolute_path(p).is_some());
    let said = std::cell::Cell::new(0);
    system.sounds.set_log(Box::new(move |line| {
        said.set(said.get() + 1);
        if said.get() <= 25 { println!("sound: {line}"); }
    }));
    pz_lua_api::bind_audio::install_sound_system(Rc::new(RefCell::new(system)));
    scripts_loaded();
}

/// The sound that plays, and how it does, now and then, for the log.
pub struct Sound {
    output: pz_audio::output::Output,
    studio: Arc<Mutex<pz_audio::studio::Studio>>,
    said: Instant,
    times: u32,
}

impl Sound {
    /// Writes a line every few seconds after the start, then twice a minute.
    pub fn follow(&mut self) {
        let passed = self.said.elapsed();
        if passed < Duration::from_secs(if self.times < 4 { 10 } else { 30 }) || self.times > 400 {
            return;
        }
        self.said = Instant::now();
        self.times += 1;
        let health = self.output.health();
        let (events, voices, now) = {
            let mut studio = pz_audio::studio::hold(&self.studio);
            let (events, voices) = studio.playing();
            (events, voices, studio.now_playing())
        };
        println!(
            "audio: {events} events, {voices} voices, peak {:.1} dB, mixing {:.1} %, {} gaps, {} ms ahead",
            20.0 * health.peak.max(1e-6).log10(),
            100.0 * health.mixing / passed.as_secs_f32(),
            health.gaps,
            health.ahead,
        );
        for line in now.iter().take(40) { println!("audio:   {line}"); }
    }
}

/// `GameSounds.ScriptsLoaded()`, which `ScriptManager.Load` ends with: the
/// sounds of the scripts are what the game plays by name. Does nothing
/// without sound.
pub(crate) fn scripts_loaded() {
    let system = pz_lua_api::bind_audio::sound_system();
    let mut system = system.borrow_mut();
    let pz_sound::system::SoundSystem { backend, sounds, .. } = &mut *system;
    if sounds.env.sound_disabled { return; }
    let scripts: Vec<pz_sound::game_sounds::SoundRef> = pz_lua_api::bind_registry::shared_script_manager()
        .collection(pz_scripts::ScriptType::Sound).get_all_scripts().iter()
        .filter_map(|s| s.downcast::<pz_scripts::objects::models::GameSoundScript>()).collect();
    sounds.reset(backend.as_mut());
    sounds.missing_event_count = 0;
    let count = scripts.len();
    sounds.scripts_loaded(scripts, backend.as_mut(), &Vec::new);
    println!("audio: {count} sounds in the scripts, {} events not in the banks", sounds.missing_event_count);
}

/// Inputs sampled by the global music parameters on SoundManager.Update.
pub(super) fn music_inputs(core: &pz_core::core::Core) -> pz_sound::sound_manager::MusicInputs {
    use pz_lua_api::bind_players::{player, MAX_PLAYERS};
    use pz_sound::sound_manager::{MusicInputs, MusicPlayer};
    let players = (0..MAX_PLAYERS).map(|i| player(i).map(|chr| {
        let chr = chr.borrow();
        let stats = &chr.stats;
        MusicPlayer {
            dead: chr.is_dead(),
            asleep: chr.asleep,
            intensity: chr.player.music_intensity_events.intensity(),
            zombies_targeting: stats.music_zombies_targeting_nearby_moving
                + stats.music_zombies_targeting_distant_moving
                + stats.music_zombies_targeting_nearby_not_moving
                + stats.music_zombies_targeting_distant_not_moving,
            zombies_visible: stats.music_zombies_visible,
            threat: chr.player.music_threat_levels.intensity(),
        }
    })).collect();
    MusicInputs {
        music_action_style: core.get_option_music_action_style(),
        music_library: core.get_option_music_library(),
        music_volume_option: core.get_option_music_volume(),
        players,
    }
}

#[cfg(test)]
mod tests;
