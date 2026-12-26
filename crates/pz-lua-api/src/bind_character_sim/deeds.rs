//! Less common things Lua asks of a character: forcing doors, the corpses
//! and containers around it, its firearm's mode, fire, contextual actions,
//! and what the player marked as unwanted.
//!
//! The public API gives the signatures. The formulas of the muscle strain of
//! a swing and of forcing a door are Cuarentena's own.

use super::{chr_of, float_arg, LuaGameCharacterRef, ISO_GAME_CHARACTER_CLASS, ISO_PLAYER_CLASS};
use crate::bind_java_util::{list_value, JavaList};
use crate::expose::{bool_arg, expose_class, int_arg, str_arg, ClassBuilder};
use crate::item_tooltip::chr::call_or;
use pz_kahlua::{LuaResult, Thread, Value};
use pz_world::square::IsoDirections;

fn yes(t: &mut Thread, obj: &Value, name: &str) -> LuaResult<bool> {
    Ok(call_or(t, obj, name, &[], Value::Bool(false))?.truthy())
}

/// `method` as another method of the same object answers.
fn same(b: &ClassBuilder, method: &str, other: &'static str) {
    b.method(method, move |c| {
        let args: Vec<Value> = (1..c.nargs()).map(|i| c.arg(i)).collect();
        let this = c.arg(0);
        let v = call_or(c.thread, &this, other, &args, Value::Nil)?;
        Ok(c.push(v))
    });
}

/// A Lua array or a Java list, as values.
fn elements(v: &Value) -> Vec<Value> {
    match v {
        Value::Object(o) => o.as_any().downcast_ref::<JavaList>().map(JavaList::snapshot).unwrap_or_default(),
        Value::Table(t) => (1..).map(|i| t.rawget(&Value::from(i))).take_while(|v| !v.is_nil()).collect(),
        _ => Vec::new(),
    }
}

/// The containers of the objects of `square`.
fn containers_on(t: &mut Thread, square: &Value) -> LuaResult<Vec<Value>> {
    let objects = call_or(t, square, "getObjects", &[], Value::Nil)?;
    let mut out = Vec::new();
    for object in elements(&objects) {
        out.extend(containers_of(t, &object)?);
    }
    Ok(out)
}
fn containers_of(t: &mut Thread, object: &Value) -> LuaResult<Vec<Value>> {
    let n = call_or(t, object, "getContainerCount", &[], Value::Num(0.0))?.as_num().unwrap_or(0.0) as i32;
    let mut out = Vec::new();
    for i in 0..n {
        let container = call_or(t, object, "getContainerByIndex", &[Value::from(i)], Value::Nil)?;
        if !container.is_nil() {
            out.push(container);
        }
    }
    Ok(out)
}

/// Which containers the corpse menus want.
#[derive(Clone, Copy)]
enum Want {
    /// Room for the body the character carries.
    Room,
    /// A body inside.
    Body,
}
fn wanted(t: &mut Thread, chr: &Value, container: &Value, want: Want) -> LuaResult<bool> {
    Ok(match want {
        Want::Body => yes(t, container, "containsHumanCorpse")?,
        Want::Room => {
            let args = [chr.clone(), Value::Num(20.0)];
            call_or(t, container, "hasRoomFor", &args, Value::Bool(false))?.truthy()
        }
    })
}

