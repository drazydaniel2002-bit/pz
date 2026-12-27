//! What the building, camping and moving actions change in the things of the
//! map: containers put in and taken out, what kind of piece a built one is,
//! its padlock, the battery of a lamp.

use super::*;
use crate::expose::{bool_arg, enum_value};
use pz_world::object_containers::RuntimeContainers;
use pz_world::objects::IsoThumpable;

const THUMPABLE: &str = "zombie.iso.objects.IsoThumpable";

fn built<R>(c: &NativeCall<'_>, f: impl FnOnce(&mut IsoThumpable) -> R) -> LuaResult<R> {
    object(c, |o| match &mut o.kind {
        ObjectKind::Thumpable(t) => Ok(f(t)),
        _ => Err(LuaError::runtime("expected IsoThumpable")),
    })?
}

pub(super) fn register(t: &mut Thread) {
    objects(t);
    built_things(t);
    lamps(t);
    squares(t);
}

fn objects(t: &mut Thread) {
    let b = &expose_class(t, OBJECT, None);
    // `setContainer(container)`: in the place of the main one.
    b.method("setContainer", |c| {
        let main = match c.arg(1) {
            Value::Nil => None,
            _ => Some(crate::bind_item_container::container_arg(c, 1)?),
        };
        let this = c.arg(0);
        // Makes the shared ones out of those of the save first.
        call_or(c.thread, &this, "getContainer", &[], Value::Nil)?;
        let new = c.arg(1);
        if !new.is_nil() {
            call_or(c.thread, &new, "setParent", &[this.clone()], Value::Nil)?;
        }
        let old = object(c, |o| {
            let all = o.runtime_containers.get_or_insert_with(RuntimeContainers::default);
            std::mem::replace(&mut all.main, main)
        })?;
        drop(old);
        touched(c)?;
        Ok(0)
    });
    b.method("removeAllContainers", |c| {
        let old = object(c, IsoObject::take_all_containers)?;
        drop(old);
        touched(c)?;
        Ok(0)
    });
    // `dumpContentsInSquare()`: everything it held, on the ground.
    b.method("dumpContentsInSquare", |c| {
        let this = c.arg(0);
        let square = call_or(c.thread, &this, "getSquare", &[], Value::Nil)?;
        let count = call_or(c.thread, &this, "getContainerCount", &[], Value::Num(0.0))?.as_num().unwrap_or(0.0) as i32;
        let mut spot = 0;
        for i in 0..count {
            let container = call_or(c.thread, &this, "getContainerByIndex", &[Value::from(i)], Value::Nil)?;
            let items = call_or(c.thread, &container, "getItems", &[], Value::Nil)?;
            while call_or(c.thread, &items, "size", &[], Value::Num(0.0))?.as_num().unwrap_or(0.0) > 0.0 {
                let item = call_or(c.thread, &items, "get", &[Value::from(0)], Value::Nil)?;
                call_or(c.thread, &container, "Remove", &[item.clone()], Value::Nil)?;
                let at = |step: i32| Value::Num(0.15 + 0.1 * f64::from(spot * step % 8));
                call_or(c.thread, &square, "AddWorldInventoryItem", &[item, at(1), at(3), Value::Num(0.0)], Value::Nil)?;
                spot += 1;
                if spot > 4000 {
                    return Err(LuaError::runtime("dumpContentsInSquare: the container does not empty"));
                }
            }
        }
        Ok(0)
    });
    // It is on the square that the lists of objects put it on.
    b.method("setSquare", |_| Ok(0));
    // `getBlockedEdgeDirection()`: the side of its square that it closes.
    b.method("getBlockedEdgeDirection", |c| {
        let this = c.arg(0);
        let north = call_or(c.thread, &this, "getNorth", &[], Value::Bool(false))?.truthy();
        Ok(c.push(enum_value("zombie.iso.IsoDirections", if north { "N" } else { "W" })))
    });
    b.method("isLockedToCharacter", |c| Ok(c.push(false)));
    for (name, north) in [("isWindowN", true), ("isWindowW", false)] {
        b.method(name, move |c| {
            let this = c.arg(0);
            let window = call_or(c.thread, &this, "isWindow", &[], Value::Bool(false))?.truthy();
            let v = window && call_or(c.thread, &this, "getNorth", &[], Value::Bool(false))?.truthy() == north;
            Ok(c.push(v))
        });
    }
}

