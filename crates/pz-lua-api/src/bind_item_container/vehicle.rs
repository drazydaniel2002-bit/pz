//! The containers of vehicle parts: gloveboxes, trunks and seats. The part
//! owns its container; the container knows the part weakly, or neither would
//! ever go.

use std::any::Any;
use std::rc::{Rc, Weak};

use pz_inventory::shared::{ContainerRef, SharedContainer};
use pz_kahlua::{LuaResult, NativeCall, Value};
use pz_vehicles::lua as vlua;
use pz_vehicles::part::{PartRef, VehiclePart};

use super::this;

/// `vehiclePart`, and through it `parent`: the vehicle.
struct PartOf(Weak<VehiclePart>);

/// `part.getItemContainer()`.
pub fn part_container(p: &PartRef) -> Option<ContainerRef> {
    let c = p.st().container.clone()?;
    if c.borrow().parent.is_none() {
        c.borrow_mut().parent = Some(Rc::new(PartOf(Rc::downgrade(p))) as Rc<dyn Any>);
    }
    Some(c)
}

/// The part whose container this is; `None` once its vehicle is gone.
pub fn part_of(c: &SharedContainer) -> Option<PartRef> {
    let p = c.parent.as_ref()?.downcast_ref::<PartOf>()?.0.upgrade()?;
    p.vehicle_weak().upgrade().is_some().then_some(p)
}

/// The vehicle, as the container's `getParent()`.
pub(super) fn parent_value(c: &SharedContainer) -> Option<Value> {
    part_of(c).map(|p| vlua::vehicle_value(&p.vehicle()))
}

/// `getCapacity()` for the container of a part: a quarter in a seat someone
/// sits in.
pub(super) fn capacity(c: &ContainerRef) -> Option<i32> {
    part_of(&c.borrow()).map(|p| p.container_capacity())
}

/// The door of the seat the container is.
fn seat_door(p: &PartRef) -> Option<PartRef> {
    p.is_seat().then(|| p.vehicle().passenger_door(p.container_seat_number())).flatten()
}

/// The door that has to be open to reach it: the seat's, or the one the
/// part hangs from (the trunk's).
fn door(p: &PartRef) -> Option<PartRef> {
    if p.is_seat() {
        return seat_door(p);
    }
    let mut at = Some(p.clone());
    while let Some(part) = at {
        if part.st().door.is_some() {
            return Some(part);
        }
        at = part.parent();
    }
    None
}

pub(super) fn register(b: &crate::expose::ClassBuilder) {
    let part = |c: &NativeCall<'_>| -> LuaResult<Option<PartRef>> { Ok(part_of(&this(c)?.borrow())) };
    let value = |p: Option<PartRef>, of: fn(&PartRef) -> Value| p.as_ref().map_or(Value::Nil, of);
    b.method("getVehiclePart", move |c| {
        let v = value(part(c)?, vlua::part_value);
        Ok(c.push(v))
    });
    for name in ["getVehicle", "getVehiclePartOwner"] {
        b.method(name, move |c| {
            let v = value(part(c)?, |p| vlua::vehicle_value(&p.vehicle()));
            Ok(c.push(v))
        });
    }
    let find: [(&str, &str, fn(&PartRef) -> Option<PartRef>); 2] =
        [("getVehicleDoorPart", "getVehicleDoor", door), ("getVehicleSeatDoorPart", "getVehicleSeatDoor", seat_door)];
    for (of_part, of_door, find) in find {
        b.method(of_part, move |c| {
            let v = value(part(c)?.as_ref().and_then(find), vlua::part_value);
            Ok(c.push(v))
        });
        b.method(of_door, move |c| {
            let v = value(part(c)?.as_ref().and_then(find), vlua::door_value);
            Ok(c.push(v))
        });
    }
    let questions: [(&str, fn(&PartRef) -> bool); 4] = [
        ("isVehiclePart", |_| true),
        ("isVehicleSeat", |p| p.is_seat()),
        ("isOccupiedVehicleSeat", |p| p.is_seat() && p.vehicle().character(p.container_seat_number()).is_some()),
        ("doesVehicleDoorNeedOpening", |p| door(p).is_some_and(|d| d.st().door.as_ref().is_some_and(|d| !d.open))),
    ];
    for (name, ask) in questions {
        b.method(name, move |c| {
            let v = part(c)?.as_ref().is_some_and(ask);
            Ok(c.push(v))
        });
    }
    // `vehicle:canOpenDoor(part, chr)`, `canUnlockDoor(part, chr)`.
    for (name, of_vehicle) in
        [("canCharacterOpenVehicleDoor", "canOpenDoor"), ("canCharacterUnlockVehicleDoor", "canUnlockDoor")]
    {
        b.method(name, move |c| {
            let Some(d) = part(c)?.as_ref().and_then(door) else { return Ok(c.push(false)) };
            let args = [vlua::part_value(&d), c.arg(1)];
            let v = super::call(c.thread, &vlua::vehicle_value(&d.vehicle()), of_vehicle, &args)?;
            Ok(c.push(v.truthy()))
        });
    }
}
