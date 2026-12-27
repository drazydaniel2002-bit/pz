//! `BaseVehicle`, `VehiclePart`, `VehicleDoor`, `VehicleWindow`,
//! `VehicleLight`, `VehicleEngine` and `VehicleScript` exposed to Lua over
//! the [`pz_vehicles`] runtime, with the methods the game's Lua calls on
//! them (the vehicle part functions in `Vehicles.lua`, the mechanics UI and
//! timed actions), plus the `HashMap` view `getChoosenParts()` returns.
//!
//! Every method runs the vehicle code with the calling thread installed
//! ([`pz_vehicles::lua::with_thread`]), so vehicle code that calls back
//! into Lua (`repair`, `isEngineWorking`, ...) re-enters on it.
//!
//! Items are bind_items' ordinary `InventoryItem` userdata; the vehicle
//! part item methods (capacity, part stats) and `Radio.getDeviceData` are
//! registered there. `DeviceData` is bind_radio's.

mod animals;
pub mod seats;
pub mod workshop;

use crate::bind_radio::{DeviceOwner, LuaDeviceData};
use crate::expose::{bool_arg, expose_class, int_arg, num_arg, str_arg, with_this};
use pz_kahlua::value::LuaObject;
use pz_kahlua::{LuaResult, NativeCall, TableRef, Thread, Value};
use pz_vehicles::items::ItemRef;
use pz_vehicles::lua::{
    self as vlua, LuaDoor, LuaEngine, LuaLight, LuaPart, LuaVehicle, LuaVehicleScript, LuaWindow,
};
use pz_vehicles::part::{PartItem, PartRef};
use pz_vehicles::vehicle::{BaseVehicle, VehicleRef};
use std::any::Any;
use std::rc::Rc;

/// The class `getChoosenParts()` maps report: a live view of the vehicle's
/// `HashMap<String, String>` with its own metatable, so it does not replace
/// bind_java_util's `java.util.HashMap` methods.
pub const CHOOSEN_PARTS_CLASS: &str = "zombie.vehicles.BaseVehicle$ChoosenParts";

fn f(v: f32) -> Value {
    Value::Num(v as f64)
}

fn opt(v: Option<String>) -> Value {
    v.map_or(Value::Nil, |s| Value::str(&s))
}

/// The Lua object of an item: pz-lua-api's ordinary `InventoryItem`
/// userdata ([`crate::bind_items::item_value`]).
pub fn item_value(i: &ItemRef) -> Value {
    crate::bind_items::item_value(i)
}

fn item_of(v: &Value) -> Option<ItemRef> {
    match v {
        Value::Object(o) => o
            .as_any()
            .downcast_ref::<crate::bind_items::LuaInventoryItem>()
            .map(|i| i.item.clone()),
        _ => None,
    }
}

/// `vehicle:getChoosenParts()` (a `HashMap<String, String>` of the vehicle).
pub struct LuaChoosenParts(pub VehicleRef);