fn corpses(b: &ClassBuilder, p: &ClassBuilder) {
    for (name, want) in [
        ("getSuitableContainersToDropCorpseInSquare", Want::Room),
        ("getSuitableContainersWithHumanCorpseInSquare", Want::Body),
    ] {
        b.method(name, move |c| {
            let (this, square, found) = (c.arg(0), c.arg(1), c.arg(2));
            let found = if found.is_nil() { list_value(Vec::new()) } else { found };
            for container in containers_on(c.thread, &square)? {
                if wanted(c.thread, &this, &container, want)? {
                    if let Value::Object(o) = &found {
                        if let Some(list) = o.as_any().downcast_ref::<JavaList>() {
                            list.push(container)?;
                        }
                    }
                }
            }
            Ok(c.push(found))
        });
    }
    for (name, want) in [
        ("getContextWorldSuitableContainersToDropCorpseInObjects", Want::Room),
        ("getContextWorldContainersWithHumanCorpse", Want::Body),
    ] {
        b.method(name, move |c| {
            let this = c.arg(0);
            let mut out: Vec<Value> = Vec::new();
            for object in elements(&c.arg(1)) {
                for container in containers_of(c.thread, &object)? {
                    if !out.iter().any(|o| o.raw_equals(&container)) && wanted(c.thread, &this, &container, want)? {
                        out.push(container);
                    }
                }
            }
            Ok(c.push(list_value(out)))
        });
    }
    // The nearest body on the ground within a step.
    p.method("findClosestCorpseOnGroundToPickup", |c| {
        let (x, y, z) = {
            let chr = chr_of(c)?;
            let o = chr.borrow();
            (o.vars.x, o.vars.y, o.vars.z.floor() as i32)
        };
        let mut best: Option<(f32, pz_world::save::visual::DeadBodyRef)> = None;
        for dy in -1..=1 {
            for dx in -1..=1 {
                let at = (x.floor() as i32 + dx, y.floor() as i32 + dy, z);
                let bodies = crate::bind_world::with_cell_square(at.0, at.1, at.2, |s| s.static_moving.to_vec());
                for body in bodies.unwrap_or_default() {
                    let d = {
                        let b = body.borrow();
                        (b.base.x - x).powi(2) + (b.base.y - y).powi(2)
                    };
                    if d <= 1.5 * 1.5 && best.as_ref().is_none_or(|(near, _)| d < *near) {
                        best = Some((d, body));
                    }
                }
            }
        }
        Ok(c.push(best.map(|(_, b)| crate::bind_dead_body::dead_body_value(&b)).unwrap_or_default()))
    });
    // `burnCorpse(body)`: a fire where it lies.
    b.method("burnCorpse", |c| {
        let body = c.arg(1);
        let square = call_or(c.thread, &body, "getSquare", &[], Value::Nil)?;
        if square.is_nil() {
            return Ok(0);
        }
        let Value::Table(fires) = c.thread.globals().get_str("IsoFireManager") else { return Ok(0) };
        let start = fires.get_str("StartFire");
        let cell = crate::bind_world::current_cell();
        c.thread.call1(&start, &[cell, square, Value::Bool(true), Value::Num(100.0), Value::Num(700.0)])?;
        Ok(0)
    });
}

fn hands(b: &ClassBuilder) {
    // `isPrimaryEquipped(type)`: the item in the main hand, by full or
    // short type.
    b.method("isPrimaryEquipped", |c| {
        let Some(wanted) = str_arg(c, 1) else { return Ok(c.push(false)) };
        let item = chr_of(c)?.borrow().items.primary_hand_item();
        let v = item.is_some_and(|i| {
            let i = i.borrow();
            i.get_full_type() == *wanted || i.get_type() == &*wanted
        });
        Ok(c.push(v))
    });
    b.method("getPrimaryHandType", |c| {
        let item = chr_of(c)?.borrow().items.primary_hand_item();
        Ok(c.push(item.map(|i| Value::from(i.borrow().get_type().to_string())).unwrap_or_default()))
    });
    b.method("setFireMode", |c| {
        let mode = c.arg(1);
        let item = chr_of(c)?.borrow().items.primary_hand_item();
        if let Some(item) = item {
            let item = crate::bind_items::item_value(&item);
            call_or(c.thread, &item, "setFireMode", &[mode], Value::Nil)?;
        }
        Ok(0)
    });
    // `hasAwkwardHands()`: both hands busy with something that is not one
    // two-handed item, or carrying a body.
    b.method("hasAwkwardHands", |c| {
        let chr = chr_of(c)?;
        let o = chr.borrow();
        let v = o.is_dragging_corpse()
            || matches!((o.items.primary_hand_item(), o.items.secondary_hand_item()),
                (Some(a), Some(b)) if !std::rc::Rc::ptr_eq(&a, &b));
        Ok(c.push(v))
    });
    // `addCombatMuscleStrain(weapon[, hitCount[, multiplier]])`: the arms
    // tire by the weapon's weight for each thing it hit.
    b.method("addCombatMuscleStrain", |c| {
        let weight = match crate::bind_items::item_arg_value(&c.arg(1)) {
            Some(item) => item.borrow().actual_weight,
            None => 0.5,
        };
        let hits = if c.nargs() > 2 { int_arg(c, 2).max(1) } else { 1 };
        let scale = if c.nargs() > 3 { float_arg(c, 3) } else { 1.0 };
        let f = 0.05 * weight.max(0.1) * (1.0 + 0.25 * (hits - 1) as f32) * scale;
        let this = c.arg(0);
        call_or(c.thread, &this, "addArmMuscleStrain", &[Value::Num(f64::from(f))], Value::Nil)?;
        Ok(0)
    });
}

