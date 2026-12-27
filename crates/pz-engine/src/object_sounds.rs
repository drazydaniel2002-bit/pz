//! What the things of the world sound like while nobody touches them
//! (`ObjectAmbientEmitters`): fridges that hum, street lights and neon signs,
//! machines, clocks, a tap that drips, trees and tents in the wind, and the
//! outside through a door or a window.
//!
//! The chunks near the players are looked through one each frame, and only
//! the nearest things get a place.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use pz_sound::emitter::{Ctx, ParentObject};
use pz_sound::world_emitters::EmitterRef;
use pz_world::objects::{IsoObject, ObjectKind};
use pz_world::sprite::IsoSpriteManager;
use pz_world::IsoGridSquare;

type Pos = (i32, i32, i32);

/// Heard this far, in tiles, and this many levels up or down.
const RANGE: f32 = 20.0;
const LEVELS: i32 = 1;
/// So many at once, and so many of the same: a supermarket is a wall of
/// fridges.
const PLACES: usize = 10;
const FEW_PLACES: usize = 6;
const ALIKE: usize = 3;
/// How often it is decided who has a place.
const CHOICE: Duration = Duration::from_millis(250);

/// What makes a thing go quiet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Needs {
    Nothing,
    Power,
    /// Power, and the switch on; a street light, only at night.
    Light { street: bool },
}

#[derive(Clone, Debug, PartialEq)]
struct Source {
    at: Pos,
    /// Where on its square it is: a window is on the edge.
    offset: [f32; 2],
    sound: String,
    needs: Needs,
    /// Its `Open` parameter, for a door or a window.
    open: Option<bool>,
}

struct Playing {
    at: Pos,
    sound: String,
    emitter: EmitterRef,
    handle: i64,
    open: Option<bool>,
}

#[derive(Default)]
pub(crate) struct ObjectSounds {
    chunks: HashMap<(i32, i32), Vec<Source>>,
    /// The next of the chunks around the players to look through.
    next: usize,
    playing: Vec<Playing>,
    chosen: Option<Instant>,
}

/// The same thing always makes the same choice: one of `n`.
fn pick(at: Pos, n: u32) -> u32 {
    let h = (at.0 as u32).wrapping_mul(0x9E37_79B1) ^ (at.1 as u32).wrapping_mul(0x85EB_CA77) ^ (at.2 as u32).wrapping_mul(0xC2B2_AE3D);
    ((h ^ (h >> 15)).wrapping_mul(0x2C1B_3C6D) >> 8) % n.max(1)
}

/// What needs no power among the sounds the tiles name.
fn unpowered(sound: &str) -> bool {
    ["Clock", "Fountain", "Tent", "WaterTower", "Radiator", "Tree"].iter().any(|n| sound.contains(n))
}

/// The sounds of one thing.
fn sources(at: Pos, sq: &IsoGridSquare, o: &IsoObject, m: &IsoSpriteManager,
    outside: &dyn Fn(Pos) -> Option<bool>, out: &mut Vec<Source>) {
    let mut add = |sound: &str, needs, offset, open| {
        out.push(Source { at, offset, sound: sound.to_string(), needs, open });
    };
    let middle = [0.5, 0.5];
    let edge = match &o.kind {
        ObjectKind::Window(w) => Some((w.north, "WindowAmbiance", w.open || w.destroyed || w.glass_removed)),
        ObjectKind::Door(d) => Some((d.north, "DoorAmbiance", d.open)),
        _ => None,
    };
    if let Some((north, sound, open)) = edge {
        // Between the inside and the outside.
        let there = if north { (at.0, at.1 - 1, at.2) } else { (at.0 - 1, at.1, at.2) };
        if outside(there).unwrap_or(true) != sq.is_exterior(m) {
            add(sound, Needs::Nothing, if north { [0.5, 0.0] } else { [0.0, 0.5] }, Some(open));
        }
        return;
    }
    if matches!(o.kind, ObjectKind::Tree(_)) {
        if pick(at, 40) == 0 { add("TreeAmbiance", Needs::Nothing, middle, None); }
        return;
    }
    if o.container_types().iter().any(|t| matches!(t.as_deref(), Some("fridge" | "freezer"))) {
        let hum = ["FridgeHumA", "FridgeHumB", "FridgeHumC", "FridgeHumD", "FridgeHumE", "FridgeHumF"][pick(at, 6) as usize];
        add(hum, Needs::Power, middle, None);
    }
    if matches!(o.sprite, pz_world::objects::ObjectSprite::ArchiveUnmanaged(_)) { return; }
    let Ok(Some(sprite)) = o.sprite.try_read(m) else { return };
    if sprite.name.as_deref().is_some_and(|n| n.starts_with("camping_01")) && matches!(sprite.tile_sheet_index, 0 | 3) {
        add("TentAmbiance", Needs::Nothing, middle, None);
    }
    if m.tables.flag_from_string("waterPiped").is_some_and(|f| sprite.properties.has(f)) && pick(at, 15) == 0 {
        add("WaterDrip", Needs::Nothing, middle, None);
    }
    let Some(sound) = sprite.properties.get(&m.alias, "AmbientSound") else { return };
    let needs = match &o.kind {
        ObjectKind::LightSwitch(l) if !l.activated => return,
        ObjectKind::LightSwitch(l) => Needs::Light { street: l.street_light },
        _ if sound == "StreetLightAmbiance" => Needs::Light { street: true },
        _ if unpowered(&sound) => Needs::Nothing,
        _ => Needs::Power,
    };
    add(&sound, needs, middle, None);
}

