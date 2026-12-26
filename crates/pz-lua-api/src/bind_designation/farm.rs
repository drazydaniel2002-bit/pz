//! What an animal zone has on it, for the menus and the window of the
//! farm: out of [`crate::live_animals::farm`], which looks the ground over.

use std::rc::Rc;

use pz_world::designation::DesignationZoneRef;
use pz_world::IsoObjectRef;

use super::*;
use crate::bind_character_sim::character_value;
use crate::bind_java_util::list_value;
use crate::expose::ClassBuilder;
use crate::bind_world_object::{object_from_value, object_value};
use crate::live_animals::farm::{self, animals_in, Yard};
use crate::live_animals::{self, LiveAnimals};

type Pos = (i32, i32, i32);

/// The zone's ground is looked over again.
fn look_over(live: &LiveAnimals, zone: &DesignationZoneRef) -> LuaResult<()> {
    let manager = crate::bind_sprites::manager()?;
    let sprites = manager.try_borrow().map_err(|_| borrowed("IsoSpriteManager"))?;
    crate::bind_world::look_at_world(|w| {
        if let Some(cell) = w.cell.as_ref() {
            live.farm.borrow_mut().look_at(zone, cell, &sprites);
        }
    });
    Ok(())
}

/// What is on the ground of `zones`.
fn on_ground<T>(zones: &[DesignationZoneRef], get: impl Fn(&Yard) -> Vec<T>) -> LuaResult<Vec<T>> {
    let Some(live) = live_animals::current() else { return Ok(Vec::new()) };
    let mut all = Vec::new();
    for zone in zones {
        if live.farm.borrow().yard(zone).is_none() {
            look_over(&live, zone)?;
        }
        if let Some(yard) = live.farm.borrow().yard(zone) {
            all.extend(get(yard));
        }
    }
    Ok(all)
}

/// The bodies that lie on squares.
fn corpses(at: &[Pos]) -> Vec<Value> {
    let mut squares = at.to_vec();
    squares.dedup();
    crate::bind_world::look_at_world(|w| {
        let Some(cell) = w.cell.as_ref() else { return Vec::new() };
        let mut out = Vec::new();
        for (x, y, z) in squares {
            if let Some(Ok(sq)) = cell.get_grid_square(x, y, z).as_ref().map(|s| s.try_borrow()) {
                out.extend(sq.static_moving.iter().map(crate::bind_dead_body::dead_body_value));
            }
        }
        out
    })
}

fn objects(list: Vec<IsoObjectRef>) -> LuaResult<Value> {
    Ok(list_value(list.iter().map(object_value).collect::<LuaResult<Vec<_>>>()?))
}

/// `zombie.iso.Position3D`: three numbers to read.
fn position((x, y, z): Pos) -> Value {
    let t = pz_kahlua::TableRef::new();
    for (name, v) in [("x", x), ("y", y), ("z", z)] {
        t.set_str(name, f64::from(v));
        let getter = move |c: &mut NativeCall<'_>| Ok(c.push(f64::from(v)));
        t.set_str(
            &name.to_uppercase(),
            Value::Native(pz_kahlua::NativeFunction::new("Position3D coordinate", getter)),
        );
    }
    Value::Table(t)
}

/// The item of an `IsoWorldInventoryObject`, or the item itself.
fn item_on_ground(v: &Value) -> Option<pz_inventory::shared::ItemRef> {
    if let Some(item) = crate::bind_items::item_arg_value(v) {
        return Some(item);
    }
    let object = object_from_value(v)?.object.clone();
    let object = object.try_borrow().ok()?;
    farm::floor_item(&object)
}

/// Everything is looked over again when it is next asked for.
fn look_again() {
    if let Some(live) = live_animals::current() {
        live.farm.borrow_mut().forget();
    }
}

/// `check()` of an animal zone of a running world. `false` without one.
pub(super) fn check(zone: &DesignationZoneRef) -> LuaResult<bool> {
    let Some(live) = live_animals::current() else { return Ok(false) };
    look_over(&live, zone)?;
    Ok(true)
}