fn getters(b: &ClassBuilder, p: &ClassBuilder) {
    b.method("isSeatedInVehicle", |c| {
        let v = chr_of(c)?.borrow().path.vehicle.is_some();
        Ok(c.push(v))
    });
    // `isDriving()`: at the wheel of a car that moves.
    b.method("isDriving", |c| {
        let this = c.arg(0);
        let vehicle = call_or(c.thread, &this, "getVehicle", &[], Value::Nil)?;
        if vehicle.is_nil() {
            return Ok(c.push(false));
        }
        let wheel = call_or(c.thread, &vehicle, "isDriver", &[this], Value::Bool(false))?.truthy();
        let speed = call_or(c.thread, &vehicle, "getCurrentSpeedKmHour", &[], Value::Num(0.0))?;
        Ok(c.push(wheel && speed.as_num().unwrap_or(0.0).abs() > 1.0))
    });
    p.method("isLookingWhileInVehicle", |c| {
        let chr = chr_of(c)?;
        let o = chr.borrow();
        Ok(c.push(o.path.vehicle.is_some() && o.vars.is_aiming))
    });
    // `isEnduranceSufficientForAction()`: not at the last levels of
    // tiredness.
    b.method("isEnduranceSufficientForAction", |c| {
        let this = c.arg(0);
        let moodles = call_or(c.thread, &this, "getMoodles", &[], Value::Nil)?;
        let kinds = c.thread.globals().get_str("MoodleType");
        let kind = if kinds.is_nil() { Value::Nil } else { c.thread.table_get(&kinds, &Value::str("ENDURANCE"))? };
        let level = call_or(c.thread, &moodles, "getMoodleLevel", &[kind], Value::Num(0.0))?;
        Ok(c.push(level.as_num().unwrap_or(0.0) < 3.0))
    });
    b.method("getReadPrintMedia", |c| {
        let chr = chr_of(c)?;
        let ids = chr.borrow().read_print_media.keys().map(Value::from).collect();
        Ok(c.push(list_value(ids)))
    });
    // How far the blows of a builder carry: less with skill.
    for (name, perk) in [("getHammerSoundMod", "Woodwork"), ("getWeldingSoundMod", "MetalWelding")] {
        b.method(name, move |c| {
            let this = c.arg(0);
            let perks = c.thread.globals().get_str("Perks");
            let perk = if perks.is_nil() { Value::Nil } else { c.thread.table_get(&perks, &Value::str(perk))? };
            let level = call_or(c.thread, &this, "getPerkLevel", &[perk], Value::Num(0.0))?;
            let v = match level.as_num().unwrap_or(0.0) as i32 {
                0 | 1 => 1.0,
                2 => 0.8,
                3 => 0.6,
                _ => 0.4,
            };
            Ok(c.push(Value::Num(v)))
        });
    }
    b.method("getAnimationTimeDelta", |c| {
        let v = super::current_sim_context().multiplier() / 60.0;
        Ok(c.push(Value::Num(f64::from(v))))
    });
    b.method("getFatigueMod", |c| {
        let this = c.arg(0);
        let stats = call_or(c.thread, &this, "getStats", &[], Value::Nil)?;
        let kinds = c.thread.globals().get_str("CharacterStat");
        let kind = if kinds.is_nil() { Value::Nil } else { c.thread.table_get(&kinds, &Value::str("FATIGUE"))? };
        let tired = call_or(c.thread, &stats, "get", &[kind], Value::Num(0.0))?.as_num().unwrap_or(0.0);
        Ok(c.push(Value::Num(1.0 - tired * 0.5)))
    });
    for (name, value) in [("getRunSpeedModifier", 1.0)] {
        b.method(name, move |c| Ok(c.push(Value::Num(value))));
    }
    same(b, "calculateBaseSpeed", "getMoveSpeed");
    same(b, "faceThisObjectAlt", "faceThisObject");
    b.method("getAnimationDebug", |c| Ok(c.push("")));
    b.method("getDebugMonitor", |c| Ok(c.push(Value::Nil)));
    // A development window's recorder: nothing to attach in the game.
    for name in ["setDebugMonitor", "setAnimRecorderActive", "setPath2"] {
        b.method(name, |_| Ok(0));
    }
    b.method("getSitOnFurnitureDirection", |c| {
        let dir = chr_of(c)?.borrow().path.sit_on_furniture_direction;
        Ok(c.push(dir.map_or(Value::Nil, |d| {
            crate::expose::enum_value(crate::bind_iso_enums::ISO_DIRECTIONS, &format!("{d:?}"))
        })))
    });
    b.method("setSitOnFurnitureDirection", |c| {
        let dir = match c.arg(1) {
            Value::Object(o) => IsoDirections::from_name(&o.to_lua_string()),
            _ => None,
        };
        chr_of(c)?.borrow_mut().path.sit_on_furniture_direction = dir;
        Ok(0)
    });
    b.method("setNoDamage", |c| {
        let v = bool_arg(c, 1);
        chr_of(c)?.borrow_mut().vars.no_damage = v;
        Ok(0)
    });
    b.method("isCloseKilled", |c| {
        let v = chr_of(c)?.borrow().vars.close_killed;
        Ok(c.push(v))
    });
    b.method("getLastHitPart", |c| {
        let v = chr_of(c)?.borrow().vars.last_hit_part;
        Ok(c.push(v.to_string()))
    });
    for name in ["setCurrentSquare", "setCurrent"] {
        b.method(name, |c| {
            let pos = crate::bind_world::square_coords(&c.arg(1));
            chr_of(c)?.borrow_mut().path.current_square = pos;
            Ok(0)
        });
    }
    b.method("getGrapplingTarget", |c| Ok(c.push(Value::Nil)));
    b.method("setDoContinueGrapple", |c| {
        let v = bool_arg(c, 1);
        chr_of(c)?.borrow().set_do_continue_grapple(v);
        Ok(0)
    });
    b.method("setDoGrappleLetGo", |c| {
        let chr = chr_of(c)?;
        let chr = chr.borrow();
        chr.set_do_grapple(false);
        chr.set_do_continue_grapple(false);
        Ok(0)
    });
}

