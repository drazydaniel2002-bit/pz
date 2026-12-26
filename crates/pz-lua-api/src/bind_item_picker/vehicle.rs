//! `BaseVehicle.randomizeContainers()`: what the gloveboxes, trunks and
//! seats of a car that has just appeared have in them, from Lua's
//! `VehicleDistributions`. How the original weighs a special load against the
//! usual one is not written anywhere we can read: one car in twelve here.

use std::rc::Rc;

use pz_kahlua::{LuaResult, Thread, Value};
use pz_vehicles::vehicle::VehicleRef;

use super::{fill_container_type, rand, Target};
use crate::bind_item_container::part_container;
use crate::item_picker::{shared, PickerRoom, VehicleRooms};

/// One car in this many carries one of the special loads of its kind.
const SPECIAL: i32 = 12;

/// The load of a car: what its script calls for with this paint, or with
/// any, and among the special ones the one the car was made with.
fn choose(rooms: &VehicleRooms, wanted: Option<&str>, special: bool) -> Option<Rc<PickerRoom>> {
    let named = |id: &str| rooms.specific.iter().find(|r| r.strings.get("specificId").is_some_and(|s| s == id));
    if let Some(room) = wanted.and_then(named) {
        return Some(room.clone());
    }
    if special && !rooms.specific.is_empty() {
        return rooms.specific.get(rand(rooms.specific.len() as i32) as usize).cloned();
    }
    rooms.normal.clone()
}

/// Fills the containers of `v` nobody has looked into yet.
pub fn fill_vehicle(t: &mut Thread, v: &VehicleRef) -> LuaResult<()> {
    let parts: Vec<_> = v.parts().iter().filter_map(part_container).filter(|c| !c.borrow().explored).collect();
    if parts.is_empty() {
        return Ok(());
    }
    let d = shared();
    let name = v.script_name();
    let name = name.rsplit('.').next().unwrap_or_default();
    let (skin, wanted) = {
        let st = v.st();
        (st.skin_index, st.specific_distribution_id.clone())
    };
    let painted = d.vehicles.get(&format!("{name}{skin}"));
    let Some(rooms) = painted.or_else(|| d.vehicles.get(name)) else { return Ok(()) };
    // A paint with a load of its own (a police car) always has that one.
    let special = painted.is_none() && rand(SPECIAL) == 0;
    let Some(room) = choose(rooms, wanted.as_deref(), special) else { return Ok(()) };
    let coords = v.square_coords();
    for c in &parts {
        let mut target = Target::new(c);
        if target.coords.is_none() {
            if let Some((x, y, z)) = coords {
                target.square = crate::bind_world::square_value(x, y, z);
                target.coords = coords;
            }
        }
        // Being in a room is for furniture.
        target.room = None;
        fill_container_type(t, &d, Some(&room), &target, "", &Value::Nil)?;
        c.borrow_mut().explored = true;
    }
    Ok(())
}