/// The square of how far `s` is from the closest player: `None` out of
/// hearing.
fn distance(players: &[[f32; 3]], s: &Source) -> Option<f32> {
    players.iter().filter(|p| (s.at.2 - p[2].floor() as i32).abs() <= LEVELS).map(|p| {
        let (x, y) = (s.at.0 as f32 + s.offset[0] - p[0], s.at.1 as f32 + s.offset[1] - p[1]);
        // Another floor is further than it looks.
        x * x + y * y + (s.at.2 as f32 - p[2]).powi(2) * 9.0
    }).filter(|d| *d <= RANGE * RANGE).min_by(f32::total_cmp)
}

/// Who gets a place: the nearest that sound, not too many alike. One that
/// already has it keeps it unless another is clearly nearer.
fn choose<'a>(all: impl Iterator<Item = &'a Source>, places: usize, players: &[[f32; 3]], has: impl Fn(&Source) -> bool,
    mut sounds: impl FnMut(&Source) -> bool) -> Vec<&'a Source> {
    let mut near: Vec<(f32, &Source)> = all.filter_map(|s| {
        distance(players, s).map(|d| (if has(s) { d * 0.7 } else { d }, s))
    }).collect();
    near.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.at.cmp(&b.1.at)));
    let mut chosen: Vec<&Source> = Vec::new();
    for (_, s) in near {
        if chosen.len() == places { break; }
        // The hums of the fridges are six.
        let family = |s: &Source| s.sound.trim_end_matches(|c: char| ('A'..='F').contains(&c)).to_string();
        if chosen.iter().filter(|c| family(c) == family(s)).count() < ALIKE && sounds(s) { chosen.push(s); }
    }
    chosen
}

impl ObjectSounds {
    /// Once a frame. `powered` says if there is electricity somewhere.
    pub fn update(&mut self, sprites: &Rc<RefCell<IsoSpriteManager>>, night: bool, powered: impl Fn(Pos) -> bool) {
        if pz_lua_api::bind_audio::sound_system().borrow().sounds.env.sound_disabled { return; }
        let players: Vec<[f32; 3]> = crate::world_update::local_players().iter().flatten()
            .map(|p| { let p = p.borrow(); [p.vars.x, p.vars.y, p.vars.z] }).collect();
        self.look(&players, &sprites.borrow());
        if self.chosen.is_some_and(|t| t.elapsed() < CHOICE) { return; }
        self.chosen = Some(Instant::now());
        let playing = &self.playing;
        let mut power: HashMap<Pos, bool> = HashMap::new();
        let chosen = choose(self.chunks.values().flatten(), if crate::zombie_sounds::few_threads() { FEW_PLACES } else { PLACES }, &players,
            |s| playing.iter().any(|p| p.at == s.at && p.sound == s.sound),
            |s| match s.needs {
                Needs::Nothing => true,
                Needs::Light { street: true } if !night => false,
                _ => *power.entry(s.at).or_insert_with(|| powered(s.at)),
            });
        let sound = pz_lua_api::bind_audio::sound_system();
        let mut system = sound.borrow_mut();
        let mut new = Vec::new();
        for s in &chosen {
            if !self.playing.iter().any(|p| p.at == s.at && p.sound == s.sound) {
                new.push(((*s).clone(), system.world_emitters.new_emitter()));
            }
        }
        system.with_world_emitters(|_, ctx| {
            self.playing.retain_mut(|p| {
                let now = chosen.iter().find(|s| s.at == p.at && s.sound == p.sound);
                let mut e = p.emitter.borrow_mut();
                let Some(now) = now else { e.stop_all(ctx); return false; };
                if now.open != p.open {
                    p.open = now.open;
                    open(&mut e, p.handle, p.open, ctx);
                }
                e.tick(ctx);
                true
            });
            for (s, emitter) in new {
                let handle = {
                    let mut e = emitter.borrow_mut();
                    e.set_pos(s.at.0 as f32 + s.offset[0], s.at.1 as f32 + s.offset[1], s.at.2 as f32);
                    let handle = e.play_sound_impl(&s.sound, ParentObject::None, ctx);
                    open(&mut e, handle, s.open, ctx);
                    e.tick(ctx);
                    handle
                };
                self.playing.push(Playing { at: s.at, sound: s.sound, emitter, handle, open: s.open });
            }
        });
    }