/// The square ahead of a character towards `dir`, and what can be climbed
/// or forced between both.
fn between(chr: &LuaGameCharacterRef, dir: IsoDirections) -> LuaResult<Option<pz_pathfind::mover::ObjectRef>> {
    use pz_characters::character::state::StateWorld;
    let Some((x, y, z)) = chr.borrow().path.current_square else { return Ok(None) };
    let (dx, dy) = dir.delta();
    crate::bind_climb::with_query_world(|w| {
        Ok(StateWorld::<crate::bind_characters::LuaItem>::hoppable_between(w, (x, y, z), (x + dx, y + dy, z)))
    })
}

fn deeds(b: &ClassBuilder, p: &ClassBuilder) {
    // `triggerContextualAction(name, ...)`: `Hook.ContextualAction`.
    b.method("triggerContextualAction", |c| {
        let mut args = vec![c.arg(1), c.arg(0)];
        args.extend((2..c.nargs()).map(|i| c.arg(i)));
        crate::contextual_action::trigger_from_lua(c.thread, &args);
        Ok(0)
    });
    p.method("hopFence", |c| {
        let Value::Object(o) = c.arg(1) else { return Ok(c.push(false)) };
        let test = bool_arg(c, 2);
        let Some(dir) = IsoDirections::from_name(&o.to_lua_string()) else { return Ok(c.push(false)) };
        let chr = chr_of(c)?;
        let can = between(&chr, dir)?.is_some();
        if can && !test {
            pz_pathfind::mover::PathMover::climb_over_fence(&mut *chr.borrow_mut(), dir);
        }
        Ok(c.push(can))
    });
    // `getContextDoorOrWindowOrWindowFrame(dir)`: what the interact key
    // would use towards `dir`.
    p.method("getContextDoorOrWindowOrWindowFrame", |c| {
        let dir = match c.arg(1) {
            Value::Object(o) => IsoDirections::from_name(&o.to_lua_string()),
            _ => None,
        };
        let chr = chr_of(c)?;
        let query = {
            let o = chr.borrow();
            o.path.current_square.map(|square| pz_characters::character::player::context::ContextQuery {
                chr: o.id,
                square,
                x: o.vars.x,
                y: o.vars.y,
                shift: false,
                ticks_since_pressed_movement: 0.0,
                grappling: o.is_dragging_corpse(),
                time_pressed_context: 0.0,
                ignore_auto_vault: o.vars.ignore_auto_vault,
            })
        };
        let (Some(query), Some(dir)) = (query, dir) else { return Ok(c.push(Value::Nil)) };
        let found = crate::bind_climb::with_query_world(|w| Ok(w.context_door_or_window_object_at(&query, dir)))?;
        let v = found.map(|o| crate::contextual_action::object_value_of(o)).transpose()?.unwrap_or_default();
        Ok(c.push(v))
    });
    // ---- forcing a door or a window with strength -------------------------
    b.method("getBaseForceOpenChance", |c| {
        let this = c.arg(0);
        let v = force_chance(c.thread, &this)?;
        Ok(c.push(v))
    });
    b.method("exertForForcing", |c| {
        let this = c.arg(0);
        for name in ["addBothArmMuscleStrain", "addBackMuscleStrain"] {
            call_or(c.thread, &this, name, &[Value::Num(0.05)], Value::Nil)?;
        }
        call_or(c.thread, &this, "exert", &[Value::Num(0.01)], Value::Nil)?;
        Ok(0)
    });
    // The forcing itself is a timed action of the game's Lua.
    for b in [b, p] {
        b.method("forceOpenWindowOrDoor", |c| {
            let (this, object) = (c.arg(0), c.arg(1));
            call_or(c.thread, &this, "faceThisObject", &[object.clone()], Value::Nil)?;
            let chance = force_chance(c.thread, &this)?;
            let roll = crate::bind_misc::random_below(100);
            let done = if roll < chance { "forceOpen" } else { "failForceOpen" };
            call_or(c.thread, &object, done, &[this], Value::Nil)?;
            Ok(0)
        });
    }
    // `SetOnFire()`/`setOnFire(on)`: the flag; the flames and the damage
    // are the character's own update.
    b.method("SetOnFire", |c| {
        burn(&chr_of(c)?, true);
        Ok(0)
    });
    b.method("setOnFire", |c| {
        let on = bool_arg(c, 1);
        burn(&chr_of(c)?, on);
        Ok(0)
    });
    b.method("Callout", |c| {
        let this = c.arg(0);
        let (sound, shout) = {
            let chr = chr_of(c)?;
            let female = super::character_gender(&chr) == pz_characters::CharacterGender::Female;
            (if female { "FemaleShout" } else { "MaleShout" }, chr)
        };
        call_or(c.thread, &this, "playSound", &[Value::str(sound)], Value::Nil)?;
        let request = {
            let chr = shout.borrow();
            chr.world_sound_request(30, 30, false).with_source(Some(chr.sound_source()))
        };
        crate::bind_zombie::emit_world_sound(c.thread, request, this, crate::bind_zombie::NoiseKind::Once)?;
        Ok(0)
    });
    b.method("ReadLiterature", |c| {
        let (this, book) = (c.arg(0), c.arg(1));
        let damage = call_or(c.thread, &this, "getBodyDamage", &[], Value::Nil)?;
        call_or(c.thread, &damage, "JustReadSomething", &[book], Value::Nil)?;
        Ok(0)
    });
    // `updateEquippedRadioFreq()`: the devices in the hands listen where
    // they are tuned already.
    b.method("updateEquippedRadioFreq", |_| Ok(0));
    b.method("getBodyDamageRemote", |c| {
        let this = c.arg(0);
        let v = call_or(c.thread, &this, "getBodyDamage", &[], Value::Nil)?;
        Ok(c.push(v))
    });
}