pub(super) fn register(animal: &ClassBuilder) {
    for (name, all) in [
        ("getAnimals", false),
        ("getAnimalsInZone", false),
        ("getAnimalsConnected", true),
        ("getCorpses", false),
        ("getCorpsesConnected", true),
        ("getTroughs", false),
        ("getTroughsConnected", true),
        ("getHutchs", false),
        ("getHutchsConnected", true),
        ("getFoodOnGround", false),
        ("getFoodOnGroundConnected", true),
        ("getRoofAreas", false),
        ("getRoofAreasConnected", true),
        ("getNearWaterSquaresConnected", true),
    ] {
        let what = name.trim_end_matches("Connected");
        animal.method(name, move |call| {
            nargs(call, 1)?;
            let zone = zone_argument(&call.arg(0))?;
            let zones = if all { farm::connected(&zone) } else { vec![zone] };
            let value = match what {
                "getAnimals" | "getAnimalsInZone" => {
                    list_value(animals_in(&zones).iter().map(character_value).collect())
                }
                "getCorpses" => list_value(corpses(&on_ground(&zones, |y| y.corpses.clone())?)),
                "getTroughs" => objects(on_ground(&zones, |y| y.troughs.clone())?)?,
                "getHutchs" => objects(on_ground(&zones, |y| y.hutches.clone())?)?,
                "getFoodOnGround" => objects(on_ground(&zones, |y| y.food.clone())?)?,
                "getRoofAreas" => {
                    list_value(on_ground(&zones, |y| y.roofs.clone())?.into_iter().map(position).collect())
                }
                _ => {
                    let squares = on_ground(&zones, |y| y.near_water.clone())?;
                    list_value(squares.into_iter().map(|(x, y, z)| crate::bind_world::square_value(x, y, z)).collect())
                }
            };
            Ok(call.push(value))
        });
    }
    animal.method("getFullZoneSize", |call| {
        nargs(call, 1)?;
        let zone = zone_argument(&call.arg(0))?;
        Ok(call.push(f64::from(farm::full_size(&zone))))
    });
    animal.static_fn("getAllDZones", |call| {
        let list = call.arg(0);
        let zones = match call.arg(1) {
            Value::Nil => Vec::new(),
            zone => farm::connected(&zone_argument(&zone)?),
        };
        let values = zones.iter().map(zone_value).collect::<LuaResult<Vec<_>>>()?;
        let given = match &list {
            Value::Object(o) => o.as_any().downcast_ref::<crate::bind_java_util::JavaList>(),
            _ => None,
        };
        let Some(given) = given else { return Ok(call.push(list_value(values))) };
        for v in values {
            if !given.items.borrow().iter().any(|i| i.raw_equals(&v)) {
                given.items.borrow_mut().push(v);
            }
        }
        Ok(call.push(list.clone()))
    });
    for (name, is) in [
        ("isItemFood", farm::is_food as fn(&pz_inventory::item::InventoryItem) -> bool),
        ("isItemDung", farm::is_dung),
        ("isItemFeather", farm::is_feather),
    ] {
        animal.static_fn(name, move |call| {
            let item = item_on_ground(&call.arg(0));
            Ok(call.push(item.is_some_and(|i| i.try_borrow().is_ok_and(|i| is(&i)))))
        });
    }
    // The ground says what is on it: these only make it be read again.
    for name in ["addItemOnGround", "removeItemFromGround", "addNewRoof"] {
        animal.static_fn(name, |_| {
            look_again();
            Ok(0)
        });
    }
    for name in ["addAnimal", "removeAnimal", "addCorpse", "removeCorpse", "addFoodOnGround"] {
        animal.method(name, |_| {
            look_again();
            Ok(0)
        });
    }
    animal.static_fn("removeZone", |call| {
        nargs(call, 2)?;
        if call.arg(0).is_nil() {
            return Ok(0);
        }
        let zone = zone_argument(&call.arg(0))?;
        let sync = boolean(call, 1)?;
        remove(&zone, sync)?;
        Ok(0)
    });
}

/// `removeZone(zone, sync)`: the animals in it are free.
fn remove(zone: &DesignationZoneRef, sync: bool) -> LuaResult<()> {
    let context = capture_context()?;
    let registry = registry(&context)?;
    let mut retired = RetiredComponents::new();
    let result =
        designation::try_remove_base_zone(&registry, Some(zone), sync, &mut LazyHost(context), &mut retired);
    let list = registry.try_borrow().map_err(|_| borrowed("Designation registry"))?.animal_zones_slot().cloned();
    if let Some(list) = list {
        let mut list = list.try_borrow_mut().map_err(|_| borrowed("Designation animal list"))?;
        if let designation::DesignationList::Zones(zones) = &mut *list {
            zones.retain(|z| !Rc::ptr_eq(z, zone));
        }
    }
    finish(retired, result)?;
    let Some(live) = live_animals::current() else { return Ok(()) };
    let handle = live.zone_handle(zone);
    for a in live.list() {
        let Ok(mut a) = a.try_borrow_mut() else { continue };
        if let Some(f) = a.animal_fields_mut().filter(|f| f.animal.d_zone == Some(handle)) {
            f.animal.d_zone = None;
            f.animal.zone_check_timer = 0.0;
        }
    }
    look_again();
    Ok(())
}