    /// Looks through the next chunk, and forgets those left behind.
    fn look(&mut self, players: &[[f32; 3]], m: &IsoSpriteManager) {
        let reach = (RANGE / 8.0).ceil() as i32;
        let side = (reach * 2 + 1) as usize;
        let own = |p: &[f32; 3]| ((p[0].floor() as i32).div_euclid(8), (p[1].floor() as i32).div_euclid(8));
        if players.is_empty() { self.chunks.clear(); return; }
        self.next = (self.next + 1) % (side * side * players.len());
        let (player, n) = (&players[self.next / (side * side)], self.next % (side * side));
        let (cx, cy) = own(player);
        let at = (cx + (n % side) as i32 - reach, cy + (n / side) as i32 - reach);
        let level = player[2].floor() as i32;
        let found = pz_lua_api::bind_world::look_at_world(|w| {
            let cell = w.cell.as_ref()?;
            let chunk = cell.chunks.get(&at)?;
            let outside = |(x, y, z): Pos| {
                let sq = cell.get_grid_square(x, y, z)?;
                let sq = sq.try_borrow().ok()?;
                Some(sq.is_exterior(m))
            };
            let mut out = Vec::new();
            for z in (level - LEVELS).max(chunk.min_level)..=(level + LEVELS).min(chunk.max_level) {
                for i in 0..64 {
                    let (x, y) = (i % 8, i / 8);
                    let Some(sq) = chunk.get_grid_square(x, y, z) else { continue };
                    let Ok(sq) = sq.try_borrow() else { continue };
                    for o in &sq.objects {
                        if let Ok(o) = o.try_borrow() {
                            sources((at.0 * 8 + x, at.1 * 8 + y, z), &sq, &o, m, &outside, &mut out);
                        }
                    }
                }
            }
            Some(out)
        });
        match found {
            Some(found) if !found.is_empty() => { self.chunks.insert(at, found); }
            _ => { self.chunks.remove(&at); }
        }
        if n == 0 {
            self.chunks.retain(|c, _| players.iter().any(|p| {
                let (x, y) = own(p);
                (c.0 - x).abs() <= reach && (c.1 - y).abs() <= reach
            }));
        }
    }

    /// Before the world goes.
    pub fn stop(&mut self) {
        let all = std::mem::take(self);
        pz_lua_api::bind_audio::sound_system().borrow_mut().with_world_emitters(|_, ctx| {
            for p in all.playing { p.emitter.borrow_mut().stop_all(ctx); }
        });
    }
}

fn open(e: &mut pz_sound::emitter::FmodSoundEmitter, handle: i64, open: Option<bool>, ctx: &mut Ctx) {
    if let Some(open) = open { e.set_parameter_value_by_name(handle, "Open", f32::from(u8::from(open)), ctx); }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(x: i32, y: i32, z: i32, sound: &str, needs: Needs) -> Source {
        Source { at: (x, y, z), offset: [0.5, 0.5], sound: sound.into(), needs, open: None }
    }

    #[test]
    fn the_nearest_get_the_places_and_not_all_alike() {
        let player = [[0.5, 0.5, 0.0]];
        let mut all: Vec<Source> = (1..12).map(|x| source(x, 0, 0, ["FridgeHumA", "FridgeHumB"][x as usize % 2], Needs::Power)).collect();
        all.push(source(15, 0, 0, "ClockAmbiance", Needs::Nothing));
        all.push(source(0, 30, 0, "ClockAmbiance", Needs::Nothing));
        all.push(source(0, 1, 5, "ClockAmbiance", Needs::Nothing));
        let chosen = choose(all.iter(), PLACES, &player, |_| false, |_| true);
        let at: Vec<i32> = chosen.iter().map(|s| s.at.0).collect();
        assert_eq!(at, [1, 2, 3, 15], "three fridges and the clock within hearing");
        // Without power the fridges are silent, and take no place.
        let chosen = choose(all.iter(), PLACES, &player, |_| false, |s| s.needs != Needs::Power);
        assert_eq!(chosen.len(), 1);
        // The fourth, already humming, stays: it is not that much further.
        let chosen = choose(all.iter(), PLACES, &player, |s| s.at.0 == 4, |_| true);
        assert!(!chosen.iter().any(|s| s.at.0 == 4), "a third further is clearly further");
        let chosen = choose(all.iter(), PLACES, &[[-9.5, 0.5, 0.0]], |s| s.at.0 == 4, |_| true);
        assert!(chosen.iter().any(|s| s.at.0 == 4));
    }

    #[test]
    fn the_same_thing_is_always_picked_the_same() {
        assert_eq!(pick((10, 20, 0), 6), pick((10, 20, 0), 6));
        let some = (0..4000).filter(|&x| pick((x, x * 7 % 311, 0), 40) == 0).count();
        assert!((50..160).contains(&some), "one tree of forty, more or less: {some}");
        assert!((0..100).all(|x| pick((x, 3, 1), 6) < 6));
        assert!(unpowered("ClockAmbiance") && !unpowered("NeonSignAmbiance"));
    }
}