fn built_things(t: &mut Thread) {
    let b = &expose_class(t, THUMPABLE, Some(OBJECT));
    type Get = fn(&IsoThumpable) -> bool;
    type Set = fn(&mut IsoThumpable, bool);
    for (name, get) in [("isPaintable", (|t| t.paintable) as Get), ("isCorner", |t| t.is_corner)] {
        b.method(name, move |c| {
            let v = built(c, |t| get(t))?;
            Ok(c.push(v))
        });
    }
    for (name, set) in [
        ("setIsFloor", (|t, v| t.is_floor = v) as Set),
        ("setIsStairs", |t, v| t.is_stairs = v),
        ("setCorner", |t, v| t.is_corner = v),
    ] {
        b.method(name, move |c| {
            let v = bool_arg(c, 1);
            built(c, |t| set(t, v))?;
            Ok(0)
        });
    }
    // `isLockedToCharacter(player)`: a padlock without its key, or one with
    // a combination.
    b.method("isLockedToCharacter", |c| {
        let player = c.arg(1);
        let (padlock, code) = built(c, |t| (t.locked_by_padlock, t.locked_by_code))?;
        if code > 0 {
            return Ok(c.push(true));
        }
        if !padlock {
            return Ok(c.push(false));
        }
        let this = c.arg(0);
        let key = call_or(c.thread, &this, "getKeyId", &[], Value::Num(-1.0))?;
        let bag = call_or(c.thread, &player, "getInventory", &[], Value::Nil)?;
        let has = !call_or(c.thread, &bag, "haveThisKeyId", &[key], Value::Nil)?.is_nil();
        Ok(c.push(!has))
    });
}

fn lamps(t: &mut Thread) {
    let b = &expose_class(t, "zombie.iso.objects.IsoLightSwitch", Some(OBJECT));
    // `addBattery(player, battery)`: with the charge the battery has left.
    b.method("addBattery", |c| {
        let (player, battery) = (c.arg(1), c.arg(2));
        let power = call_or(c.thread, &battery, "getCurrentUsesFloat", &[], Value::Num(1.0))?;
        let this = c.arg(0);
        call_or(c.thread, &this, "setHasBattery", &[Value::Bool(true)], Value::Nil)?;
        call_or(c.thread, &this, "setPower", &[power], Value::Nil)?;
        let bag = call_or(c.thread, &player, "getInventory", &[], Value::Nil)?;
        call_or(c.thread, &bag, "Remove", &[battery], Value::Nil)?;
        touched(c)?;
        Ok(0)
    });
    b.method("removeBattery", |c| {
        let (this, player) = (c.arg(0), c.arg(1));
        let power = call_or(c.thread, &this, "getPower", &[], Value::Num(0.0))?;
        let make = c.thread.globals().get_str("instanceItem");
        let battery = c.thread.call1(&make, &[Value::str("Base.Battery")])?;
        call_or(c.thread, &battery, "setCurrentUsesFloat", &[power], Value::Nil)?;
        call_or(c.thread, &this, "setHasBattery", &[Value::Bool(false)], Value::Nil)?;
        call_or(c.thread, &this, "setPower", &[Value::Num(0.0)], Value::Nil)?;
        call_or(c.thread, &this, "setActive", &[Value::Bool(false)], Value::Nil)?;
        let bag = call_or(c.thread, &player, "getInventory", &[], Value::Nil)?;
        call_or(c.thread, &bag, "AddItem", &[battery], Value::Nil)?;
        touched(c)?;
        Ok(0)
    });
}

fn squares(t: &mut Thread) {
    let b = &expose_class(t, SQUARE, None);
    // `getWallFull()`: a wall on either side of it.
    b.method("getWallFull", |c| {
        let this = c.arg(0);
        for north in [true, false] {
            if !call_or(c.thread, &this, "getWall", &[Value::Bool(north)], Value::Nil)?.is_nil() {
                return Ok(c.push(true));
            }
        }
        Ok(c.push(false))
    });
    // `checkHaveDung()`: droppings on the ground.
    b.method("checkHaveDung", |c| {
        let this = c.arg(0);
        let things = call_or(c.thread, &this, "getWorldObjects", &[], Value::Nil)?;
        let count = call_or(c.thread, &things, "size", &[], Value::Num(0.0))?.as_num().unwrap_or(0.0) as i32;
        for i in 0..count {
            let thing = call_or(c.thread, &things, "get", &[Value::from(i)], Value::Nil)?;
            let item = call_or(c.thread, &thing, "getItem", &[], Value::Nil)?;
            if matches!(call_or(c.thread, &item, "getType", &[], Value::Nil)?, Value::Str(t) if t.contains("Dung")) {
                return Ok(c.push(true));
            }
        }
        Ok(c.push(false))
    });
}