fn burn(chr: &LuaGameCharacterRef, on: bool) {
    let mut o = chr.borrow_mut();
    o.vars.on_fire = on;
    o.body_damage.is_on_fire = on;
}

/// One in a hundred for each point: strength, and a crowbar in the hand.
fn force_chance(t: &mut Thread, chr: &Value) -> LuaResult<i32> {
    let perks = t.globals().get_str("Perks");
    let strength = if perks.is_nil() { Value::Nil } else { t.table_get(&perks, &Value::str("Strength"))? };
    let level = call_or(t, chr, "getPerkLevel", &[strength], Value::Num(0.0))?.as_num().unwrap_or(0.0) as i32;
    let bar = call_or(t, chr, "getPrimaryHandType", &[], Value::Nil)?;
    let bar = matches!(&bar, Value::Str(s) if s.contains("Crowbar"));
    Ok((5 + level * 3 + if bar { 25 } else { 0 }).clamp(0, 95))
}

fn player(p: &ClassBuilder) {
    // `setUnwanted(type, unwanted)`: what `isUnwanted` reads.
    p.method("setUnwanted", |c| {
        let Some(id) = str_arg(c, 1) else { return Ok(0) };
        let unwanted = bool_arg(c, 2);
        let table = chr_of(c)?.borrow_mut().get_mod_data();
        table.rawset(Value::str(&format!("itemUnwanted:{id}")), Value::Bool(unwanted));
        Ok(0)
    });
    p.method("nullifyAiming", |c| {
        chr_of(c)?.borrow_mut().vars.is_aiming = false;
        Ok(0)
    });
    p.method("getCardinalDirection", |c| {
        let angle = {
            let chr = chr_of(c)?;
            let chr = chr.borrow();
            chr.vars.forward_y.atan2(chr.vars.forward_x)
        };
        let i = crate::bind_iso_enums::cardinal_from_angle_index(angle);
        let name = ["N", "NW", "W", "SW", "S", "SE", "E", "NE"][i & 7];
        Ok(c.push(crate::expose::enum_value(crate::bind_iso_enums::ISO_DIRECTIONS, name)))
    });
    p.method("isAuthorizeMeleeAction", |c| {
        let v = chr_of(c)?.borrow().player.authorize_hand_to_hand_action;
        Ok(c.push(v))
    });
    p.method("setAuthorizeShoveStomp", |c| {
        let v = bool_arg(c, 1);
        chr_of(c)?.borrow_mut().player.authorize_hand_to_hand = v;
        Ok(0)
    });
    p.method("pressedCancelAction", |c| {
        let this = c.arg(0);
        let v = yes(c.thread, &this, "pressedMovement")?;
        Ok(c.push(v))
    });
    for name in ["isSaveFileInUse", "isSeeNonPvpZone", "checkZonesInterception", "isPlayingAttackLoopSound"] {
        p.method(name, |c| Ok(c.push(false)));
    }
    p.method("getRole", |c| Ok(c.push(Value::Nil)));
    p.method("getAnimalVisual", |c| Ok(c.push(Value::Nil)));
    for name in [
        "addSelectedZoneForHighlight", "resetSelectedZonesForHighlight", "setSeeNonPvpZone", "setRole",
        "setOffSetXUI", "setOffSetYUI", "startReceivingBodyDamageUpdates", "stopReceivingBodyDamageUpdates",
        "setMeleeHitSurface",
    ] {
        p.method(name, |_| Ok(0));
    }
    same(p, "playRangedWeaponShootSound", "playSound");
    same(p, "startAttackLoopSound", "playSound");
    p.method("stopPlayerVoiceSound", |c| Ok(c.push(Value::Num(0.0))));
    p.method("DoAttack", |c| {
        let this = c.arg(0);
        call_or(c.thread, &this, "setInitiateAttack", &[Value::Bool(true)], Value::Nil)?;
        Ok(c.push(true))
    });
}

pub(super) fn register(thread: &mut Thread) {
    let b = expose_class(thread, ISO_GAME_CHARACTER_CLASS, None);
    let p = expose_class(thread, ISO_PLAYER_CLASS, Some(ISO_GAME_CHARACTER_CLASS));
    corpses(&b, &p);
    hands(&b);
    getters(&b, &p);
    deeds(&b, &p);
    player(&p);
}
