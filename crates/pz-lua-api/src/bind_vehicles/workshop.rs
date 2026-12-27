//! The rest of what the menus, the workshop and the trailers ask of a
//! vehicle: fitting parts, colour, rust, blood, engine and alarm states,
//! hitches, positions, noises and lights.

use super::{f, opt, part_arg, run, this_vehicle};
use crate::bind_character_sim::chr_from_value;
use crate::bind_misc_classes::{vector3f_value, Vector2, Vector3f};
use crate::expose::{bool_arg, expose_class, int_arg, num_arg, str_arg, ClassBuilder};
use pz_kahlua::{LuaObject, LuaResult, NativeCall, Thread, Value};
use std::rc::Rc;
use pz_sound::world_emitters::EmitterRef;
use pz_vehicles::engine::{EngineReason, EngineState};
use pz_vehicles::jmath::Vector3f as V3;
use pz_vehicles::lua::{self as vlua, LuaArg};
use pz_vehicles::part::PartRef;
use pz_vehicles::vehicle::{BaseVehicle, VehicleRef};
use pz_vehicles::env;

use super::seats::{play_at, seated_character};

macro_rules! vmethod {
    ($b:expr, $name:literal, |$v:ident, $c:ident| $body:expr) => {
        $b.method($name, |$c| {
            let $v = this_vehicle($c)?;
            let r: Value = $body;
            Ok($c.push(r))
        });
    };
}

/// A method without an answer.
macro_rules! vset {
    ($b:expr, $name:literal, |$v:ident, $c:ident| $body:expr) => {
        vmethod!($b, $name, |$v, $c| {
            $body;
            Value::Nil
        });
    };
}

/// Puts `v` in the vector given as argument `i` (a new one without it).
fn vec3_out(c: &NativeCall<'_>, i: usize, v: Option<V3>) -> Value {
    let Some(v) = v else { return Value::Nil };
    let xyz = [v.x, v.y, v.z];
    if let Value::Object(o) = c.arg(i) {
        if let Some(out) = o.as_any().downcast_ref::<Vector3f>() {
            out.set(xyz);
            return c.arg(i);
        }
    }
    vector3f_value(xyz)
}

/// `VehicleScript.Position`: a place beside or inside of a vehicle.
struct SeatPlace(pz_vehicles::geometry::PassengerPosition);

const SEAT_PLACE: &str = "zombie.scripting.objects.VehicleScript$Position";