impl LuaObject for LuaChoosenParts {
    fn class_name(&self) -> &str {
        CHOOSEN_PARTS_CLASS
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// Runs vehicle code with the call's thread installed.
fn run<R>(c: &mut NativeCall<'_>, f: impl FnOnce() -> R) -> R {
    let t: &mut Thread = c.thread;
    vlua::with_thread(t, f)
}

fn this_vehicle(c: &NativeCall<'_>) -> LuaResult<VehicleRef> {
    with_this::<LuaVehicle, _>(c, |v| v.0.clone())
}

fn this_part(c: &NativeCall<'_>) -> LuaResult<PartRef> {
    with_this::<LuaPart, _>(c, |p| p.0.clone())
}

fn part_arg(c: &NativeCall<'_>, i: usize) -> Option<PartRef> {
    vlua::part_from_value(&c.arg(i))
}

macro_rules! vmethod {
    ($b:expr, $name:literal, |$v:ident, $c:ident| $body:expr) => {
        $b.method($name, |$c| {
            let $v = this_vehicle($c)?;
            let r: Value = $body;
            Ok($c.push(r))
        });
    };
}

macro_rules! pmethod {
    ($b:expr, $name:literal, |$p:ident, $c:ident| $body:expr) => {
        $b.method($name, |$c| {
            let $p = this_part($c)?;
            let r: Value = $body;
            Ok($c.push(r))
        });
    };
}

fn register_vehicle(thread: &mut Thread) {
    let b = expose_class(thread, vlua::BASE_VEHICLE_CLASS, None);
    vmethod!(b, "getId", |v, c| Value::Num(v.id() as f64));
    vmethod!(b, "getX", |v, c| f(v.x()));
    vmethod!(b, "getY", |v, c| f(v.y()));
    vmethod!(b, "getZ", |v, c| f(v.z()));
    b.method("getClosestPointOnPoly", |c| {
        let v = this_vehicle(c)?;
        let set_vec2 = |thread: &mut Thread, out: &Value, px: f32, py: f32| -> LuaResult<()> {
            if out.is_nil() {
                return Ok(());
            }
            let set_fn = thread.table_get(out, &Value::str("set"))?;
            if !set_fn.is_nil() {
                let _ = thread.call1(&set_fn, &[out.clone(), f(px), f(py)])?;
            }
            Ok(())
        };
        if let Some(other) = vlua::vehicle_from_value(&c.arg(1)) {
            let (d, p_self, p_other) = v.closest_point_on_poly_vehicle(&other);
            set_vec2(c.thread, &c.arg(2), p_self.0, p_self.1)?;
            set_vec2(c.thread, &c.arg(3), p_other.0, p_other.1)?;
            return Ok(c.push(f(d)));
        }
        let x = num_arg(c, 1) as f32;
        let y = num_arg(c, 2) as f32;
        let (d, p) = v.closest_point_on_poly(x, y);
        set_vec2(c.thread, &c.arg(3), p.0, p.1)?;
        Ok(c.push(f(d)))
    });
    b.method("DistTo", |c| {
        let v = this_vehicle(c)?;
        let (x, y) = (v.x(), v.y());
        let other_xy = match c.arg(1) {
            Value::Num(_) => Some((int_arg(c, 1) as f32, int_arg(c, 2) as f32)),
            Value::Nil => None,
            obj => {
                let gx = c.thread.table_get(&obj, &Value::str("getX"))?;
                let gy = c.thread.table_get(&obj, &Value::str("getY"))?;
                if gx.is_nil() || gy.is_nil() {
                    None
                } else {
                    let ox = pz_kahlua::exec::raw_tonumber(&c.thread.call1(&gx, &[obj.clone()])?)
                        .unwrap_or(0.0) as f32;
                    let oy = pz_kahlua::exec::raw_tonumber(&c.thread.call1(&gy, &[obj])?)
                        .unwrap_or(0.0) as f32;
                    Some((ox, oy))
                }
            }
        };
        let d = other_xy.map_or(0.0, |(ox, oy)| (ox - x).abs() + (oy - y).abs());
        Ok(c.push(f(d)))
    });
    b.method("DistToSquared", |c| {
        let v = this_vehicle(c)?;
        let d = match c.arg(1) {
            // `IsoMovingObject.DistToSquared(float, float)`: the plain squared
            // distance to the object's position; only the object overload
            // measures to the vehicle's polygon.
            Value::Num(_) => {
                let dx = v.x() - num_arg(c, 1) as f32;
                let dy = v.y() - num_arg(c, 2) as f32;
                dx * dx + dy * dy
            }
            Value::Nil => {
                return Err(pz_kahlua::LuaError::Runtime {
                    class: "java.lang.NullPointerException",
                    message: String::new(),
                });
            }
            obj => {
                if let Some(other) = vlua::vehicle_from_value(&obj) {
                    v.closest_point_on_poly_vehicle(&other).0
                } else {
                    let gx = c.thread.table_get(&obj, &Value::str("getX"))?;
                    let gy = c.thread.table_get(&obj, &Value::str("getY"))?;
                    let ox = pz_kahlua::exec::raw_tonumber(&c.thread.call1(&gx, &[obj.clone()])?)
                        .unwrap_or(0.0) as f32;
                    let oy = pz_kahlua::exec::raw_tonumber(&c.thread.call1(&gy, &[obj])?)
                        .unwrap_or(0.0) as f32;
                    v.closest_point_on_poly(ox, oy).0
                }
            }
        };
        Ok(c.push(f(d)))
    });
    b.method("DistToProper", |c| {
        let v = this_vehicle(c)?;
        let obj = c.arg(1);
        if obj.is_nil() {
            return Err(pz_kahlua::LuaError::Runtime {
                class: "java.lang.NullPointerException",
                message: String::new(),
            });
        }
        let d = if let Some(other) = vlua::vehicle_from_value(&obj) {
            v.closest_point_on_poly_vehicle(&other).0.sqrt()
        } else {
            let gx = c.thread.table_get(&obj, &Value::str("getX"))?;
            let gy = c.thread.table_get(&obj, &Value::str("getY"))?;
            let ox = pz_kahlua::exec::raw_tonumber(&c.thread.call1(&gx, &[obj.clone()])?)
                .unwrap_or(0.0) as f32;
            let oy = pz_kahlua::exec::raw_tonumber(&c.thread.call1(&gy, &[obj])?)
                .unwrap_or(0.0) as f32;
            v.closest_point_on_poly(ox, oy).0.sqrt()
        };
        Ok(c.push(f(d)))
    });
    vmethod!(b, "getScriptName", |v, c| Value::str(&v.script_name()));
    // The same object `ScriptManager` gives for the script.
    vmethod!(b, "getScript", |v, c| v.script().map_or(Value::Nil, |s| {
        crate::bind_scripts::script_value(Some(&pz_scripts::ScriptRef::from_shared(s)))
    }));
    vmethod!(b, "getPartById", |v, c| {
        let id = str_arg(c, 1);
        id.and_then(|id| v.part_by_id(&id))
            .map_or(Value::Nil, |p| vlua::part_value(&p))
    });
    vmethod!(b, "getPartIndex", |v, c| {
        Value::from(str_arg(c, 1).map_or(-1, |id| v.part_index(&id)))
    });
    vmethod!(b, "getBrakingForce", |v, c| f(v.braking_force()));
    // As any `IsoObject`: a vehicle has neither a name nor a sprite.
    for name in ["getName", "getSprite", "getProperties", "getTextureName", "getSpriteName"] {
        b.method(name, |c| Ok(c.push(Value::Nil)));
    }
    vmethod!(b, "getPartByIndex", |v, c| v
        .part_by_index(int_arg(c, 1))
        .map_or(Value::Nil, |p| vlua::part_value(&p)));
    vmethod!(b, "getPartCount", |v, c| Value::Num(v.part_count() as f64));
    vmethod!(b, "getBattery", |v, c| v
        .battery()
        .map_or(Value::Nil, |p| vlua::part_value(&p)));
    vmethod!(b, "getHeater", |v, c| v
        .heater()
        .map_or(Value::Nil, |p| vlua::part_value(&p)));
    vmethod!(b, "getGasTank", |v, c| v
        .gas_tank()
        .map_or(Value::Nil, |p| vlua::part_value(&p)));
    vmethod!(b, "getBatteryCharge", |v, c| f(v.battery_charge()));
    vmethod!(b, "isEngineRunning", |v, c| Value::Bool(
        v.is_engine_running()
    ));
    vmethod!(b, "isEngineStarted", |v, c| Value::Bool(
        v.is_engine_started()
    ));
    vmethod!(b, "isEngineWorking", |v, c| Value::Bool(
        run(c, || v.is_engine_working())
    ));
    vmethod!(b, "hasEnoughGasToRun", |v, c| Value::Bool(
        v.has_enough_gas_to_run()
    ));
    vmethod!(b, "getEngineQuality", |v, c| Value::Num(
        v.engine_quality() as f64
    ));
    vmethod!(b, "getEngineLoudness", |v, c| Value::Num(
        v.engine_loudness() as f64
    ));
    vmethod!(b, "getEnginePower", |v, c| Value::Num(
        v.engine_power() as f64
    ));
    vmethod!(b, "getEngineSpeed", |v, c| Value::Num(v.engine_speed()));
    vmethod!(b, "getMaxSpeed", |v, c| f(v.max_speed()));
    vmethod!(b, "getMass", |v, c| f(v.mass()));
    vmethod!(b, "getTransmissionNumber", |v, c| Value::Num(
        v.transmission_number() as f64
    ));
    vmethod!(b, "getCurrentSpeedKmHour", |v, c| f(v.current_speed_kmh()));
    vmethod!(b, "getCurrentSteering", |v, c| f(v.current_steering()));
    vmethod!(b, "getBrakeSpeedBetweenUpdate", |v, c| f(
        v.brake_speed_between_update()
    ));
    vmethod!(b, "isDoingOffroad", |v, c| Value::Bool(
        v.is_doing_offroad()
    ));
    vmethod!(b, "getOffroadEfficiency", |v, c| f(v.offroad_efficiency()));
    vmethod!(b, "getHeadlightsOn", |v, c| Value::Bool(v.headlights_on()));
    vmethod!(b, "setHeadlightsOn", |v, c| {
        v.set_headlights_on(bool_arg(c, 1));
        Value::Nil
    });
    vmethod!(b, "hasLightbar", |v, c| Value::Bool(v.has_lightbar()));
    vmethod!(b, "getLightbarLightsMode", |v, c| Value::Num(
        v.lightbar_lights_mode() as f64
    ));
    vmethod!(b, "setLightbarLightsMode", |v, c| {
        v.set_lightbar_lights_mode(int_arg(c, 1));
        Value::Nil
    });
    vmethod!(b, "getLightbarSirenMode", |v, c| Value::Num(
        v.lightbar_siren_mode() as f64
    ));
    vmethod!(b, "setLightbarSirenMode", |v, c| {
        v.set_lightbar_siren_mode(int_arg(c, 1));
        Value::Nil
    });
    vmethod!(b, "sirenShutoffTimeExpired", |v, c| Value::Bool(
        v.siren_shutoff_time_expired()
    ));
    vmethod!(b, "getDriver", |v, c| {
        // Characters are bound by the character port; the driver is only
        // tested for presence here.
        if v.driver().is_some() {
            Value::Bool(true)
        } else {
            Value::Nil
        }
    });
    vmethod!(b, "setNeedPartsUpdate", |v, c| {
        v.set_need_parts_update(bool_arg(c, 1));
        Value::Nil
    });
    vmethod!(b, "needPartsUpdate", |v, c| Value::Bool(
        v.need_parts_update()
    ));
    for name in [
        "transmitPartModData",
        "transmitPartUsedDelta",
        "transmitPartCondition",
        "transmitPartItem",
        "transmitPartDoor",
        "transmitPartWindow",
        "transmitEngine",
    ] {
        b.method(name, |c| Ok(c.push(Value::Nil)));
    }
    vmethod!(b, "updatePartStats", |v, c| {
        v.update_part_stats();
        Value::Nil
    });
    vmethod!(b, "updateBulletStats", |v, c| {
        v.update_bullet_stats();
        Value::Nil
    });
    vmethod!(b, "updateTotalMass", |v, c| {
        v.update_total_mass();
        Value::Nil
    });
    vmethod!(b, "getSquare", |_v, c| Value::Nil);
    vmethod!(b, "permanentlyRemove", |v, c| {
        run(c, || v.permanently_remove());
        Value::Nil
    });
    vmethod!(b, "removeFromWorld", |v, c| {
        run(c, || v.remove_from_world());
        Value::Nil
    });
    vmethod!(b, "setAddThumpWorldSound", |v, c| {
        v.set_add_thump_world_sound(bool_arg(c, 1));
        Value::Nil
    });
    vmethod!(b, "windowsOpen", |v, c| Value::Num(v.windows_open() as f64));
    vmethod!(b, "setTireRemoved", |v, c| {
        v.set_tire_removed(int_arg(c, 1), bool_arg(c, 2));
        Value::Nil
    });
    vmethod!(b, "setTireInflation", |v, c| {
        v.set_tire_inflation(int_arg(c, 1), num_arg(c, 2) as f32);
        Value::Nil
    });
    vmethod!(b, "isGoodCar", |v, c| Value::Bool(v.is_good_car()));
    vmethod!(b, "setGoodCar", |v, c| {
        v.set_good_car(bool_arg(c, 1));
        Value::Nil
    });
    vmethod!(b, "setEngineFeature", |v, c| {
        v.set_engine_feature(int_arg(c, 1), int_arg(c, 2), int_arg(c, 3));
        Value::Nil
    });
    vmethod!(b, "getVehicleType", |v, c| Value::str(&v.vehicle_type()));
    vmethod!(b, "getChoosenParts", |v, c| Value::Object(Rc::new(
        LuaChoosenParts(v.clone())
    )));
    vmethod!(b, "setAlarmed", |v, c| {
        v.set_alarmed(bool_arg(c, 1));
        Value::Nil
    });
    vmethod!(b, "isAlarmed", |v, c| Value::Bool(v.is_alarmed()));
    vmethod!(b, "getMaxPassengers", |v, c| Value::Num(
        v.max_passengers() as f64
    ));
    vmethod!(b, "getPassengerDoor", |v, c| v
        .passenger_door(int_arg(c, 1))
        .map_or(Value::Nil, |p| vlua::part_value(&p)));
    vmethod!(b, "getPassengerDoor2", |v, c| v
        .passenger_door2(int_arg(c, 1))
        .map_or(Value::Nil, |p| vlua::part_value(&p)));
    vmethod!(b, "getPassengerArea", |v, c| opt(
        v.passenger_area(int_arg(c, 1))
    ));
    vmethod!(b, "getKeyId", |v, c| Value::Num(v.key_id() as f64));
    vmethod!(b, "getMechanicalID", |v, c| Value::Num(
        v.st().mechanical_id as f64
    ));
    vmethod!(b, "isHotwired", |v, c| Value::Bool(v.is_hotwired()));
    vmethod!(b, "isKeysInIgnition", |v, c| Value::Bool(
        v.is_keys_in_ignition()
    ));
    vmethod!(b, "getAreaCenter", |v, c| {
        // Vector2 is bound by the iso port; a {x, y} table stands in.
        match str_arg(c, 1).and_then(|a| v.area_center(&a)) {
            Some(p) => {
                let t = TableRef::new();
                t.set_str("x", f(p.x));
                t.set_str("y", f(p.y));
                Value::Table(t)
            }
            None => Value::Nil,
        }
    });
    vmethod!(
        b,
        "getLightCount",
        |v, c| Value::Num(v.light_count() as f64)
    );
    vmethod!(b, "getLightByIndex", |v, c| v
        .light_by_index(int_arg(c, 1))
        .map_or(Value::Nil, |p| vlua::part_value(&p)));
    vmethod!(b, "getRust", |v, c| f(v.st().rust));
    vmethod!(b, "getColorHue", |v, c| f(v.st().color_hue));
    vmethod!(b, "getColorSaturation", |v, c| f(v.st().color_saturation));
    vmethod!(b, "getColorValue", |v, c| f(v.st().color_value));
    vmethod!(b, "getSkinIndex", |v, c| Value::Num(
        v.st().skin_index as f64
    ));
    vmethod!(b, "isBurnt", |v, c| Value::Bool(v.is_burnt()));
    vmethod!(b, "isSmashed", |v, c| Value::Bool(v.is_smashed()));
    vmethod!(b, "getRemainingFuelPercentage", |v, c| {
        f(v.gas_tank().map_or(0.0, |g| {
            g.container_content_amount() / g.container_capacity() as f32 * 100.0
        }))
    });
    vmethod!(b, "getPartForSeatContainer", |v, c| v
        .part_for_seat_container(int_arg(c, 1))
        .map_or(Value::Nil, |p| vlua::part_value(&p)));
    vmethod!(b, "isInArea", |v, c| {
        // isInArea(areaId, chr): characters are not bound here; a table
        // with x/y is accepted.
        let area = str_arg(c, 1);
        let pos = match c.arg(2) {
            Value::Table(t) => t.get_str("x").as_num().zip(t.get_str("y").as_num()),
            _ => None,
        };
        match (area, pos) {
            (Some(a), Some((x, y))) => Value::Bool(v.is_in_area(&a, x as f32, y as f32)),
            _ => Value::Bool(false),
        }
    });
    vmethod!(b, "repair", |v, c| {
        let parts = v.parts();
        run(c, || {
            for p in parts {
                p.repair();
            }
        });
        Value::Nil
    });
    vmethod!(b, "tryStartEngine", |v, c| {
        let k = bool_arg(c, 1);
        run(c, || v.try_start_engine(k));
        Value::Nil
    });
    vmethod!(b, "shutOff", |v, c| {
        v.shut_off(pz_vehicles::engine::EngineReason::TurnedOff);
        Value::Nil
    });
    vmethod!(b, "getUpVectorDot", |v, c| f(v.up_vector_dot()));
    seats::register(&b);
    animals::register(&b);
    workshop::register(&b);
}

fn register_part(thread: &mut Thread) {
    let b = expose_class(thread, vlua::VEHICLE_PART_CLASS, None);
    pmethod!(b, "getVehicle", |p, c| vlua::vehicle_value(&p.vehicle()));
    pmethod!(b, "getId", |p, c| opt(p.id()));
    pmethod!(b, "getIndex", |p, c| {
        let v = p.vehicle();
        Value::Num(
            v.parts()
                .iter()
                .position(|x| Rc::ptr_eq(x, &p))
                .map_or(-1, |i| i as i32) as f64,
        )
    });
    pmethod!(b, "getScriptPart", |p, c| match (p.vehicle().script(), p.id()) {
        (Some(script), Some(id)) => crate::bind_scripts::vehicles::part_of(&script, &id),
        _ => Value::Nil,
    });
    pmethod!(b, "getArea", |p, c| opt(p.area()));
    pmethod!(b, "getCategory", |p, c| opt(p.st().category.clone()));
    pmethod!(b, "getItemType", |p, c| p
        .item_type()
        .map_or(Value::Nil, |t| crate::bind_java_util::list_value(
            (t).into_iter().map(Value::from).collect()
        )));
    pmethod!(b, "getInventoryItem", |p, c| p
        .item()
        .map_or(Value::Nil, |i| vlua::item_value(&i)));
    pmethod!(b, "setInventoryItem", |p, c| {
        let item = vlua::item_from_value(&c.arg(1)).map(PartItem::Item);
        let skill = int_arg(c, 2);
        run(c, || p.set_inventory_item(item, skill));
        Value::Nil
    });
    pmethod!(b, "getCondition", |p, c| Value::Num(p.condition() as f64));
    pmethod!(b, "setCondition", |p, c| {
        let n = int_arg(c, 1);
        p.set_condition(n);
        Value::Nil
    });
    pmethod!(b, "damage", |p, c| {
        let n = int_arg(c, 1);
        p.damage(n);
        Value::Nil
    });
    pmethod!(b, "getModData", |p, c| Value::Table(p.mod_data()));
    pmethod!(b, "hasModData", |p, c| Value::Bool(p.has_mod_data()));
    pmethod!(b, "getLastUpdated", |p, c| f(p.st().last_updated));
    pmethod!(b, "isContainer", |p, c| Value::Bool(p.is_container()));
    pmethod!(b, "getContainerCapacity", |p, c| Value::Num(
        p.container_capacity() as f64
    ));
    pmethod!(b, "setContainerCapacity", |p, c| {
        p.set_container_capacity(int_arg(c, 1));
        Value::Nil
    });
    pmethod!(b, "getContainerContentAmount", |p, c| f(
        p.container_content_amount()
    ));
    pmethod!(b, "setContainerContentAmount", |p, c| {
        let amount = num_arg(c, 1) as f32;
        let (force, no_mass) = if c.nargs() > 2 {
            (bool_arg(c, 2), bool_arg(c, 3))
        } else {
            (false, false)
        };
        p.set_container_content_amount(amount, force, no_mass);
        Value::Nil
    });
    pmethod!(b, "getContainerContentType", |p, c| opt(
        p.container_content_type()
    ));
    pmethod!(b, "getContainerSeatNumber", |p, c| Value::Num(
        p.container_seat_number() as f64
    ));
    pmethod!(b, "isSeat", |p, c| Value::Bool(p.is_seat()));
    pmethod!(b, "isInventoryItemUninstalled", |p, c| Value::Bool(
        p.is_inventory_item_uninstalled()
    ));
    pmethod!(b, "getLuaFunction", |p, c| opt(
        str_arg(c, 1).and_then(|n| p.lua_function(&n))
    ));
    pmethod!(b, "getTable", |p, c| str_arg(c, 1)
        .and_then(|n| p.table(&n))
        .map_or(Value::Nil, Value::Table));
    pmethod!(b, "getDoor", |p, c| vlua::door_value(&p));
    pmethod!(b, "getWindow", |p, c| vlua::window_value(&p));
    pmethod!(b, "getLight", |p, c| vlua::light_value(&p));
    pmethod!(b, "getVehicleEngine", |p, c| vlua::engine_value(&p));
    pmethod!(b, "getChildWindow", |p, c| p
        .child_window()
        .map_or(Value::Nil, |w| vlua::part_value(&w)));
    pmethod!(b, "getParent", |p, c| p
        .parent()
        .map_or(Value::Nil, |w| vlua::part_value(&w)));
    pmethod!(
        b,
        "getChildCount",
        |p, c| Value::Num(p.child_count() as f64)
    );
    pmethod!(b, "getChild", |p, c| p
        .child(int_arg(c, 1).max(0) as usize)
        .map_or(Value::Nil, |w| vlua::part_value(&w)));
    pmethod!(
        b,
        "getWheelIndex",
        |p, c| Value::Num(p.wheel_index() as f64)
    );
    pmethod!(b, "createSpotLight", |p, c| {
        p.create_spot_light(
            num_arg(c, 1) as f32,
            num_arg(c, 2) as f32,
            num_arg(c, 3) as f32,
            num_arg(c, 4) as f32,
            num_arg(c, 5) as f32,
            int_arg(c, 6),
        );
        Value::Nil
    });
    pmethod!(b, "createSpotLightColor", |p, c| {
        p.create_spot_light_color(
            num_arg(c, 1) as f32,
            num_arg(c, 2) as f32,
            num_arg(c, 3) as f32,
            num_arg(c, 4) as f32,
            num_arg(c, 5) as f32,
            int_arg(c, 6),
            num_arg(c, 7) as f32,
            num_arg(c, 8) as f32,
            num_arg(c, 9) as f32,
        );
        Value::Nil
    });
    pmethod!(b, "setLightActive", |p, c| {
        p.set_light_active(bool_arg(c, 1));
        Value::Nil
    });
    pmethod!(b, "getLightDistance", |p, c| f(p.light_distance()));
    pmethod!(b, "getLightIntensity", |p, c| f(p.light_intensity()));
    pmethod!(b, "getLightFocusing", |p, c| f(p.light_focusing()));
    pmethod!(b, "getDeviceData", |p, c| {
        if p.st().device_data.is_some() {
            Value::Object(Rc::new(LuaDeviceData(DeviceOwner::Part(p.clone()))))
        } else {
            Value::Nil
        }
    });
    pmethod!(b, "createSignalDevice", |p, c| {
        p.create_signal_device();
        Value::Object(Rc::new(LuaDeviceData(DeviceOwner::Part(p.clone()))))
    });
    pmethod!(b, "setRandomCondition", |p, c| {
        let item = vlua::item_from_value(&c.arg(1));
        run(c, || p.set_random_condition(item.as_ref()));
        Value::Nil
    });
    pmethod!(b, "setGeneralCondition", |p, c| {
        let item = vlua::item_from_value(&c.arg(1));
        let (q, ch) = (num_arg(c, 2) as f32, num_arg(c, 3) as f32);
        p.set_general_condition(item.as_ref(), q, ch);
        Value::Nil
    });
    pmethod!(b, "isSpecificItem", |p, c| Value::Bool(
        p.st().specific_item
    ));
    pmethod!(b, "getWheelFriction", |p, c| f(p.st().wheel_friction));
    pmethod!(b, "getSuspensionDamping", |p, c| f(p
        .st()
        .suspension_damping));
    pmethod!(b, "getSuspensionCompression", |p, c| f(p
        .st()
        .suspension_compression));
    pmethod!(b, "getEngineLoudness", |p, c| f(p.st().engine_loudness));
    // `doInventoryItemStats(item, skill)`: what the part takes from the item
    // that is in it.
    b.method("doInventoryItemStats", |c| {
        let p = this_part(c)?;
        let item = vlua::item_from_value(&c.arg(1)).map(PartItem::Item);
        p.do_inventory_item_stats(item.as_ref(), int_arg(c, 2));
        Ok(0)
    });
    pmethod!(b, "getMechanicSkillInstaller", |p, c| Value::Num(
        p.st().mechanic_skill_installer as f64
    ));
    pmethod!(b, "getDurability", |p, c| f(p.st().durability));
    pmethod!(b, "setModelVisible", |p, c| {
        if let Some(id) = str_arg(c, 1) {
            p.set_model_visible(&id, bool_arg(c, 2));
        }
        Value::Nil
    });
    pmethod!(b, "repair", |p, c| {
        run(c, || p.repair());
        Value::Nil
    });
    pmethod!(b, "getItemContainer", |p, c| {
        crate::bind_item_container::part_container(&p)
            .map_or(Value::Nil, |container| crate::bind_item_container::container_value(&container))
    });
    let _ = part_arg;
}

fn register_door_window_light(thread: &mut Thread) {
    let b = expose_class(thread, vlua::VEHICLE_DOOR_CLASS, None);
    macro_rules! door {
        ($name:literal, |$d:ident, $c:ident| $body:expr) => {
            b.method($name, |$c| {
                let p = with_this::<LuaDoor, _>($c, |d| d.0.clone())?;
                let r: Value = {
                    let mut st = p.st_mut();
                    let $d = st.door.as_mut().unwrap();
                    $body
                };
                Ok($c.push(r))
            });
        };
    }
    door!("isOpen", |d, c| Value::Bool(d.open));
    door!("isLocked", |d, c| Value::Bool(d.locked));
    door!("isLockBroken", |d, c| Value::Bool(d.lock_broken));
    door!("setOpen", |d, c| {
        d.open = bool_arg(c, 1);
        Value::Nil
    });
    door!("setLocked", |d, c| {
        d.locked = bool_arg(c, 1);
        Value::Nil
    });
    door!("setLockBroken", |d, c| {
        d.lock_broken = bool_arg(c, 1);
        Value::Nil
    });

    let b = expose_class(thread, vlua::VEHICLE_WINDOW_CLASS, None);
    b.method("isOpen", |c| {
        let p = with_this::<LuaWindow, _>(c, |d| d.0.clone())?;
        let r = p.st().window.is_some_and(|w| w.open);
        Ok(c.push(r))
    });
    b.method("isOpenable", |c| {
        let p = with_this::<LuaWindow, _>(c, |d| d.0.clone())?;
        let r = p.st().window.is_some_and(|w| w.openable);
        Ok(c.push(r))
    });
    b.method("setOpen", |c| {
        let p = with_this::<LuaWindow, _>(c, |d| d.0.clone())?;
        p.set_window_open(bool_arg(c, 1));
        Ok(0)
    });
    b.method("setOpenDelta", |c| {
        let p = with_this::<LuaWindow, _>(c, |d| d.0.clone())?;
        if let Some(w) = p.st_mut().window.as_mut() {
            w.open_delta = (num_arg(c, 1) as f32).clamp(0.0, 1.0);
        }
        Ok(0)
    });
    b.method("getHealth", |c| {
        let p = with_this::<LuaWindow, _>(c, |d| d.0.clone())?;
        Ok(c.push(p.condition()))
    });
    b.method("isDestroyed", |c| {
        let p = with_this::<LuaWindow, _>(c, |d| d.0.clone())?;
        Ok(c.push(p.condition() == 0))
    });
    b.method("isHittable", |c| {
        let p = with_this::<LuaWindow, _>(c, |d| d.0.clone())?;
        Ok(c.push(p.window_is_hittable()))
    });
    b.method("damage", |c| {
        let p = with_this::<LuaWindow, _>(c, |d| d.0.clone())?;
        p.window_damage(int_arg(c, 1));
        Ok(0)
    });
    b.method("hit", |c| {
        let p = with_this::<LuaWindow, _>(c, |d| d.0.clone())?;
        p.hit_window();
        Ok(0)
    });
    b.method("getPart", |c| {
        let p = with_this::<LuaWindow, _>(c, |d| d.0.clone())?;
        Ok(c.push(vlua::part_value(&p)))
    });

    let b = expose_class(thread, vlua::VEHICLE_LIGHT_CLASS, None);
    b.method("getActive", |c| {
        let p = with_this::<LuaLight, _>(c, |d| d.0.clone())?;
        let r = p.st().light.as_ref().is_some_and(|l| l.active);
        Ok(c.push(r))
    });
    b.method("setActive", |c| {
        let p = with_this::<LuaLight, _>(c, |d| d.0.clone())?;
        if let Some(l) = p.st_mut().light.as_mut() {
            l.active = bool_arg(c, 1);
        }
        Ok(0)
    });
    b.method("getIntensity", |c| {
        let p = with_this::<LuaLight, _>(c, |d| d.0.clone())?;
        let r = p.st().light.as_ref().map_or(0.0, |l| l.intensity);
        Ok(c.push(r as f64))
    });
    b.method("getFocusing", |c| {
        let p = with_this::<LuaLight, _>(c, |d| d.0.clone())?;
        let r = p.st().light.as_ref().map_or(0, |l| l.focusing);
        Ok(c.push(r))
    });

    let b = expose_class(thread, vlua::VEHICLE_ENGINE_CLASS, None);
    b.method("getState", |c| {
        let p = with_this::<LuaEngine, _>(c, |d| d.0.clone())?;
        let r = p
            .st()
            .engine
            .as_ref()
            .map(|e| e.state.name())
            .unwrap_or("Idle");
        Ok(c.push(r))
    });
    b.method("isRunning", |c| {
        let p = with_this::<LuaEngine, _>(c, |d| d.0.clone())?;
        let r = p.st().engine.as_ref().is_some_and(|e| e.is_running());
        Ok(c.push(r))
    });
}

/// The vehicle script a method is called on.
fn this_script(c: &NativeCall<'_>) -> LuaResult<Rc<std::cell::RefCell<pz_scripts::objects::vehicles::VehicleScript>>> {
    if let Value::Object(o) = c.arg(0) {
        let handle = o.as_any().downcast_ref::<crate::bind_scripts::ScriptHandle>();
        if let Some(script) = handle.and_then(|h| h.root.downcast()) {
            return Ok(script);
        }
    }
    with_this::<LuaVehicleScript, _>(c, |s| s.0.clone())
}

fn register_script(thread: &mut Thread) {
    let b = expose_class(thread, vlua::VEHICLE_SCRIPT_CLASS, None);
    macro_rules! smethod {
        ($name:literal, |$s:ident| $body:expr) => {
            b.method($name, |c| {
                let s = this_script(c)?;
                let $s = s.borrow();
                let r: Value = $body;
                Ok(c.push(r))
            });
        };
    }
    smethod!("getName", |s| opt(s.name().map(str::to_string)));
    smethod!("getFullName", |s| Value::str(&s.full_name()));
    smethod!("getMass", |s| f(s.mass()));
    smethod!("getGearRatioCount", |s| Value::Num(
        s.gear_ratio_count() as f64
    ));
    smethod!("getEngineForce", |s| f(s.engine_force()));
    smethod!("getEngineLoudness", |s| Value::Num(
        s.engine_loudness() as f64
    ));
    smethod!(
        "getEngineQuality",
        |s| Value::Num(s.engine_quality() as f64)
    );
    smethod!("getEngineIdleSpeed", |s| f(s.engine_idle_speed()));
    smethod!("getMaxSpeed", |s| f(s.max_speed));
    smethod!("getOffroadEfficiency", |s| f(s.offroad_efficiency()));
    smethod!("getPartCount", |s| Value::Num(s.part_count() as f64));
    smethod!("getPassengerCount", |s| Value::Num(
        s.passenger_count() as f64
    ));
    smethod!("getWheelCount", |s| Value::Num(s.wheel_count() as f64));
    smethod!("getAreaCount", |s| Value::Num(s.area_count() as f64));
    smethod!("getSeats", |s| Value::Num(s.seats() as f64));
    smethod!("getMechanicType", |s| Value::Num(s.mechanic_type() as f64));
    smethod!("getEngineRepairLevel", |s| Value::Num(
        s.engine_repair_level() as f64
    ));
    smethod!("getPlayerDamageProtection", |s| f(
        s.player_damage_protection()
    ));
    smethod!("getCarModelName", |s| opt(s
        .car_model_name()
        .map(str::to_string)));
    smethod!("getCarMechanicsOverlay", |s| opt(s
        .car_mechanics_overlay()
        .map(str::to_string)));
    smethod!("getStorageCapacity", |s| Value::Num(
        s.storage_capacity() as f64
    ));
    smethod!("getFrontEndHealth", |s| Value::Num(
        s.front_end_health() as f64
    ));
    smethod!("getRearEndHealth", |s| Value::Num(
        s.rear_end_health() as f64
    ));
    smethod!("getHeadlightConfigLevel", |s| Value::Num(
        s.headlight_config_level() as f64
    ));
}

pub const VEHICLE_TYPE_CLASS: &str = "zombie.vehicles.VehicleType";

/// A `VehicleType` (zone spawn list).
pub struct LuaVehicleType(pub Rc<pz_vehicles::vehicle_type::VehicleType>);

impl LuaObject for LuaVehicleType {
    fn class_name(&self) -> &str {
        VEHICLE_TYPE_CLASS
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn vehicle_type_value(t: Option<Rc<pz_vehicles::vehicle_type::VehicleType>>) -> Value {
    match t {
        Some(t) => Value::Object(Rc::new(LuaVehicleType(t))),
        None => Value::Nil,
    }
}

fn register_vehicle_type(thread: &mut Thread) {
    use pz_vehicles::vehicle_type as vt;
    let b = expose_class(thread, VEHICLE_TYPE_CLASS, None);
    let s = |c: &NativeCall<'_>, i: usize| match c.arg(i) {
        Value::Str(s) => s.to_string(),
        _ => String::new(),
    };
    b.static_fn("getTypeFromName", move |c| {
        let n = s(c, 0);
        Ok(c.push(vehicle_type_value(vt::type_from_name(&n))))
    });
    b.static_fn("hasTypeForZone", move |c| {
        let n = s(c, 0);
        Ok(c.push(vt::has_type_for_zone(&n)))
    });
    b.static_fn("getRandomVehicleType", move |c| {
        let n = s(c, 0);
        let normal = !matches!(c.arg(1), Value::Bool(false));
        Ok(c.push(vehicle_type_value(vt::random_vehicle_type(&n, normal))))
    });
    b.static_fn("Reset", |_| {
        vt::reset();
        Ok(0)
    });
    b.method("getBaseVehicleQuality", |c| {
        let q = with_this::<LuaVehicleType, _>(c, |t| t.0.base_vehicle_quality)?;
        Ok(c.push(f(q)))
    });
    b.method("getRandomBaseVehicleQuality", |c| {
        let t = with_this::<LuaVehicleType, _>(c, |t| t.0.clone())?;
        Ok(c.push(f(t.random_base_vehicle_quality())))
    });
    b.method("getChanceToSpawnKey", |c| {
        let k = with_this::<LuaVehicleType, _>(c, |t| t.0.chance_to_spawn_key)?;
        Ok(c.push(k as f64))
    });
}

fn register_collections(thread: &mut Thread) {
    // `java.util.ArrayList` is bind_java_util's; string lists are built with
    // `bind_java_util::list_value`.
    let b = expose_class(thread, CHOOSEN_PARTS_CLASS, None);
    b.method("get", |c| {
        let k = str_arg(c, 1);
        let v = with_this::<LuaChoosenParts, _>(c, |m| m.0.clone())?;
        let r = k.and_then(|k| {
            v.st()
                .choosen_parts
                .iter()
                .find(|(a, _)| *a == *k)
                .map(|(_, b)| b.clone())
        });
        Ok(c.push(opt(r)))
    });
    b.method("put", |c| {
        let (k, val) = (str_arg(c, 1), str_arg(c, 2));
        let v = with_this::<LuaChoosenParts, _>(c, |m| m.0.clone())?;
        if let (Some(k), Some(val)) = (k, val) {
            let mut st = v.st_mut();
            match st.choosen_parts.iter_mut().find(|(a, _)| *a == *k) {
                Some(e) => e.1 = val.to_string(),
                None => st.choosen_parts.push((k.to_string(), val.to_string())),
            }
        }
        Ok(0)
    });
}

/// Registers the vehicle classes and installs the item conversions the
/// vehicle runtime uses.
pub fn register(thread: &mut Thread) {
    register_vehicle(thread);
    seats::register_classes(thread);
    register_part(thread);
    register_door_window_light(thread);
    workshop::register_seat_place(thread);
    register_script(thread);
    register_collections(thread);
    register_vehicle_type(thread);
    vlua::install_item_conversions(
        Rc::new(|i: &ItemRef| item_value(i)),
        Rc::new(|v: &Value| item_of(v)),
    );
    let _: Option<&BaseVehicle> = None;
}

#[cfg(test)]
mod item_binding_tests {
    use pz_inventory::item::InventoryItem;
    use pz_inventory::template::{ItemClass, ItemTemplate};
    use pz_kahlua::{Thread, Value};
    use std::cell::RefCell;
    use std::rc::Rc;

    /// Registering the vehicle bindings after the item bindings must leave
    /// ordinary items working (the vehicle module once re-registered
    /// `InventoryItem` methods that only accepted its own item type).
    #[test]
    fn items_keep_their_methods_after_vehicle_bindings() {
        let mut t = Thread::new(pz_kahlua::TableRef::new());
        pz_kahlua::stdlib::install(&mut t, None).unwrap();
        crate::bind_java_util::register(&mut t);
        crate::bind_globals::register(&mut t);
        crate::bind_items::register(&mut t);
        super::register(&mut t);
        let mut tpl = ItemTemplate::new(ItemClass::Normal, "Base", "Tire");
        tpl.condition_max = 100;
        tpl.vehicle_part.brake_force = 2.5;
        let item = Rc::new(RefCell::new(InventoryItem::create(Rc::new(tpl), 1)));
        // Items reach Lua the same way from both modules.
        t.globals().set_str("item", super::item_value(&item));
        t.globals()
            .set_str("same", crate::bind_items::item_value(&item));
        let f = pz_kahlua::stdlib::load_string(
            "item:setMaxCapacity(7)\n\
             return item:getFullType(), item:getCondition(), item:getBrakeForce(),\n\
             item:getMaxCapacity(), item == same, item.getDeviceData",
            Some("test"),
            t.globals().clone(),
        )
        .unwrap();
        let r = t
            .pcall(&f, &[])
            .map_err(|(m, _)| pz_kahlua::exec::java_value_of(&m))
            .unwrap();
        assert_eq!(pz_kahlua::exec::java_value_of(&r[0]), "Base.Tire");
        assert!(matches!(r[1], Value::Num(n) if n == 100.0));
        assert!(matches!(r[2], Value::Num(n) if n == 2.5));
        assert!(matches!(r[3], Value::Num(n) if n == 7.0));
        assert!(matches!(r[4], Value::Bool(true)));
        // `getDeviceData` is `Radio`'s, not `ComboItem`'s.
        assert!(matches!(r[5], Value::Nil));
        assert_eq!(
            super::item_of(&super::item_value(&item)).map(|i| Rc::ptr_eq(&i, &item)),
            Some(true)
        );
    }

    #[test]
    fn vehicle_closest_point_on_poly_and_dist_to_squared() {
        let mut t = Thread::new(pz_kahlua::TableRef::new());
        pz_kahlua::stdlib::install(&mut t, None).unwrap();
        crate::bind_java_util::register(&mut t);
        crate::bind_globals::register(&mut t);
        crate::bind_dead_body::register(&mut t);
        crate::bind_characters::register_shared(&mut t);
        crate::bind_character_sim::register_shared(&mut t);
        super::register(&mut t);

        let v = pz_vehicles::vehicle::BaseVehicle::new();
        v.set_position(10.0, 20.0, 0.0);
        let body = Rc::new(RefCell::new(pz_world::save::visual::IsoDeadBody::for_tests(
            13.0, 24.0, 0.0,
        )));
        let sm = crate::bind_registry::shared_script_manager();
        let mut chr = pz_characters::character::GameCharacter::new(
            &sm,
            pz_characters::CharacterKind::Player,
        );
        chr.set_x(13.0);
        chr.set_y(24.0);
        let chr = Rc::new(RefCell::new(chr));

        t.globals().set_str("v", pz_vehicles::lua::vehicle_value(&v));
        t.globals().set_str("b", crate::bind_dead_body::dead_body_value(&body));
        t.globals().set_str("p", crate::bind_character_sim::character_value(&chr));

        let f = pz_kahlua::stdlib::load_string(
            r#"
            local function assert(ok, msg) if not ok then error(msg or "fail") end end
            local out = { x = 0, y = 0, set = function(self, x, y) self.x = x; self.y = y end }
            local d_poly = v:getClosestPointOnPoly(13.0, 24.0, out)
            assert(d_poly >= 0)
            local d_v = v:DistToSquared(p)
            local d_p = p:DistToSquared(v)
            local d_b = b:DistToSquared(v)
            assert(math.abs(d_v - d_poly) < 1e-4)
            assert(math.abs(d_p - d_poly) < 1e-4)
            assert(math.abs(d_b - d_poly) < 1e-4)
            assert(math.abs(p:DistToProper(v) - math.sqrt(d_poly)) < 1e-4)
            assert(v:DistTo(13, 24) == 7)
            -- The coordinate overload is the plain squared distance to the
            -- vehicle position (3^2 + 4^2), not the distance to its polygon.
            assert(v:DistToSquared(13, 24) == 25)
            "#,
            Some("vehicle_poly_dist"),
            t.globals().clone(),
        )
        .unwrap();
        t.pcall(&f, &[])
            .map_err(|(m, tr)| format!("{m:?}\n{tr}"))
            .unwrap();
    }
}
