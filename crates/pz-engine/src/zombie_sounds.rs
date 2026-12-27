//! What the horde sounds like: the voices of a few zombies near the players
//! (`ZombieVocalsManager`), their steps (`ZombieFootstepManager`), what they
//! beat on (`ZombieThumpManager`) and the rest of what they do.
//!
//! Each kind has so many places and no more, and they go to the nearest: a
//! horde of thousands asks for as many sounds as a dozen zombies do.

use std::time::{Duration, Instant};

use pz_characters::character::states::zombie::thump_sound;
use pz_characters::character::{SimContext, SimEvent};
use pz_lua_api::bind_character_sim::LuaGameCharacter;
use pz_sound::emitter::{Ctx, FmodSoundEmitter, ParentObject};
use pz_sound::world_emitters::EmitterRef;

/// `ZombieVocalsManager.SOUND_RANGE`, and the others'.
const VOICE_RANGE: f32 = 70.0;
const STEP_RANGE: f32 = 15.0;
const THUMP_RANGE: f32 = 70.0;
/// The rest: a body that falls, a fence climbed.
const NOISE_RANGE: f32 = 40.0;

/// How many voices, steps, blows and other noises there are at once.
const VOICES: usize = 20;
/// Voices on a processor of four threads or fewer, that has enough to do.
const FEW_VOICES: usize = 12;
const PLACES: [usize; 3] = [12, 10, 12];
/// As many as this start in one frame, of each kind.
const STARTS: usize = 3;

/// The zombies are looked through in so many frames, for who is near.
const FRAMES: usize = 15;
/// The voice of who died, or left, goes on this long.
const LAST_WORDS: Duration = Duration::from_millis(2500);
/// The emitters follow their owners this often, as the world's do.
const TICK: Duration = Duration::from_millis(30);

/// `ParameterZombieState.State`, in the game's order.
const STATES: [&str; 14] = [
    "Idle", "Eating", "SearchTarget", "LockTarget", "AttackScratch", "AttackLacerate", "AttackBite", "Hit", "Death",
    "Reanimate", "Pushed", "GettingUp", "Attack", "RunOver",
];
const DEATH: f32 = 8.0;

fn state(name: &str) -> f32 {
    STATES.iter().position(|s| *s == name).unwrap_or(0) as f32
}

