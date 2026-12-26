//! What the animals say by themselves: the sounds of the breed that have an
//! interval, for the ones near a player.

use std::collections::HashMap;
use std::time::Instant;

use pz_characters::pz_animals::BreedSound;

use super::LiveAnimals;
use crate::bind_character_sim::LuaGameCharacter;

/// From how far the players could hear one, in squares.
const HEARD_FROM: f32 = 40.0;
/// From which stress on it sounds like it.
const STRESSED: f32 = 50.0;

#[derive(Default)]
pub struct Voices {
    last: Option<Instant>,
    /// Seconds until each one is heard again.
    left: HashMap<i32, f32>,
}

impl Voices {
    /// The seconds since the last time, few after a pause.
    fn passed(&mut self) -> f32 {
        let now = Instant::now();
        let before = self.last.replace(now).unwrap_or(now);
        now.duration_since(before).as_secs_f32().min(0.25)
    }
}

/// The sound an animal makes now and then, for what it is doing.
fn sound_of(a: &LuaGameCharacter) -> Option<&BreedSound> {
    let animal = &a.animal_fields()?.animal;
    let breed = animal.breed()?;
    let timed = |id: &str| breed.sound(id).filter(|s| s.is_interval_valid() && s.sound_name.is_some());
    let moving = a.vars.next_x != a.vars.x || a.vars.next_y != a.vars.y;
    (animal.stress_level > STRESSED)
        .then(|| timed("stressed"))
        .flatten()
        .or_else(|| moving.then(|| timed("idle_walk")).flatten())
        .or_else(|| timed("idle"))
}

/// Seconds between two of them.
fn pause(s: &BreedSound) -> f32 {
    let (min, max) = (s.interval_min.max(1), s.interval_max.max(1));
    (min + pz_core::random::next(max - min + 1)) as f32
}

/// The animals make themselves heard. `players` is where the players are.
pub fn update(live: &LiveAnimals, players: &[(f32, f32)]) {
    let mut voices = live.voices.borrow_mut();
    let passed = voices.passed();
    let mut now = Vec::new();
    let mut left = HashMap::with_capacity(voices.left.len());
    for a in live.list() {
        let Ok(a) = a.try_borrow() else { continue };
        let (x, y) = (a.vars.x, a.vars.y);
        let heard = players.iter().any(|(px, py)| (px - x).hypot(py - y) < HEARD_FROM);
        if !heard || a.health <= 0.0 {
            continue;
        }
        let Some(sound) = sound_of(&a) else { continue };
        // Of a herd that arrives not all speak at once.
        let due = voices.left.get(&a.id).copied().unwrap_or_else(|| pause(sound) * pz_core::random::next(100) as f32 / 100.0);
        let due = due - passed;
        if due > 0.0 {
            left.insert(a.id, due);
            continue;
        }
        left.insert(a.id, pause(sound));
        now.extend(sound.sound_name.clone().map(|name| (name, [x, y, a.vars.z])));
    }
    voices.left = left;
    drop(voices);
    for (name, at) in now {
        crate::bind_audio::sound_system().borrow_mut().play_world_clip(&name, at, true);
    }
}