impl LuaObject for SeatPlace {
    fn class_name(&self) -> &str {
        SEAT_PLACE
    }
    fn to_lua_string(&self) -> String {
        format!("{SEAT_PLACE}({}, {}, {})", self.0.offset.x, self.0.offset.y, self.0.offset.z)
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

pub(super) fn register_seat_place(thread: &mut Thread) {
    let b = expose_class(thread, SEAT_PLACE, None);
    fn place<R>(c: &NativeCall<'_>, f: impl FnOnce(&SeatPlace) -> R) -> LuaResult<R> {
        match c.arg(0) {
            Value::Object(o) => o.as_any().downcast_ref::<SeatPlace>().map(f),
            _ => None,
        }
        .ok_or_else(|| pz_kahlua::LuaError::runtime("expected VehicleScript.Position receiver"))
    }
    // The positions of a script itself are handles into it.
    b.method_unless::<crate::bind_scripts::ScriptHandle>("getOffset", |c| {
        let v = place(c, |p| vector3f_value([p.0.offset.x, p.0.offset.y, p.0.offset.z]))?;
        Ok(c.push(v))
    });
    b.method_unless::<crate::bind_scripts::ScriptHandle>("getArea", |c| {
        let v = place(c, |p| p.0.area.as_deref().map_or(Value::Nil, Value::str))?;
        Ok(c.push(v))
    });
}

/// The position given as a vector or as three numbers from argument 1 on,
/// and the index of the argument after it.
fn position(c: &NativeCall<'_>) -> ([f32; 3], usize) {
    if let Value::Object(o) = c.arg(1) {
        if let Some(v) = o.as_any().downcast_ref::<Vector3f>() {
            return (v.get(), 2);
        }
    }
    ([num_arg(c, 1) as f32, num_arg(c, 2) as f32, num_arg(c, 3) as f32], 4)
}

/// `canInstallPart(chr, part)` / `canUninstallPart(chr, part)`: the test
/// of the part's `install` or `uninstall` table.
fn part_test(v: &VehicleRef, part: Option<PartRef>, chr: Value, table: &str) -> bool {
    let Some(part) = part else { return false };
    let Some(test) = part.table(table).and_then(|t| t.get_str("test").as_str().map(|s| s.to_string())) else {
        return false;
    };
    vlua::call_bool(&test, &[LuaArg::Vehicle(v.clone()), LuaArg::Part(part), LuaArg::Value(chr)]) == Some(true)
}

fn trunk(v: &BaseVehicle) -> Option<PartRef> {
    ["TrunkDoor", "DoorRear", "TrunkDoorOpened"].iter().filter_map(|id| v.part_by_id(id)).find(|p| p.st().door.is_some())
}

fn other_vehicle(c: &NativeCall<'_>, i: usize) -> Option<VehicleRef> {
    vlua::vehicle_from_value(&c.arg(i))
}

/// Whether a player hears the vehicle: any within `reach` squares.
fn listener(v: &BaseVehicle, reach: f32) -> bool {
    (0..4).filter_map(crate::bind_players::player).any(|p| {
        p.try_borrow().is_ok_and(|p| (p.vars.x - v.x()).abs() < reach && (p.vars.y - v.y()).abs() < reach)
    })
}

pub(super) fn register(b: &ClassBuilder) {
    // ---- parts ----
    vmethod!(b, "canInstallPart", |v, c| {
        let (chr, part) = (c.arg(1), part_arg(c, 2));
        Value::Bool(run(c, || part_test(&v, part, chr, "install")))
    });
    vmethod!(b, "canUninstallPart", |v, c| {
        let (chr, part) = (c.arg(1), part_arg(c, 2));
        Value::Bool(run(c, || part_test(&v, part, chr, "uninstall")))
    });
    vmethod!(b, "isMechanicUIOpen", |v, c| Value::Bool(v.st().mechanic_ui_open));
    vset!(b, "setMechanicUIOpen", |v, c| v.st_mut().mechanic_ui_open = bool_arg(c, 1));
    vset!(b, "updateParts", |v, c| run(c, || v.update_parts()));
    vset!(b, "setGeneralPartCondition", |v, c| {
        let (quality, damaged) = (num_arg(c, 1) as f32, num_arg(c, 2) as f32);
        run(c, || {
            for p in v.parts() {
                let item = p.item();
                p.set_general_condition(item.as_ref(), quality, damaged);
            }
        })
    });
    vmethod!(b, "getTotalContainerItemWeight", |v, c| f(v
        .parts()
        .iter()
        .filter_map(|p| p.st().container.as_ref().map(|c| pz_vehicles::items::capacity_weight(&c.borrow())))
        .sum::<f32>()));
    vmethod!(b, "getNearestVehiclePart", |v, c| {
        let (x, y) = (num_arg(c, 1) as f32, num_arg(c, 2) as f32);
        v.nearest_bodywork_part(x, y).map_or(Value::Nil, |p| vlua::part_value(&p))
    });
    vmethod!(b, "isAnyTireMissing", |v, c| Value::Bool(
        ["TireFrontLeft", "TireFrontRight", "TireRearLeft", "TireRearRight"]
            .iter()
            .filter_map(|id| v.part_by_id(id))
            .any(|p| !p.has_item())
    ));
    vset!(b, "playPartAnim", |v, c| {
        if let (Some(p), Some(anim)) = (part_arg(c, 1).and_then(|p| p.id()), str_arg(c, 2)) {
            env::events().vehicle_event(&v, &format!("partAnim {p} {anim}"));
        }
    });
    vset!(b, "playPartSound", |v, c| {
        let sound = part_arg(c, 1)
            .and_then(|p| p.script_part())
            .and_then(|p| {
                let id = str_arg(c, 3)?;
                p.anims.as_ref()?.iter().find(|a| a.id.as_deref() == Some(&*id))?.sound.clone()
            })
            .filter(|s| !s.is_empty());
        if let Some(sound) = sound {
            play_at(&v, &sound);
        }
    });
    vset!(b, "playActorAnim", |v, c| {
        // The actor turns to the part; the action plays its own animation.
        if let (Some(p), Some(chr)) = (part_arg(c, 1), chr_from_value(&c.arg(3))) {
            if let Some(at) = p.area().and_then(|a| v.area_center(&a)) {
                let (dx, dy) = (v.x() - at.x, v.y() - at.y);
                if dx != 0.0 || dy != 0.0 {
                    chr.borrow_mut().set_forward_direction(dx, dy);
                }
            }
        }
    });

    // ---- looks ----
    vmethod!(b, "getSkin", |v, c| opt(v.script().and_then(|s| {
        let s = s.borrow();
        let i = usize::try_from(v.st().skin_index).ok().filter(|&i| i < s.skin_count()).unwrap_or(0);
        (s.skin_count() > 0).then(|| s.skin(i).texture.clone()).flatten()
    })));
    vmethod!(b, "getSkinCount", |v, c| Value::Num(v.script().map_or(0, |s| s.borrow().skin_count()) as f64));
    vset!(b, "setSkinIndex", |v, c| v.set_skin_index(int_arg(c, 1)));
    vset!(b, "updateSkin", |v, c| v.update_damage_overlay_later());
    vset!(b, "setRust", |v, c| v.st_mut().rust = (num_arg(c, 1) as f32).clamp(0.0, 1.0));
    vset!(b, "setColorHSV", |v, c| {
        let mut st = v.st_mut();
        st.color_hue = num_arg(c, 1) as f32;
        st.color_saturation = num_arg(c, 2) as f32;
        st.color_value = num_arg(c, 3) as f32;
    });
    vset!(b, "setColor", |v, c| {
        let mut st = v.st_mut();
        st.color_value = num_arg(c, 1) as f32;
        st.color_saturation = num_arg(c, 2) as f32;
        st.color_hue = num_arg(c, 3) as f32;
    });
    vmethod!(b, "getBloodIntensity", |v, c| f(str_arg(c, 1).map_or(0.0, |id| v.blood_intensity(&id))));
    vset!(b, "setBloodIntensity", |v, c| {
        if let Some(id) = str_arg(c, 1) {
            v.set_blood_intensity(&id, num_arg(c, 2) as f32);
            v.update_damage_overlay_later();
        }
    });
    for name in [
        "transmitBlood",
        "transmitRust",
        "transmitSkinIndex",
        "transmitColorHSV",
        "transmitPartLight",
        "transmitAlarmed",
        "doDamageOverlay",
        "doBloodOverlay",
    ] {
        b.method(name, |c| Ok(c.push(Value::Nil)));
    }
    vmethod!(b, "getBaseQuality", |v, c| f(v.st().base_quality));
    vset!(b, "setBaseQuality", |v, c| v.st_mut().base_quality = num_arg(c, 1) as f32);
    vmethod!(b, "isBurntOrSmashed", |v, c| Value::Bool(v.is_burnt() || v.is_smashed()));
    vset!(b, "setScriptName", |v, c| {
        if let Some(name) = str_arg(c, 1) {
            v.set_script_name(&name);
        }
    });
    vset!(b, "setScript", |v, c| {
        let name = str_arg(c, 1).map_or_else(|| v.script_name(), |n| n.to_string());
        run(c, || v.set_script(&name))
    });
    vset!(b, "scriptReloaded", |v, c| {
        let swap = bool_arg(c, 1);
        run(c, || v.script_reloaded(swap))
    });
    vmethod!(b, "getZone", |v, c| Value::str(&v.vehicle_type()));
    vset!(b, "setZone", |v, c| {
        if let Some(name) = str_arg(c, 1) {
            v.set_vehicle_type(&name);
        }
    });
    vmethod!(b, "getObjectName", |_v, c| Value::str("Vehicle"));
    vmethod!(b, "getSqlId", |v, c| Value::Num(v.st().sql_id as f64));
    vmethod!(b, "isRemovedFromWorld", |v, c| Value::Bool(v.st().removed_from_world));
    vset!(b, "addToWorld", |v, c| run(c, || v.add_to_world()));

    // ---- doors, lights, equipment ----
    vmethod!(b, "isTrunkLocked", |v, c| Value::Bool(trunk(&v).is_some_and(|p| p.st().door.is_some_and(|d| d.locked))));
    vset!(b, "setTrunkLocked", |v, c| {
        let locked = bool_arg(c, 1);
        if let Some(p) = trunk(&v) {
            if let Some(d) = p.st_mut().door.as_mut() {
                d.locked = locked && !d.lock_broken;
            }
        }
    });
    vset!(b, "setLocked", |v, c| {
        let locked = bool_arg(c, 1);
        for p in v.parts() {
            if let Some(d) = p.st_mut().door.as_mut() {
                d.locked = locked && !d.lock_broken;
            }
        }
    });
    vmethod!(b, "getWindowLightsOn", |v, c| Value::Bool(v.st().window_lights_on));
    vset!(b, "setWindowLightsOn", |v, c| v.st_mut().window_lights_on = bool_arg(c, 1));
    vmethod!(b, "getStoplightsOn", |v, c| Value::Bool(v.stoplights_on()));
    vset!(b, "setStoplightsOn", |v, c| v.set_stoplights_on(bool_arg(c, 1)));
    vmethod!(b, "hasHeadlights", |v, c| Value::Bool(v.light_count() > 0));
    vmethod!(b, "hasLiveBattery", |v, c| Value::Bool(v.battery_charge() > 0.0));
    let sound_flag = |f: fn(&pz_scripts::objects::vehicles::Sounds) -> bool| {
        move |v: &BaseVehicle| v.script().is_some_and(|s| f(s.borrow().sounds()))
    };
    let back = sound_flag(|s| s.back_signal_enable);
    b.method("hasBackSignal", move |c| {
        let v = this_vehicle(c)?;
        Ok(c.push(Value::Bool(back(&v))))
    });
    vmethod!(b, "isBackSignalEmitting", |v, c| Value::Bool(v.st().sound_back_move_on));
    vmethod!(b, "isBackupBeeperSounding", |v, c| Value::Bool(v.st().sound_back_move_on));
    vset!(b, "onBackMoveSignalStart", |v, c| v.st_mut().sound_back_move_on = true);
    vset!(b, "onBackMoveSignalStop", |v, c| v.st_mut().sound_back_move_on = false);
    vmethod!(b, "hasLighter", |v, c| Value::Bool(v.part_by_id("Lighter").is_none_or(|p| p.has_item())));
    vmethod!(b, "canLightSmoke", |v, c| Value::Bool(
        chr_from_value(&c.arg(1)).is_some()
            && v.battery_charge() > 0.0
            && v.part_by_id("Lighter").is_none_or(|p| p.has_item())
            && !v.is_burnt()
    ));
    vmethod!(b, "getInsideTemperature", |v, c| f(v
        .heater()
        .and_then(|h| h.st().mod_data.as_ref().and_then(|t| t.get_str("temperature").as_num()))
        .unwrap_or(0.0) as f32));

    // ---- alarm and siren ----
    vset!(b, "triggerAlarm", |v, c| run(c, || v.trigger_alarm()));
    vset!(b, "onAlarmStart", |v, c| {
        v.set_alarmed(true);
        run(c, || v.trigger_alarm())
    });
    vset!(b, "onAlarmStop", |v, c| {
        let mut st = v.st_mut();
        st.alarm.start_time = 0.0;
        st.alarm.sound_on = false;
    });
    vmethod!(b, "isAlarmActive", |v, c| Value::Bool(v.is_alarm_active()));
    vmethod!(b, "isAlarmSoundOn", |v, c| Value::Bool(v.st().alarm.sound_on));
    vmethod!(b, "isAlarmSounding", |v, c| Value::Bool(v.st().alarm.sound_on));
    vmethod!(b, "isDoorAlarmSounding", |v, c| Value::Bool(
        v.is_keys_in_ignition()
            && !v.is_engine_running()
            && v.battery_charge() > 0.0
            && v.passenger_door(0).is_some_and(|p| p.st().door.is_some_and(|d| d.open))
    ));
    vset!(b, "chooseAlarmSound", |v, c| v.choose_alarm_sound());
    vmethod!(b, "getChosenAlarmSound", |v, c| opt(v.chosen_alarm_sound()));
    vset!(b, "setChosenAlarmSound", |v, c| v.st_mut().alarm.chosen_sound = str_arg(c, 1).map(|s| s.to_string()));
    vmethod!(b, "getSirenStartTime", |v, c| Value::Num(v.st().siren_start_time));
    vset!(b, "setSirenStartTime", |v, c| v.st_mut().siren_start_time = num_arg(c, 1));
    vmethod!(b, "isSirenActive", |v, c| Value::Bool(v.lightbar_siren_mode() != 0));
    vmethod!(b, "isSirening", |v, c| Value::Bool(v.lightbar_siren_mode() != 0));
    vmethod!(b, "isSirenSounding", |v, c| Value::Bool(v.lightbar_siren_mode() != 0 && v.battery_charge() > 0.0));

    // ---- engine ----
    vset!(b, "engineDoIdle", |v, c| v.engine_do_idle());
    vset!(b, "engineDoStarting", |v, c| v.engine_do_starting());
    vset!(b, "engineDoRetryingStarting", |v, c| v.engine_do_retrying_starting());
    vset!(b, "engineDoStartingSuccess", |v, c| v.engine_do_starting_success());
    vset!(b, "engineDoStartingFailed", |v, c| v.engine_do_starting_failed(EngineReason::EngineConditionLow));
    vset!(b, "engineDoStartingFailedNoPower", |v, c| v.engine_do_starting_failed_no_power());
    vset!(b, "engineDoRunning", |v, c| v.engine_do_running());
    vset!(b, "engineDoStalling", |v, c| v.engine_do_stalling());
    vset!(b, "engineDoShuttingDown", |v, c| v.engine_do_shutting_down(EngineReason::EngineConditionLow));
    vmethod!(b, "getEngineCondition", |v, c| Value::Num(v.engine_condition() as f64));
    vset!(b, "setEngineSpeed", |v, c| v.set_engine_speed(num_arg(c, 1)));
    vset!(b, "addEngineSpeed", |v, c| v.add_engine_speed(num_arg(c, 1)));
    vmethod!(b, "isStarting", |v, c| Value::Bool(v.is_starting()));
    vmethod!(b, "isEngineSounding", |v, c| Value::Bool(v.engine_state() != EngineState::Idle));
    vmethod!(b, "getThrottle", |v, c| f(v.st().throttle));
    vmethod!(b, "getTransmissionNumberLetter", |v, c| Value::str(&match v.transmission_number() {
        n if n < 0 => "R".to_string(),
        0 => "N".to_string(),
        n => n.to_string(),
    }));
    vset!(b, "setHotwired", |v, c| v.set_hotwired(bool_arg(c, 1)));
    vset!(b, "setHotwiredBroken", |v, c| v.set_hotwired_broken(bool_arg(c, 1)));
    vmethod!(b, "isBraking", |v, c| Value::Bool(v.st().ctrl.as_ref().is_some_and(|k| k.is_break)));
    vmethod!(b, "isBrakePedalPressed", |v, c| Value::Bool(v.st().ctrl.as_ref().is_some_and(|k| k.is_break)));
    vmethod!(b, "isGasPedalPressed", |v, c| Value::Bool(
        v.st().ctrl.as_ref().is_some_and(|k| k.is_gas || k.is_gas_r)
    ));
    vset!(b, "setBraking", |v, c| v.set_braking(bool_arg(c, 1)));
    b.method("setForceBrake", |c| {
        this_vehicle(c)?.brake_hard();
        Ok(0)
    });
    vmethod!(b, "isPreviouslyEntered", |v, c| Value::Bool(v.st().previously_entered));
    vset!(b, "setPreviouslyEntered", |v, c| v.st_mut().previously_entered = bool_arg(c, 1));
    vmethod!(b, "isPreviouslyMoved", |v, c| Value::Bool(v.st().previously_moved));
    vset!(b, "setPreviouslyMoved", |v, c| v.set_previously_moved(bool_arg(c, 1)));
    vmethod!(b, "isInForest", |v, c| Value::Bool(v.is_in_forest()));
    vmethod!(b, "isInTrafficJam", |v, c| Value::Bool(v.is_in_traffic_jam()));
    vmethod!(b, "isAtRest", |v, c| Value::Bool(v.is_at_rest()));
    vmethod!(b, "isInvalidChunkAhead", |v, c| Value::Bool(v.is_invalid_chunk_ahead()));
    vmethod!(b, "isInvalidChunkBehind", |v, c| Value::Bool(v.is_invalid_chunk_behind()));
    vmethod!(b, "getMinWheelSkid", |v, c| {
        let wheels = v.script().map_or(0, |s| s.borrow().wheel_count()).min(4);
        f(v.st().wheel_info[..wheels].iter().map(|w| w.skid_info).fold(1.0, f32::min))
    });
    vset!(b, "damageObjects", |v, c| v.damage_objects(num_arg(c, 1) as f32));
    vset!(b, "crash", |v, c| {
        let (delta, front) = (num_arg(c, 1) as f32, bool_arg(c, 2));
        run(c, || v.crash(delta, front))
    });
    let fuel_side = |left: bool| {
        move |v: &BaseVehicle| {
            let area = v.gas_tank().and_then(|t| t.area()).unwrap_or_default();
            area.to_lowercase().contains(if left { "left" } else { "right" })
        }
    };
    for (name, left) in [("leftSideFuel", true), ("rightSideFuel", false)] {
        let side = fuel_side(left);
        b.method(name, move |c| {
            let v = this_vehicle(c)?;
            Ok(c.push(Value::Bool(side(&v))))
        });
    }

    // ---- places ----
    vmethod!(b, "getAngleX", |v, c| f(v.angles().x));
    vmethod!(b, "getAngleY", |v, c| f(v.angles().y));
    vmethod!(b, "getAngleZ", |v, c| f(v.angles().z));
    vset!(b, "setAngles", |v, c| {
        let r = |i: usize| (num_arg(c, i) as f32).to_radians();
        turn(&v, r(1), r(2), r(3))
    });
    vset!(b, "flipUpright", |v, c| {
        let f = v.forward_vector();
        turn(&v, 0.0, f.x.atan2(f.z), 0.0)
    });
    vmethod!(b, "getForwardVector", |v, c| vec3_out(c, 1, Some(v.forward_vector())));
    vmethod!(b, "getUpVector", |v, c| vec3_out(c, 1, Some(v.up_vector())));
    vmethod!(b, "getLinearVelocity", |v, c| vec3_out(c, 1, Some(v.linear_velocity())));
    vmethod!(b, "getWorldPos", |v, c| {
        let (p, out) = position(c);
        vec3_out(c, out, Some(v.world_pos(p[0], p[1], p[2])))
    });
    vmethod!(b, "getLocalPos", |v, c| {
        let (p, out) = position(c);
        vec3_out(c, out, Some(v.local_pos(p[0], p[1], p[2])))
    });
    vmethod!(b, "getPassengerWorldPos", |v, c| vec3_out(c, 2, v.passenger_world_pos(int_arg(c, 1))));
    // `getPassengerPosition(seat, id)`: where one stands to get in or out.
    vmethod!(b, "getPassengerPosition", |v, c| {
        let place = str_arg(c, 2).and_then(|id| v.passenger_position(int_arg(c, 1), &id));
        place.map_or(Value::Nil, |p| Value::Object(Rc::new(SeatPlace(p))))
    });
    // `getPassengerPositionWorldPos(position, out)` or `(x, y, z, out)`.
    vmethod!(b, "getPassengerPositionWorldPos", |v, c| {
        let place = match c.arg(1) {
            Value::Object(o) => o.as_any().downcast_ref::<SeatPlace>().map(|p| v.passenger_position_world_pos(&p.0)),
            _ => None,
        };
        match place {
            Some(p) => vec3_out(c, 2, Some(p)),
            None => {
                let (p, out) = position(c);
                vec3_out(c, out, Some(v.passenger_position_world_pos_xyz(p[0], p[1], p[2])))
            }
        }
    });
    vmethod!(b, "getPassengerLocalPos", |v, c| {
        let p = v.passenger_position(int_arg(c, 1), "inside").map(|p| V3::new(p.offset.x, p.offset.y, p.offset.z));
        vec3_out(c, 2, p)
    });
    vmethod!(b, "getAreaFacingPosition", |v, c| {
        let at = str_arg(c, 1).and_then(|a| v.area_center(&a)).map(|p| v.facing_position(p.x, p.y, v.z()));
        match (at, c.arg(2)) {
            (Some(p), Value::Object(o)) => {
                if let Some(out) = o.as_any().downcast_ref::<Vector2>() {
                    out.x.set(p.x);
                    out.y.set(p.y);
                }
                c.arg(2)
            }
            _ => Value::Nil,
        }
    });
    vmethod!(b, "isInBounds", |v, c| Value::Bool(v.is_in_bounds(num_arg(c, 1) as f32, num_arg(c, 2) as f32)));
    let on_square = |c: &NativeCall<'_>| match crate::bind_world::square_coords(&c.arg(1)) {
        Some(p) => p,
        None => (int_arg(c, 1), int_arg(c, 2), int_arg(c, 3)),
    };
    b.method("isIntersectingSquare", move |c| {
        let v = this_vehicle(c)?;
        let (x, y, z) = on_square(c);
        Ok(c.push(Value::Bool(v.is_intersecting_square(x, y, z))))
    });
    b.method("isIntersectingSquareWithShadow", move |c| {
        let v = this_vehicle(c)?;
        let (x, y, z) = on_square(c);
        Ok(c.push(Value::Bool(v.is_intersecting_square(x, y, z))))
    });
    vmethod!(b, "testTouchingVehicle", |v, c| Value::Bool(
        other_vehicle(c, 1).is_some_and(|o| v.test_collision_with_vehicle(&o))
    ));
    vmethod!(b, "getDebugZ", |v, c| f(v.debug_z()));

    // ---- trailers ----
    vmethod!(b, "attachmentExist", |v, c| Value::Bool(
        str_arg(c, 1).is_some_and(|a| v.attachment_local_pos(&a).is_some())
    ));
    for name in ["getAttachmentWorldPos", "getTowingWorldPos", "getTowedByWorldPos"] {
        b.method(name, |c| {
            let v = this_vehicle(c)?;
            let p = str_arg(c, 1).and_then(|a| v.attachment_world_pos(&a));
            Ok(c.push(vec3_out(c, 2, p)))
        });
    }
    // `getPlayerTrailerWorldPos(attachment, left, out)`: beside the hitch,
    // where one stands to join or to free a trailer.
    vmethod!(b, "getPlayerTrailerWorldPos", |v, c| {
        const ASIDE: f32 = 1.0;
        let aside = if bool_arg(c, 2) { ASIDE } else { -ASIDE };
        let p = str_arg(c, 1).and_then(|a| v.attachment_local_pos(&a)).map(|p| {
            let mut w = v.world_pos(p.x + aside, p.y, p.z);
            w.z = v.z();
            w
        });
        vec3_out(c, 3, p)
    });
    for name in ["getAttachmentLocalPos", "getTowingLocalPos", "getTowedByLocalPos"] {
        b.method(name, |c| {
            let v = this_vehicle(c)?;
            let p = str_arg(c, 1).and_then(|a| v.attachment_local_pos(&a));
            Ok(c.push(vec3_out(c, 2, p)))
        });
    }
    vmethod!(b, "canAttachTrailer", |v, c| Value::Bool(match (other_vehicle(c, 1), str_arg(c, 2), str_arg(c, 3)) {
        (Some(o), Some(mine), Some(theirs)) => v.can_attach_trailer(&o, &mine, &theirs, bool_arg(c, 4)),
        _ => false,
    }));
    vset!(b, "addPointConstraint", |v, c| {
        if let (Some(o), Some(mine), Some(theirs)) = (other_vehicle(c, 2), str_arg(c, 3), str_arg(c, 4)) {
            v.attach_trailer(&o, &mine, &theirs);
        }
    });
    vset!(b, "positionTrailer", |v, c| {
        if let Some(o) = other_vehicle(c, 1) {
            v.position_trailer(&o);
        }
    });
    vset!(b, "breakConstraint", |v, c| {
        // `(forgetID, remote)` or `(player, forgetID, remote)`.
        let forget = bool_arg(c, if matches!(c.arg(1), Value::Bool(_)) { 1 } else { 2 });
        v.break_constraint(forget, false)
    });
    vmethod!(b, "getTowAttachmentSelf", |v, c| opt(v.st().tow_attachment_self.clone()));
    vmethod!(b, "getTowAttachmentOther", |v, c| opt(v.st().tow_attachment_other.clone()));
    vmethod!(b, "isAttachingTrailer", |v, c| Value::Bool(v.is_attaching_trailer()));
    vmethod!(b, "getTowingPartner", |v, c| v.towing_partner().map_or(Value::Nil, |o| vlua::vehicle_value(&o)));
    vmethod!(b, "isBeingTowedBackwards", |v, c| Value::Bool(v.is_being_towed_backwards()));

    // ---- sounds ----
    vmethod!(b, "getEmitter", |v, c| crate::bind_audio::vehicle_emitter_value(&v));
    vset!(b, "playSound", |v, c| {
        if let Some(name) = str_arg(c, 1) {
            play_at(&v, &name);
        }
    });
    vmethod!(b, "playSoundImpl", |v, c| match str_arg(c, 1) {
        Some(name) => Value::Num(
            crate::bind_audio::sound_system().borrow_mut().play_world_clip(&name, [v.x(), v.y(), v.z()], true).1 as f64
        ),
        None => Value::Num(0.0),
    });
    vmethod!(b, "stopSound", |v, c| {
        let handle = num_arg(c, 1) as i64;
        let emitter = emitter(&v);
        let r = crate::bind_audio::sound_system()
            .borrow_mut()
            .with_world_emitters(|_, ctx| emitter.borrow_mut().stop_sound(handle, ctx));
        Value::Num(r as f64)
    });
    vmethod!(b, "isAnyListenerInside", |v, c| Value::Bool(
        (0..v.max_passengers()).filter_map(|s| v.character(s)).any(|p| {
            seated_character(&p).is_some_and(|p| p.try_borrow().is_ok_and(|p| p.is_player() && p.player.player_index >= 0))
        })
    ));
    vmethod!(b, "isListenerInRange", |v, c| Value::Bool(listener(&v, num_arg(c, 1) as f32)));
}

/// Turns the vehicle in place.
fn turn(v: &VehicleRef, x: f32, y: f32, z: f32) {
    let mut t = v.world_transform();
    t.set_rotation(&pz_vehicles::jmath::Quaternionf::rotation_xyz(x, y, z));
    v.set_world_transform(t);
    v.st_mut().poly_dirty = true;
}

type Emitters = std::collections::HashMap<i16, (std::rc::Weak<BaseVehicle>, EmitterRef)>;

thread_local! {
    static EMITTERS: std::cell::RefCell<Emitters> = Default::default();
}

/// The emitter Lua gets of a vehicle (`getEmitter()`), where the vehicle
/// is now.
pub fn emitter(v: &VehicleRef) -> EmitterRef {
    EMITTERS.with(|all| {
        let mut all = all.borrow_mut();
        let (_, e) = all.entry(v.id()).or_insert_with(|| {
            let e = crate::bind_audio::sound_system().borrow_mut().with_world_emitters(|pool, _| {
                let e = pool.get_free();
                pool.take_ownership(&e);
                e
            });
            (std::rc::Rc::downgrade(v), e)
        });
        e.borrow_mut().set_pos(v.x(), v.y(), v.z());
        e.clone()
    })
}

/// Once a frame: moves the emitters with their vehicles and gives back the
/// silent ones.
pub fn tick_emitters() {
    EMITTERS.with(|all| {
        let mut all = all.borrow_mut();
        if all.is_empty() {
            return;
        }
        let sound = crate::bind_audio::sound_system();
        let Ok(mut sound) = sound.try_borrow_mut() else { return };
        sound.with_world_emitters(|pool, ctx| {
            all.retain(|_, (vehicle, e)| {
                let gone = match vehicle.upgrade() {
                    Some(v) if !v.st().removed_from_world => {
                        e.borrow_mut().set_pos(v.x(), v.y(), v.z());
                        false
                    }
                    _ => {
                        e.borrow_mut().stop_all(ctx);
                        true
                    }
                };
                e.borrow_mut().tick(ctx);
                if gone || e.borrow().is_empty() {
                    pool.return_ownership(e.clone());
                    return false;
                }
                true
            });
        });
    });
}