/// What a zombie did that is heard, and where.
pub(crate) enum Noise {
    Step { at: [f32; 3], speed: f32 },
    Thump { at: [f32; 3], sound: &'static str, condition: f32 },
    Sound { at: [f32; 3], name: String, parameter: Option<(&'static str, f32)> },
}

impl Noise {
    fn at(&self) -> [f32; 3] {
        match self { Noise::Step { at, .. } | Noise::Thump { at, .. } | Noise::Sound { at, .. } => *at }
    }

    fn kind(&self) -> usize {
        match self { Noise::Step { .. } => 0, Noise::Thump { .. } => 1, Noise::Sound { .. } => 2 }
    }
}

/// Writes down what `z` did since `from`, the number of events there were
/// before its turn.
pub(crate) fn listen(sim: &crate::sim::FrameSim, from: usize, z: &mut LuaGameCharacter, out: &mut Vec<Noise>) {
    let at = [z.vars.x, z.vars.y, z.vars.z];
    let heard = |range: f32| sim.is_listener_in_range(at[0], at[1], range);
    if z.zombie.thump_flag != 0 {
        if let Some(sound) = thump_sound(z.zombie.thump_flag).filter(|_| heard(THUMP_RANGE)) {
            out.push(Noise::Thump { at, sound, condition: z.zombie.thump_condition });
        }
        z.zombie.thump_flag = 0;
    }
    let events = sim.events.borrow();
    for e in events.get(from..).unwrap_or_default() {
        match e {
            SimEvent::Footstep(gait) if heard(STEP_RANGE) => {
                let speed = match gait.as_str() { "sprint" => 5.0, "run" => 4.0, _ => 3.0 };
                out.push(Noise::Step { at, speed });
            }
            SimEvent::PlaySound(name) | SimEvent::EmitterPlaySound(name) if !name.is_empty() && heard(NOISE_RANGE) => {
                out.push(Noise::Sound { at, name: name.clone(), parameter: None });
            }
            SimEvent::ObstacleSound { name, parameter, value, .. } if heard(NOISE_RANGE) => {
                out.push(Noise::Sound { at, name: name.clone(), parameter: Some((parameter, *value)) });
            }
            _ => {}
        }
    }
}

struct Voice {
    zombie: i32,
    /// Where in the list it was last.
    index: usize,
    emitter: EmitterRef,
    handle: i64,
    state: f32,
    distance: f32,
    gone: Option<Instant>,
}

pub(crate) fn few_threads() -> bool {
    static FEW: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FEW.get_or_init(|| std::thread::available_parallelism().is_ok_and(|n| n.get() <= 4))
}

#[derive(Default)]
pub(crate) struct ZombieSounds {
    voices: Vec<Voice>,
    places: [Vec<EmitterRef>; 3],
    /// What was heard this frame.
    pub noises: Vec<Noise>,
    /// Who could speak, by distance, of the zombies looked at so far, and
    /// how many of them that is.
    near: Vec<(f32, i32, usize)>,
    looked: usize,
    ticked: Option<Instant>,
}

/// Square of the distance to the closest of the players, `INFINITY` without.
fn distance(players: &[[f32; 3]], at: [f32; 3]) -> f32 {
    players.iter().map(|p| {
        let [x, y, z] = [at[0] - p[0], at[1] - p[1], (at[2] - p[2]) * 3.0];
        x * x + y * y + z * z
    }).fold(f32::INFINITY, f32::min)
}

fn place(at: [f32; 3], e: &mut FmodSoundEmitter) {
    e.set_pos(at[0], at[1], at[2]);
}

impl ZombieSounds {
    /// Once a frame, after the zombies moved.
    pub fn update(&mut self, zombies: &mut [Box<LuaGameCharacter>], sim: &dyn SimContext) {
        let noises = std::mem::take(&mut self.noises);
        let sound = pz_lua_api::bind_audio::sound_system();
        let mut system = sound.borrow_mut();
        if system.sounds.env.sound_disabled { return; }
        let players: Vec<[f32; 3]> = crate::world_update::local_players().iter().flatten()
            .map(|p| { let p = p.borrow(); [p.vars.x, p.vars.y, p.vars.z] }).collect();
        let new_emitter = |system: &pz_sound::system::SoundSystem| {
            let e = system.world_emitters.new_emitter();
            e.borrow_mut().parent = ParentObject::MovingObject;
            e
        };
        let chosen = self.choose(zombies, &players);
        for (index, zombie) in chosen {
            let z = &mut zombies[index];
            let name = z.voice_sound_name(sim);
            let emitter = new_emitter(&system);
            let state = state(z.zombie.sound_state);
            let at = [z.vars.x, z.vars.y, z.vars.z];
            let handle = system.with_world_emitters(|_, ctx| {
                let mut e = emitter.borrow_mut();
                place(at, &mut e);
                let handle = e.play_sound_impl(&name, ParentObject::None, ctx);
                e.set_parameter_value_by_name(handle, "ZombieState", state, ctx);
                e.tick(ctx);
                handle
            });
            self.voices.push(Voice { zombie, index, emitter, handle, state, distance: 0.0, gone: None });
        }
        self.make(noises, &players, |system| new_emitter(system), &mut system);
        let due = self.ticked.is_none_or(|t| t.elapsed() >= TICK);
        if due { self.ticked = Some(Instant::now()); }
        system.with_world_emitters(|_, ctx| {
            self.follow(zombies, &players, ctx, due);
            if due {
                for e in self.places.iter().flatten() {
                    let mut e = e.borrow_mut();
                    if !e.is_empty() { e.tick(ctx); }
                }
            }
        });
    }

    /// Looks at some more of the zombies, and after all of them tells who
    /// begins to speak: where in the list, and its id.
    fn choose(&mut self, zombies: &[Box<LuaGameCharacter>], players: &[[f32; 3]]) -> Vec<(usize, i32)> {
        let from = self.looked.min(zombies.len());
        let to = (from + zombies.len() / FRAMES + 1).min(zombies.len());
        for (index, z) in zombies[from..to].iter().enumerate() {
            let d = distance(players, [z.vars.x, z.vars.y, z.vars.z]);
            if d > VOICE_RANGE * VOICE_RANGE || z.is_dead() || z.zombie.fake_dead { continue; }
            // Who is after someone is heard before who wanders.
            let d = if z.vars.target.is_some() { d * 0.5 } else { d };
            self.near.push((d, z.id, from + index));
        }
        self.looked = to;
        if to < zombies.len() { return Vec::new(); }
        self.looked = 0;
        let voices = if few_threads() { FEW_VOICES } else { VOICES };
        let mut near = std::mem::take(&mut self.near);
        // Who speaks keeps its voice unless another is much closer.
        for n in near.iter_mut().filter(|n| self.voices.iter().any(|v| v.zombie == n.1 && v.gone.is_none())) { n.0 *= 0.6; }
        if near.len() > voices {
            near.select_nth_unstable_by(voices - 1, |a, b| a.0.total_cmp(&b.0));
            near.truncate(voices);
        }
        // Who died is not among them, and has something to say yet.
        let died = |v: &Voice| !zombies.get(v.index).is_some_and(|z| z.id == v.zombie && !z.is_dead());
        for v in self.voices.iter_mut().filter(|v| v.gone.is_none() && !near.iter().any(|n| n.1 == v.zombie)) {
            if !died(v) { v.gone = Some(Instant::now()); }
        }
        let free = voices.saturating_sub(self.voices.iter().filter(|v| v.gone.is_none()).count());
        near.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        near.iter().filter(|n| !self.voices.iter().any(|v| v.zombie == n.1)).take(free).map(|n| (n.2, n.1)).collect()
    }

    /// The voices go where their zombies are, and say what they do.
    fn follow(&mut self, zombies: &[Box<LuaGameCharacter>], players: &[[f32; 3]], ctx: &mut Ctx, due: bool) {
        self.voices.retain_mut(|v| {
            let mut e = v.emitter.borrow_mut();
            if v.gone.is_none() {
                let index = Some(v.index).filter(|&i| zombies.get(i).is_some_and(|z| z.id == v.zombie))
                    .or_else(|| zombies.iter().position(|z| z.id == v.zombie));
                let now = match index {
                    Some(i) => {
                        let z = &zombies[i];
                        v.index = i;
                        let at = [z.vars.x, z.vars.y, z.vars.z];
                        v.distance = distance(players, at);
                        place(at, &mut e);
                        state(z.zombie.sound_state)
                    }
                    // A body by now, unless it was left far behind.
                    None => {
                        v.gone = Some(Instant::now());
                        if v.distance < 40.0 * 40.0 { DEATH } else { v.state }
                    }
                };
                if now != v.state {
                    v.state = now;
                    e.set_parameter_value_by_name(v.handle, "ZombieState", now, ctx);
                }
            }
            // One that is no longer chosen stops at once; who died ends what
            // it was saying.
            if v.gone.is_some_and(|t| v.state != DEATH || t.elapsed() > LAST_WORDS) {
                e.stop_all(ctx);
                return false;
            }
            if due && !e.is_empty() { e.tick(ctx); }
            // What does not go on for ever has said it all.
            !e.is_empty() || v.gone.is_none()
        });
    }

    /// The steps, blows and the rest: the nearest, where there is a place.
    fn make(&mut self, mut noises: Vec<Noise>, players: &[[f32; 3]],
        new_emitter: impl Fn(&pz_sound::system::SoundSystem) -> EmitterRef, system: &mut pz_sound::system::SoundSystem) {
        if noises.is_empty() { return; }
        noises.sort_by_cached_key(|n| distance(players, n.at()).to_bits());
        let mut started = [0; 3];
        for noise in noises {
            let kind = noise.kind();
            if started[kind] == STARTS { continue; }
            let free = self.places[kind].iter().find(|e| e.borrow().is_empty()).cloned().or_else(|| {
                if self.places[kind].len() == PLACES[kind] { return None; }
                let e = new_emitter(system);
                self.places[kind].push(e.clone());
                Some(e)
            });
            let Some(e) = free else { continue };
            started[kind] += 1;
            let at = noise.at();
            let (name, told): (&str, Vec<(&str, f32)>) = match &noise {
                Noise::Step { speed, .. } => ("ZombieFootstepsCombined", pz_lua_api::bind_eat::step_parameters(at, players, *speed)),
                Noise::Thump { sound, condition, .. } => (sound, vec![("ObjectCondition", *condition)]),
                Noise::Sound { name, parameter, .. } => (name, parameter.iter().copied().collect()),
            };
            system.with_world_emitters(|_, ctx| {
                let mut e = e.borrow_mut();
                place(at, &mut e);
                let handle = e.play_sound_impl(name, ParentObject::None, ctx);
                for (parameter, value) in told { e.set_parameter_value_by_name(handle, parameter, value, ctx); }
                e.tick(ctx);
            });
        }
    }

    /// Before the world goes.
    pub fn stop(&mut self) {
        let all = std::mem::take(self);
        pz_lua_api::bind_audio::sound_system().borrow_mut().with_world_emitters(|_, ctx| {
            for e in all.voices.iter().map(|v| &v.emitter).chain(all.places.iter().flatten()) { e.borrow_mut().stop_all(ctx); }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pz_characters::character::CharacterKind;

    fn crowd(at: &[f32]) -> Vec<Box<LuaGameCharacter>> {
        let sm = pz_lua_api::bind_registry::shared_script_manager();
        at.iter().enumerate().map(|(i, &x)| {
            let mut z = LuaGameCharacter::new(&sm, CharacterKind::Zombie);
            (z.id, z.health, z.vars.x) = (100 + i as i32, 1.0, x);
            Box::new(z)
        }).collect()
    }

    /// Every zombie is looked at within so many frames, and then it is known.
    fn chosen(sounds: &mut ZombieSounds, zombies: &[Box<LuaGameCharacter>]) -> Vec<i32> {
        (0..=FRAMES).map(|_| sounds.choose(zombies, &[[0.0; 3]])).find(|c| !c.is_empty()).unwrap_or_default().iter().map(|c| c.1).collect()
    }

    #[test]
    fn the_nearest_zombies_of_a_horde_speak() {
        let many: Vec<f32> = (0..3000).map(|i| 1.0 + ((i * 7) % 3000) as f32 * 0.05).collect();
        let mut zombies = crowd(&many);
        zombies[0].health = 0.0;
        let mut sounds = ZombieSounds::default();
        let who = chosen(&mut sounds, &zombies);
        let most = if few_threads() { FEW_VOICES } else { VOICES };
        assert_eq!(who.len(), most, "as many as there are voices, however many they are");
        let at = |id: i32| many[(id - 100) as usize];
        assert!(who.iter().all(|&id| at(id) <= 1.0 + (most + 1) as f32 * 0.05), "{who:?}");
        assert!(!who.contains(&100), "the dead say nothing");
        assert!(chosen(&mut ZombieSounds::default(), &crowd(&[VOICE_RANGE + 1.0])).is_empty(), "too far");
        // Who is after someone is heard before one a little nearer.
        let mut two = crowd(&[10.0, 12.0]);
        two[1].vars.target = Some(1);
        assert_eq!(chosen(&mut ZombieSounds::default(), &two), [101, 100]);
    }
}
