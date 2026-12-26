//! The animals a trailer carries. They live like the others, inside of it:
//! they go where it goes, and its row in `vehicles.db` has them.

use std::collections::HashSet;

use pz_kahlua::{LuaResult, Thread};
use pz_vehicles::vehicle::{BaseVehicle, VehicleRef};

use super::{settle, LiveAnimals};
use crate::bind_character_sim::LuaGameCharacterRef;
use crate::bind_iso_animal::carry;

/// `BaseVehicle.animals` of one without any.
const NONE: &[u8] = &[0];

/// The animals inside of `v`.
pub fn inside(live: &LiveAnimals, v: &VehicleRef) -> Vec<LuaGameCharacterRef> {
    let id = v.id();
    let mut ids = live.in_vehicle(id);
    ids.sort_unstable();
    ids.into_iter().filter_map(|id| live.by_id(id)).collect()
}

/// How much of a trailer the ones inside fill.
pub fn filled(live: &LiveAnimals, v: &VehicleRef) -> f32 {
    inside(live, v).iter().map(size_in_trailer).sum()
}

/// `animal.getAnimalTrailerSize()`.
pub fn size_in_trailer(animal: &LuaGameCharacterRef) -> f32 {
    animal
        .try_borrow()
        .ok()
        .and_then(|a| {
            let f = a.animal_fields()?;
            let d = f.def.as_ref()?;
            Some(crate::bind_iso_animal::trailer_size(&f.animal, &d.adef))
        })
        .unwrap_or(0.0)
}

/// The animal is in the trailer from now on.
pub fn board(live: &LiveAnimals, animal: &LuaGameCharacterRef, v: &VehicleRef) -> LuaResult<()> {
    settle::come_to_life(live, animal)?;
    let Ok(mut a) = animal.try_borrow_mut() else { return Ok(()) };
    a.path.vehicle = Some(v.id());
    live.vehicles.borrow_mut().insert(a.id, v.id());
    follow(&mut a, v);
    Ok(())
}

/// The animal stands at a place outside of the trailer.
pub fn leave(live: &LiveAnimals, animal: &LuaGameCharacterRef, x: f32, y: f32, z: f32) -> LuaResult<()> {
    if let Ok(mut a) = animal.try_borrow_mut() {
        a.path.vehicle = None;
        live.vehicles.borrow_mut().remove(&a.id);
    }
    settle::stand(animal, x, y, z)
}

fn follow(a: &mut crate::bind_character_sim::LuaGameCharacter, v: &BaseVehicle) {
    let (x, y, z) = (v.x(), v.y(), v.z());
    let vars = &mut a.vars;
    (vars.x, vars.y, vars.z) = (x, y, z);
    (vars.last_x, vars.last_y, vars.last_z) = (x, y, z);
    (vars.next_x, vars.next_y) = (x, y);
    a.path.current_square = Some((x.floor() as i32, y.floor() as i32, z.floor() as i32));
}

/// Before the animals update: those of the vehicles that arrived come to
/// life, the others go where their trailer went.
pub fn update(thread: &mut Thread, live: &LiveAnimals) {
    let vehicles = pz_vehicles::manager::cell_vehicles();
    for v in &vehicles {
        if v.st().animals.len() <= 1 {
            continue;
        }
        let saved = std::mem::replace(&mut v.st_mut().animals, NONE.to_vec());
        match carry::from_saved_list(live, &saved) {
            Ok(animals) => {
                for a in animals {
                    if let Err(e) = board(live, &a, v) {
                        (thread.log)(&format!("trailer: {e}"));
                    }
                }
            }
            Err(e) => (thread.log)(&format!("trailer: {e}")),
        }
    }
    let carried: Vec<(i32, i16)> = live.vehicles.borrow().iter().map(|(a, v)| (*a, *v)).collect();
    for (id, vehicle) in carried {
        match vehicles.iter().find(|v| v.id() == vehicle) {
            Some(v) => {
                if let Some(mut a) = live.by_id(id).as_ref().and_then(|a| a.try_borrow_mut().ok()) {
                    a.path.vehicle = Some(vehicle);
                    follow(&mut a, v);
                }
            }
            // It was saved with them.
            None => {
                live.leaves(id);
            }
        }
    }
}

/// The vehicles that leave the loaded world take theirs along.
pub fn gone(live: &LiveAnimals, vehicles: impl Iterator<Item = i16>) {
    let gone: HashSet<i16> = vehicles.collect();
    let theirs: Vec<i32> =
        live.vehicles.borrow().iter().filter(|(_, v)| gone.contains(v)).map(|(id, _)| *id).collect();
    for id in theirs {
        live.leaves(id);
    }
}

/// What a vehicle's row says of its animals: the live ones if it has any.
pub fn saved(v: &BaseVehicle) -> Option<Vec<u8>> {
    let live = super::current()?;
    let mut ids = live.in_vehicle(v.id());
    if ids.is_empty() {
        return None;
    }
    ids.sort_unstable();
    let animals: Vec<_> = ids.into_iter().filter_map(|id| live.by_id(id)).collect();
    carry::saved_list(&live, &animals).ok()
}
