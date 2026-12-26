//! The animals of a trailer, as Lua sees them on `BaseVehicle`.

use pz_kahlua::{LuaError, Value};
use pz_vehicles::vehicle::VehicleRef;

use super::this_vehicle;
use crate::bind_character_sim::{character_value, chr_from_value, LuaGameCharacterRef};
use crate::bind_iso_animal::carry;
use crate::expose::{int_arg, num_arg, ClassBuilder};
use crate::live_animals::{self, trailer, LiveAnimals};

/// The live animal given as argument `i`; a dead one (`IsoDeadBody`) is not
/// one that a trailer takes here.
fn animal(c: &pz_kahlua::NativeCall<'_>, i: usize) -> Option<LuaGameCharacterRef> {
    chr_from_value(&c.arg(i)).filter(|a| a.try_borrow().is_ok_and(|a| a.animal_fields().is_some()))
}

/// `getAnimalTrailerSize()`: what fits in it.
fn room(v: &VehicleRef) -> f32 {
    v.script().map_or(0.0, |s| s.borrow().animal_trailer_size())
}

fn fits(live: &LiveAnimals, v: &VehicleRef, a: &LuaGameCharacterRef) -> bool {
    room(v) > 0.0 && trailer::filled(live, v) + trailer::size_in_trailer(a) <= room(v)
}

pub(super) fn register(b: &ClassBuilder) {
    b.method("getAnimals", |c| {
        let v = this_vehicle(c)?;
        let list = live_animals::current().map(|live| trailer::inside(&live, &v)).unwrap_or_default();
        Ok(c.push(crate::bind_java_util::list_value(list.iter().map(character_value).collect())))
    });
    b.method("getAnimalById", |c| {
        let (v, id) = (this_vehicle(c)?, int_arg(c, 1));
        let is_it = |a: &LuaGameCharacterRef| {
            a.try_borrow().is_ok_and(|a| a.animal_fields().is_some_and(|f| f.animal.animal_id == id))
        };
        let found = live_animals::current().and_then(|live| trailer::inside(&live, &v).into_iter().find(is_it));
        Ok(c.push(found.as_ref().map_or(Value::Nil, character_value)))
    });
    b.method("getAnimalTrailerSize", |c| {
        let v = this_vehicle(c)?;
        Ok(c.push(f64::from(room(&v))))
    });
    b.method("getCurrentTotalAnimalSize", |c| {
        let v = this_vehicle(c)?;
        let filled = live_animals::current().map_or(0.0, |live| trailer::filled(&live, &v));
        Ok(c.push(f64::from(filled)))
    });
    // It is always the sum of the ones inside.
    b.method("setCurrentTotalAnimalSize", |c| {
        num_arg(c, 1);
        Ok(0)
    });
    b.method("canAddAnimalInTrailer", |c| {
        let v = this_vehicle(c)?;
        let ok = match (live_animals::current(), animal(c, 1)) {
            (Some(live), Some(a)) => fits(&live, &v, &a),
            _ => false,
        };
        Ok(c.push(ok))
    });
    b.method("addAnimalInTrailer", |c| {
        let v = this_vehicle(c)?;
        if let (Some(live), Some(a)) = (live_animals::current(), animal(c, 1)) {
            crate::bind_iso_animal::untie(&a)?;
            trailer::board(&live, &a, &v)?;
        }
        Ok(0)
    });
    b.method("addAnimalFromHandsInTrailer", |c| {
        let v = this_vehicle(c)?;
        if let (Some(live), Some(a)) = (live_animals::current(), animal(c, 1)) {
            if let Some(player) = chr_from_value(&c.arg(2)) {
                carry::out_of_hands(c.thread, &player, &a)?;
            }
            trailer::board(&live, &a, &v)?;
        }
        Ok(0)
    });
    // It stands beside the trailer; where exactly, who took it out says.
    b.method("removeAnimalFromTrailer", |c| {
        let v = this_vehicle(c)?;
        if let (Some(live), Some(a)) = (live_animals::current(), animal(c, 1)) {
            let id = a.try_borrow().map_err(|_| LuaError::runtime("the animal is in use"))?.id;
            if live.in_vehicle(v.id()).contains(&id) {
                trailer::leave(&live, &a, v.x(), v.y(), v.z())?;
                live.leaves(id);
            }
        }
        Ok(0)
    });
    b.method("replaceGrownAnimalInTrailer", |c| {
        let v = this_vehicle(c)?;
        if let (Some(live), Some(old), Some(new)) = (live_animals::current(), animal(c, 1), animal(c, 2)) {
            let id = old.try_borrow().map_err(|_| LuaError::runtime("the animal is in use"))?.id;
            live.leaves(id);
            trailer::board(&live, &new, &v)?;
        }
        Ok(0)
    });
    b.method("hitAnimal", |c| {
        let v = this_vehicle(c)?;
        if let Some(a) = animal(c, 1) {
            let mut a = a.try_borrow_mut().map_err(|_| LuaError::runtime("the animal is in use"))?;
            a.on_animal_hit_by_vehicle(v.current_speed_kmh().abs(), None);
        }
        Ok(0)
    });
}
