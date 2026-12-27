//! The small `IsoMovingObject`/`IsoGameCharacter`/`IsoLivingCharacter`/
//! `IsoPlayer` members that the game's Lua (hotbar, timed actions, context
//! menus, admin panels) and mods ask of a character all the time: what it
//! is, where it looks, its cheats, the recipes and media it knows, the
//! items hanging from its body, its muscle strain and its plain fields.

use super::{
    character_value, chr_from_value, chr_of, current_sim_context, float_arg, float_value, opt_item_id, with_ctx,
    LuaGameCharacter, LuaGameCharacterRef, ISO_GAME_CHARACTER_CLASS, ISO_PLAYER_CLASS,
};
use crate::bind_attached_items::{group_value, AttachedItemsObject};
use crate::bind_characters::{shared_characters, LuaItem};
use crate::bind_java_util::{list_value, JavaList};
use crate::bind_misc_classes::Vector2;
use crate::bind_registry::{java_error, shared_script_manager};
use crate::expose::{bool_arg, expose_class, int_arg, num_arg, str_arg, ClassBuilder, JavaEnum};
use pz_characters::character::CharacterKind;
use pz_characters::AttachedItems;
use pz_kahlua::{LuaError, LuaResult, NativeCall, Thread, Value};
use std::rc::Rc;

/// What a getter hands to Lua.
trait Out {
    fn out(self) -> Value;
}
impl Out for bool {
    fn out(self) -> Value {
        Value::Bool(self)
    }
}
impl Out for i32 {
    fn out(self) -> Value {
        Value::from(self)
    }
}
impl Out for f32 {
    fn out(self) -> Value {
        float_value(self)
    }
}
impl Out for f64 {
    fn out(self) -> Value {
        Value::Num(self)
    }
}
impl Out for String {
    fn out(self) -> Value {
        Value::from(self)
    }
}
impl Out for &str {
    fn out(self) -> Value {
        Value::from(self)
    }
}
impl Out for Option<String> {
    fn out(self) -> Value {
        self.map_or(Value::Nil, Value::from)
    }
}
impl Out for Value {
    fn out(self) -> Value {
        self
    }
}

/// `get!(b, "name", |chr| value)`: a getter over the borrowed character.
macro_rules! get {
    ($b:expr, $name:literal, |$o:ident| $e:expr) => {
        $b.method($name, |c| {
            let chr = chr_of(c)?;
            let v = {
                let $o = chr.borrow();
                Out::out($e)
            };
            Ok(c.push(v))
        });
    };
}

/// `set!(b, "name", bool_arg, |chr, v| statement)`: a one argument setter.
macro_rules! set {
    ($b:expr, $name:literal, $arg:path, |$o:ident, $v:ident| $e:expr) => {
        $b.method($name, |c| {
            let $v = $arg(c, 1);
            let chr = chr_of(c)?;
            let mut guard = chr.borrow_mut();
            let $o = &mut *guard;
            $e;
            Ok(0)
        });
    };
}

/// `field!(b, "getX", "setX", bool_arg, a.b)`: a plain field.
macro_rules! field {
    ($b:expr, $get:literal, $set:literal, $arg:path, $($f:ident).+) => {
        get!($b, $get, |o| o.$($f).+.clone());
        set!($b, $set, $arg, |o, v| o.$($f).+ = v);
    };
}

fn text_arg(c: &NativeCall<'_>, i: usize) -> String {
    str_arg(c, i).map(|s| s.to_string()).unwrap_or_default()
}

/// `name` called on `obj` through its Lua binding.
fn call(t: &mut Thread, obj: &Value, name: &str, args: &[Value]) -> LuaResult<Value> {
    if obj.is_nil() {
        return Ok(Value::Nil);
    }
    let f = t.table_get(obj, &Value::str(name))?;
    if f.is_nil() {
        return Ok(Value::Nil);
    }
    let mut all = vec![obj.clone()];
    all.extend_from_slice(args);
    t.call1(&f, &all)
}

/// Writes `(x, y)` into the `Vector2` argument `i` and gives it back, or a
/// new one without an argument.
fn vector_out(c: &NativeCall<'_>, i: usize, x: f32, y: f32) -> Value {
    if let Value::Object(o) = c.arg(i) {
        if let Some(v) = o.as_any().downcast_ref::<Vector2>() {
            v.x.set(x);
            v.y.set(y);
            return Value::Object(o);
        }
    }
    Value::Object(Rc::new(Vector2::new(x, y)))
}

/// A `Vector2` argument, or two numbers from `i` on.
fn vector_arg(c: &NativeCall<'_>, i: usize) -> LuaResult<(f32, f32)> {
    match c.arg(i) {
        Value::Object(o) => o
            .as_any()
            .downcast_ref::<Vector2>()
            .map(|v| (v.x.get(), v.y.get()))
            .ok_or_else(|| crate::bind_java_util::class_cast(&Value::Object(o.clone()), "zombie.iso.Vector2")),
        Value::Num(_) => Ok((float_arg(c, i), float_arg(c, i + 1))),
        _ => Err(npe()),
    }
}

fn npe() -> LuaError {
    LuaError::Runtime { class: "java.lang.NullPointerException", message: String::new() }
}

pub(super) fn register(thread: &mut Thread) {
    let b = expose_class(thread, ISO_GAME_CHARACTER_CLASS, None);
    let p = expose_class(thread, ISO_PLAYER_CLASS, Some(ISO_GAME_CHARACTER_CLASS));
    what_it_is(&b, &p);
    place(&b);
    facing(&b, &p);
    cheats(&b, &p);
    knowledge(&b, &p);
    attached(&b);
    halo(&b);
    body(&b);
    plain_fields(&b);
    hands(&b);
    player_fields(&p);
}

// ---- what the character is and is doing ------------------------------------

fn what_it_is(b: &ClassBuilder, p: &ClassBuilder) {
    get!(b, "isZombie", |o| o.is_zombie());
    get!(b, "isAnimal", |o| o.is_animal());
    b.method("isCharacter", |c| Ok(c.push(true)));
    b.method("isExistInTheWorld", |c| {
        let v = chr_of(c)?.borrow().path.current_square.is_some();
        Ok(c.push(v))
    });
    get!(b, "getObjectName", |o| match o.kind {
        CharacterKind::Player => "Player",
        CharacterKind::Zombie => "Zombie",
        CharacterKind::Animal => "Animal",
        CharacterKind::Survivor => "Survivor",
    });
    get!(b, "isSitting", |o| o.is_sitting());
    field!(b, "isResting", "setIsResting", bool_arg, is_resting);
    set!(b, "setSitOnGround", bool_arg, |o, v| o.sit_on_ground = v);
    set!(b, "setSittingOnFurniture", bool_arg, |o, v| o.sitting_on_furniture = v);
    set!(b, "setRunning", bool_arg, |o, v| o.running = v);
    set!(b, "setSprinting", bool_arg, |o, v| o.environment.sprinting = v);
    get!(b, "isMoving", |o| o.vars.moving);
    set!(b, "setMoving", bool_arg, |o, v| o.vars.moving = v);
    get!(b, "isFalling", |o| o.is_falling());
    get!(b, "isbFalling", |o| o.vars.falling);
    set!(b, "setbFalling", bool_arg, |o, v| o.vars.falling = v);
    get!(b, "getFallTime", |o| o.vars.fall_time);
    set!(b, "setFallTime", float_arg, |o, v| o.vars.fall_time = v);
    b.method("clearFallDamage", |c| {
        chr_of(c)?.borrow_mut().clear_fall_damage();
        Ok(0)
    });
    get!(b, "isClimbingThroughWindow", |o| {
        o.is_current_state_id(pz_characters::character::states::ids::CLIMB_THROUGH_WINDOW)
    });
    get!(b, "isUnarmed", |o| o.is_unarmed());
    get!(b, "isMeleeWeaponEquipped", |o| o.is_melee_weapon_equipped());
    get!(b, "isRangedWeaponEquipped", |o| o.is_ranged_weapon_equipped());
    get!(b, "isAimingFirearmEquipped", |o| o.is_aiming_firearm_equipped());
    get!(b, "isNotHoldingHandWeapon", |o| o.is_unarmed());
    get!(b, "isPerformingAttackAnimation", |o| o.vars.performing_attack_animation);
    get!(b, "isPerformingShoveAnimation", |o| o.vars.performing_shove_animation);
    get!(b, "isPerformingStompAnimation", |o| o.vars.performing_stomp_animation);
    get!(b, "isPerformingHostileAnimation", |o| o.is_performing_hostile_animation());
    get!(b, "isPerformingGrappleAnimation", |o| o.vars.performing_grapple_grab_animation);
    get!(b, "isShoving", |o| o.vars.performing_shove_animation || o.vars.do_shove);
    get!(b, "isDoStomp", |o| o.vars.aim_at_floor && o.vars.do_shove);
    get!(b, "isUnderVehicle", |o| o.vars.under_vehicle);
    get!(b, "isCurrentlyBusy", |o| o.is_currently_busy());
    get!(b, "isCurrentlyIdle", |o| o.environment.currently_idle);
    get!(b, "isRemote", |o| o.vars.remote);
    get!(b, "isDeathDragDown", |o| o.death_drag_down);
    set!(b, "setDeathDragDown", bool_arg, |o, v| o.death_drag_down = v);
    get!(b, "isInTrees", |o| o.vars.in_trees_no_bush);
    get!(b, "isInTreesNoBush", |o| o.vars.in_trees_no_bush);
    get!(b, "isInARoom", |o| o.environment.square_in_room);
    get!(b, "isTurning90", |o| o.vars.turning90);
    get!(b, "isTurningAround", |o| o.vars.turning_around);
    get!(b, "isStrafing", |o| o.vars.path_strafing || o.vars.is_aiming);
    get!(b, "isAutoWalk", |o| o.player.auto_walk);
    get!(b, "isOverEncumbered", |o| o.vars.over_encumbered);
    get!(b, "isNearSirenVehicle", |o| o.environment.near_siren_vehicle);
    b.method("isNpc", |c| {
        let v = {
            let chr = chr_of(c)?;
            let chr = chr.borrow();
            chr.player.npc || chr.path.npc
        };
        Ok(c.push(v))
    });
    b.method("isGettingUp", |c| {
        let v = chr_of(c)?.borrow().is_getting_up();
        Ok(c.push(v))
    });
    // `isDoingActionThatCanBeCancelled()`.
    b.method("isDoingActionThatCanBeCancelled", |c| {
        let v = chr_of(c)?.borrow().character_actions.borrow().first().is_some();
        Ok(c.push(v))
    });
    b.method("isCurrentActionPathfinding", |c| Ok({
        let v = chr_of(c)?.borrow().path.path2.is_some();
        c.push(v)
    }));
    for name in ["hasPath", "isPathing"] {
        b.method(name, |c| {
            let v = chr_of(c)?.borrow().path.path2.is_some();
            Ok(c.push(v))
        });
    }
    // The look follows what the character wears and holds: the renderer
    // compares it every frame, so asking for a new model is already done.
    for name in [
        "resetModel",
        "resetModelNextFrame",
        "resetEquippedHandsModels",
        "reloadOutfit",
        "OnClothingUpdated",
        "OnEquipmentUpdated",
        "syncClothing",
        "flagForHotSave",
        "updateHandEquips",
        "updateSpeedModifiers",
        "updateDiscomfortModifiers",
        "checkUpdateModelTextures",
        "postUpdateModelTextures",
        "postUpdateEquippedTextures",
    ] {
        b.method(name, |c| {
            chr_of(c)?;
            Ok(0)
        });
    }
    b.method("onWornItemsChanged", |c| {
        chr_of(c)?.borrow_mut().on_worn_items_changed(&shared_script_manager());
        Ok(0)
    });
    p.method("syncVisuals", |c| {
        chr_of(c)?;
        Ok(0)
    });
}

// ---- where it is --------------------------------------------------------------

fn place(b: &ClassBuilder) {
    set!(b, "setX", float_arg, |o, v| o.set_x(v));
    set!(b, "setY", float_arg, |o, v| o.set_y(v));
    set!(b, "setZ", float_arg, |o, v| o.set_z(v));
    get!(b, "getLastX", |o| o.vars.last_x);
    get!(b, "getLastY", |o| o.vars.last_y);
    get!(b, "getLastZ", |o| o.vars.last_z);
    set!(b, "setLastX", float_arg, |o, v| o.vars.last_x = v);
    set!(b, "setLastY", float_arg, |o, v| o.vars.last_y = v);
    set!(b, "setLastZ", float_arg, |o, v| o.vars.last_z = v);
    get!(b, "getNextX", |o| o.vars.next_x);
    get!(b, "getNextY", |o| o.vars.next_y);
    set!(b, "setNextX", float_arg, |o, v| o.vars.next_x = v);
    set!(b, "setNextY", float_arg, |o, v| o.vars.next_y = v);
    get!(b, "getXi", |o| o.vars.x.floor() as i32);
    get!(b, "getYi", |o| o.vars.y.floor() as i32);
    get!(b, "getZi", |o| o.vars.z.floor() as i32);
    b.method("setPosition", |c| {
        let (x, y) = (float_arg(c, 1), float_arg(c, 2));
        let z = (c.nargs() > 3).then(|| float_arg(c, 3));
        move_to(&chr_of(c)?, x, y, z);
        Ok(0)
    });
    // `teleportTo(x, y[, z])`: without `z` the character keeps its floor.
    b.method("teleportTo", |c| {
        let (x, y) = (float_arg(c, 1), float_arg(c, 2));
        let z = (c.nargs() > 3).then(|| float_arg(c, 3));
        move_to(&chr_of(c)?, x, y, z);
        Ok(0)
    });
    get!(b, "isCollidedN", |o| o.vars.collided_n);
    get!(b, "isCollidedS", |o| o.vars.collided_s);
    get!(b, "isCollidedE", |o| o.vars.collided_e);
    get!(b, "isCollidedW", |o| o.vars.collided_w);
    get!(b, "isCollided", |o| {
        o.vars.collided_n || o.vars.collided_s || o.vars.collided_e || o.vars.collided_w
    });
    get!(b, "isCollidedThisFrame", |o| o.vars.collided_this_frame);
    get!(b, "isCollidedWithDoor", |o| o.vars.collided_with_door);
    get!(b, "isCollidedWithVehicle", |o| o.vars.collided_with_vehicle);
    get!(b, "getCollideType", |o| o.vars.collide_type.clone());
    get!(b, "isCollidable", |o| o.path.collidable);
    set!(b, "setCollidable", bool_arg, |o, v| o.set_collidable(v));
    get!(b, "isShootable", |o| o.vars.shootable);
    set!(b, "setShootable", bool_arg, |o, v| o.vars.shootable = v);
    get!(b, "isDestroyed", |o| o.vars.destroyed);
    set!(b, "setDestroyed", bool_arg, |o, v| o.vars.destroyed = v);
    for name in ["getMovingSquare"] {
        b.method(name, |c| {
            let sq = {
                let chr = chr_of(c)?;
                let chr = chr.borrow();
                chr.path.moving_square.or(chr.path.current_square)
            };
            let v = sq.map_or(Value::Nil, |(x, y, z)| crate::bind_world::square_value(x, y, z));
            Ok(c.push(v))
        });
    }
    b.method("getLastSquare", |c| {
        let sq = chr_of(c)?.borrow().vars.last_square;
        let v = sq.map_or(Value::Nil, |(x, y, z)| crate::bind_world::square_value(x, y, z));
        Ok(c.push(v))
    });
    // What the square answers, asked of the character standing on it.
    for (name, of_square) in [
        ("getBuilding", "getBuilding"),
        ("getCurrentBuilding", "getBuilding"),
        ("getCurrentBuildingDef", "getBuildingDef"),
        ("getCurrentRoomDef", "getRoomDef"),
        ("getCurrentZone", "getZone"),
        ("getChunk", "getChunk"),
    ] {
        b.method(name, move |c| {
            let sq = chr_of(c)?.borrow().current_square_xyz();
            let v = match sq {
                Some((x, y, z)) => {
                    let square = crate::bind_world::square_value(x, y, z);
                    call(c.thread, &square, of_square, &[])?
                }
                None => Value::Nil,
            };
            Ok(c.push(v))
        });
    }
    b.method("getDistanceSq", |c| {
        let v = match chr_from_value(&c.arg(1)) {
            Some(other) => {
                let (x, y, z) = {
                    let o = other.borrow();
                    (o.vars.x, o.vars.y, o.vars.z)
                };
                let chr = chr_of(c)?;
                let chr = chr.borrow();
                let (dx, dy, dz) = (chr.vars.x - x, chr.vars.y - y, chr.vars.z - z);
                dx * dx + dy * dy + dz * dz
            }
            None => {
                let other = c.arg(1);
                let mut at = |n: &str| -> LuaResult<f32> { Ok(call(c.thread, &other, n, &[])?.as_num().unwrap_or(0.0) as f32) };
                let (x, y) = (at("getX")?, at("getY")?);
                let chr = chr_of(c)?;
                let chr = chr.borrow();
                let (dx, dy) = (chr.vars.x - x, chr.vars.y - y);
                dx * dx + dy * dy
            }
        };
        Ok(c.push(float_value(v)))
    });
    // `canReachTo(square)`: `getCurrentSquare().canReachTo(square)`.
    b.method("canReachTo", |c| {
        let sq = chr_of(c)?.borrow().current_square_xyz();
        let target = c.arg(1);
        let v = match sq {
            Some((x, y, z)) if !target.is_nil() => {
                let here = crate::bind_world::square_value(x, y, z);
                call(c.thread, &here, "canReachTo", &[target])?.truthy()
            }
            _ => false,
        };
        Ok(c.push(v))
    });
    // `canStandAt(x, y, z)`: a square with a floor and nothing solid.
    b.method("canStandAt", |c| {
        chr_of(c)?;
        let (x, y, z) = (num_arg(c, 1).floor() as i32, num_arg(c, 2).floor() as i32, num_arg(c, 3).floor() as i32);
        let sq = crate::bind_world::square_value(x, y, z);
        let v = !sq.is_nil() && call(c.thread, &sq, "canStand", &[])?.truthy();
        Ok(c.push(v))
    });
}

/// `teleportTo`: the character stands at the new place, and was already
/// there last frame (so nothing in between stops it).
fn move_to(chr: &LuaGameCharacterRef, x: f32, y: f32, z: Option<f32>) {
    let mut o = chr.borrow_mut();
    o.set_x(x);
    o.set_y(y);
    if let Some(z) = z {
        o.set_z(z);
    }
    (o.vars.last_x, o.vars.last_y) = (x, y);
    let z = o.vars.z;
    o.vars.last_z = z;
    let here = (x.floor() as i32, y.floor() as i32, z.floor() as i32);
    if !crate::bind_world::square_value(here.0, here.1, here.2).is_nil() {
        o.path.current_square = Some(here);
        o.path.moving_square = Some(here);
        o.vars.last_square = Some(here);
    }
}

// ---- where it looks ----------------------------------------------------------

fn facing(b: &ClassBuilder, p: &ClassBuilder) {
    // `getForwardDirection([out])`.
    b.method("getForwardDirection", |c| {
        let (x, y) = {
            let chr = chr_of(c)?;
            let chr = chr.borrow();
            (chr.vars.forward_x, chr.vars.forward_y)
        };
        let v = vector_out(c, 1, x, y);
        Ok(c.push(v))
    });
    get!(b, "getForwardDirectionX", |o| o.vars.forward_x);
    get!(b, "getForwardDirectionY", |o| o.vars.forward_y);
    for name in ["setForwardDirection", "setTargetAndCurrentDirection"] {
        b.method(name, |c| {
            let (x, y) = vector_arg(c, 1)?;
            chr_of(c)?.borrow_mut().set_forward_direction(x, y);
            Ok(0)
        });
    }
    b.method("setForwardDirectionFromIsoDirection", |c| {
        let chr = chr_of(c)?;
        let d = chr.borrow().vars.dir;
        chr.borrow_mut().set_forward_iso_direction(d);
        Ok(0)
    });
    get!(b, "getDirectionAngle", |o| o.direction_angle());
    get!(b, "getDirectionAngleRadians", |o| o.direction_angle_radians());
    set!(b, "setDirectionAngle", float_arg, |o, v| o.set_direction_angle(v));
    get!(b, "getLookAngleRadians", |o| o.direction_angle_radians());
    get!(b, "getLookDirectionX", |o| o.look_vector_exact().0);
    get!(b, "getLookDirectionY", |o| o.look_vector_exact().1);
    get!(b, "getAnimAngle", |o| o.vars.anim_angle);
    get!(b, "getAnimAngleRadians", |o| o.vars.anim_angle.to_radians());
    get!(b, "getTwist", |o| o.vars.twist);
    get!(b, "getTargetTwist", |o| o.vars.target_twist);
    get!(b, "getShoulderTwist", |o| o.vars.shoulder_twist);
    get!(b, "getExcessTwist", |o| o.vars.excess_twist);
    b.method("getLookVector", |c| {
        let (x, y) = chr_of(c)?.borrow().look_vector_exact();
        let v = vector_out(c, 1, x, y);
        Ok(c.push(v))
    });
    p.method("getAimVector", |c| {
        let (x, y) = chr_of(c)?.borrow().look_vector_exact();
        let v = vector_out(c, 1, x, y);
        Ok(c.push(v))
    });
    // `facePosition(x, y)`: the exact point, not the middle of its square.
    b.method("facePosition", |c| {
        let (x, y) = (float_arg(c, 1), float_arg(c, 2));
        let chr = chr_of(c)?;
        let mut o = chr.borrow_mut();
        let (dx, dy) = (x - o.vars.x, y - o.vars.y);
        if dx != 0.0 || dy != 0.0 {
            o.set_forward_direction(dx, dy);
        }
        Ok(0)
    });
    b.method("isFacingLocation", |c| {
        let (x, y, dot) = (float_arg(c, 1), float_arg(c, 2), float_arg(c, 3));
        let v = chr_of(c)?.borrow().is_facing_location(x, y, dot);
        Ok(c.push(v))
    });
    b.method("isFacingObject", |c| {
        let target = c.arg(1);
        let dot = float_arg(c, 2);
        let Some((x, y)) = facing_point(c, &target)? else { return Ok(c.push(false)) };
        let v = chr_of(c)?.borrow().is_facing_location(x, y, dot);
        Ok(c.push(v))
    });
    b.method("getDotWithForwardDirection", |c| {
        let (x, y) = (float_arg(c, 1), float_arg(c, 2));
        let v = chr_of(c)?.borrow().dot_with_forward_direction(x, y);
        Ok(c.push(float_value(v)))
    });
}

/// `getFacingPosition` of anything Lua can name: a character or a vehicle
/// is faced where it stands, a map object at its nearest side.
fn facing_point(c: &mut NativeCall<'_>, target: &Value) -> LuaResult<Option<(f32, f32)>> {
    if target.is_nil() {
        return Ok(None);
    }
    if let Some(other) = chr_from_value(target) {
        let o = other.borrow();
        return Ok(Some((o.vars.x, o.vars.y)));
    }
    let (x, y, z) = {
        let chr = chr_of(c)?;
        let o = chr.borrow();
        (o.vars.x, o.vars.y, o.vars.z)
    };
    if let Some(vehicle) = pz_vehicles::lua::vehicle_from_value(target) {
        let point = vehicle.facing_position(x, y, z);
        return Ok(Some((point.x, point.y)));
    }
    if crate::bind_world_object::object_from_value(target).is_some() {
        let point = crate::bind_climb::with_live_object(target, |adapter, square, object, _| {
            adapter
                .try_closest_facing_position(square, object, x, y)
                .map_err(crate::bind_world_object::host_error)
        })?;
        return Ok(point.flatten());
    }
    let x = call(c.thread, target, "getX", &[])?.as_num();
    let y = call(c.thread, target, "getY", &[])?.as_num();
    Ok(x.zip(y).map(|(x, y)| (x as f32 + 0.5, y as f32 + 0.5)))
}

// ---- cheats and admin powers -------------------------------------------------

/// Each cheat's `CheatType` with its getter and setter.
const CHEATS: &[(&str, &[&str], &[&str])] = &[
    ("INVISIBLE", &["isInvisible"], &["setInvisible"]),
    ("GOD_MODE", &["isInvulnerable", "isInvincible"], &["setGodMod", "setInvulnerable", "setInvincible"]),
    ("NO_CLIP", &["isNoClip"], &["setNoClip"]),
    ("UNLIMITED_ENDURANCE", &[], &["setUnlimitedEndurance"]),
    ("UNLIMITED_CARRY", &[], &["setUnlimitedCarry"]),
    ("UNLIMITED_AMMO", &["isUnlimitedAmmo"], &["setUnlimitedAmmo"]),
    ("BUILD", &[], &["setBuildCheat"]),
    ("FARMING", &["isFarmingCheat"], &["setFarmingCheat"]),
    ("FISHING", &["isFishingCheat"], &["setFishingCheat"]),
    ("HEALTH", &["isHealthCheat"], &["setHealthCheat"]),
    ("MECHANICS", &["isMechanicsCheat"], &["setMechanicsCheat"]),
    ("MOVABLES", &[], &["setMovablesCheat"]),
    ("FAST_MOVE", &["isFastMoveCheat"], &["setFastMoveCheat"]),
    ("TIMED_ACTION_INSTANT", &["isTimedActionInstantCheat"], &["setTimedActionInstantCheat"]),
    ("KNOW_ALL_RECIPES", &["isKnowAllRecipes"], &["setKnowAllRecipes"]),
    ("ZOMBIES_DONT_ATTACK", &["isZombiesDontAttack"], &["setZombiesDontAttack"]),
    ("ALWAYS_DAY", &["isAlwaysDayCheat"], &["setAlwaysDayCheat"]),
    ("ANIMAL", &["isAnimalCheat"], &["setAnimalCheat"]),
    ("ANIMAL_EXTRA_VALUES", &["isAnimalExtraValuesCheat"], &["setAnimalExtraValuesCheat"]),
    ("BRUSH_TOOL", &["isCanUseBrushTool"], &["setCanUseBrushTool"]),
    ("DEBUG_CONTEXT_MENU", &["canUseDebugContextMenu"], &["setCanUseDebugContextMenu"]),
    ("LOOT_ZED", &["canUseLootZed"], &["setCanUseLootZed"]),
    ("LOOT_LOG", &["canUseLootLog"], &["setCanUseLootLog"]),
    ("CAN_SEE_EVERYONE", &["canSeeAll", "isSeeEveryone"], &["setCanSeeAll"]),
    ("CAN_HEAR_EVERYONE", &["canHearAll"], &["setCanHearAll"]),
];

fn set_cheat(chr: &LuaGameCharacterRef, cheat: &str, on: bool) {
    let ctx = current_sim_context();
    let mut o = chr.borrow_mut();
    o.cheats.set(&*ctx, cheat, on);
    if cheat == "NO_CLIP" {
        o.vars.no_clip = o.cheats.is_set(&*ctx, cheat);
    }
}

fn cheats(b: &ClassBuilder, p: &ClassBuilder) {
    for (cheat, getters, setters) in CHEATS {
        for name in *getters {
            for class in [b, p] {
                class.method(name, move |c| {
                    let ctx = current_sim_context();
                    let v = chr_of(c)?.borrow().cheats.is_set(&*ctx, cheat);
                    Ok(c.push(v))
                });
            }
        }
        for name in *setters {
            for class in [b, p] {
                class.method(name, move |c| {
                    let on = bool_arg(c, 1);
                    set_cheat(&chr_of(c)?, cheat, on);
                    Ok(0)
                });
            }
        }
    }
    // `setCheat(CheatType, value)`.
    b.method("setCheat", |c| {
        let cheat = match c.arg(1) {
            Value::Object(o) => o.as_any().downcast_ref::<JavaEnum>().map(|e| e.name),
            _ => None,
        }
        .ok_or_else(npe)?;
        let on = bool_arg(c, 2);
        set_cheat(&chr_of(c)?, cheat, on);
        Ok(0)
    });
    // Single player has no roles: nobody shows an admin tag.
    b.method("isShowAdminTag", |c| Ok(c.push(false)));
    b.method("setShowAdminTag", |_| Ok(0));
    // `getAccessLevel()`: "" out of a server's staff.
    p.method("getAccessLevel", |c| Ok(c.push("")));
    p.method("isAccessLevel", |c| {
        let v = str_arg(c, 1).is_none_or(|s| s.is_empty() || s.eq_ignore_ascii_case("none"));
        Ok(c.push(v))
    });
}

// ---- recipes, books and media ---------------------------------------------------

/// A live list over a `Vec<String>` of the character.
fn string_list(
    chr: LuaGameCharacterRef,
    read: impl Fn(&LuaGameCharacter) -> &Vec<String> + 'static,
    write: impl Fn(&mut LuaGameCharacter, Vec<String>) + 'static,
) -> Value {
    let to = chr.clone();
    let read = move || read(&chr.borrow()).iter().map(|s| Value::from(s.as_str())).collect::<Vec<_>>();
    let write = move |items: Vec<Value>| {
        let items = items
            .iter()
            .filter_map(|v| match v {
                Value::Str(s) => Some(s.to_string()),
                _ => None,
            })
            .collect();
        write(&mut to.borrow_mut(), items);
        Ok(())
    };
    Value::Object(Rc::new(JavaList::live(read, Some(Box::new(write)))))
}

fn knowledge(b: &ClassBuilder, p: &ClassBuilder) {
    b.method("getKnownRecipes", |c| {
        let v = string_list(chr_of(c)?, |o| &o.known_recipes, |o, v| o.known_recipes = v);
        Ok(c.push(v))
    });
    // `learnRecipe(name[, checkMetaRecipe])`: true when it was new.
    b.method("learnRecipe", |c| {
        let Some(name) = str_arg(c, 1) else { return Ok(c.push(false)) };
        let chr = chr_of(c)?;
        let new = {
            let mut o = chr.borrow_mut();
            let new = !o.known_recipes.iter().any(|r| **r == *name);
            if new {
                o.known_recipes.push(name.to_string());
            }
            new
        };
        Ok(c.push(new))
    });
    b.method("forgetRecipes", |c| {
        chr_of(c)?.borrow_mut().known_recipes.clear();
        Ok(0)
    });
    // `isRecipeActuallyKnown(recipe or name)`: `isRecipeKnown(it, true)`.
    b.method("isRecipeActuallyKnown", |c| {
        let (this, recipe) = (c.arg(0), c.arg(1));
        let v = call(c.thread, &this, "isRecipeKnown", &[recipe, Value::Bool(true)])?;
        Ok(c.push(v))
    });
    p.method("getAlreadyReadBook", |c| {
        let v = string_list(
            chr_of(c)?,
            |o| &o.player_fields.already_read_book,
            |o, v| o.player_fields.already_read_book = v,
        );
        Ok(c.push(v))
    });
    b.method("setAlreadyReadPages", |c| {
        let Some(book) = str_arg(c, 1) else { return Ok(0) };
        let pages = int_arg(c, 2);
        let chr = chr_of(c)?;
        let mut o = chr.borrow_mut();
        match o.read_books.iter_mut().find(|r| *r.full_type == *book) {
            Some(r) => r.already_read_pages = pages,
            None => o.read_books.push(pz_characters::character::save::ReadBook {
                full_type: book.to_string(),
                already_read_pages: pages,
            }),
        }
        Ok(0)
    });
    // `addReadLiterature(name[, day])`: the day it was read, today without.
    b.method("addReadLiterature", |c| {
        let Some(name) = str_arg(c, 1) else { return Ok(0) };
        let day = if c.nargs() > 2 {
            int_arg(c, 2)
        } else {
            crate::bind_climate::shared_game_time().borrow().nights_survived
        };
        chr_of(c)?.borrow_mut().read_literature.insert(name.to_string(), day);
        Ok(0)
    });
    b.method("addReadPrintMedia", |c| {
        if let Some(id) = str_arg(c, 1) {
            chr_of(c)?.borrow_mut().read_print_media.insert(id.to_string(), ());
        }
        Ok(0)
    });
    // `addReadMap(item)`: the map's media id becomes read print media.
    b.method("addReadMap", |c| {
        if c.arg(1).is_nil() {
            return Ok(0);
        }
        let item = crate::bind_items::item_arg(c, 1)?;
        let media = pz_inventory::row_read_flags::map_media_id_ref(&item).map_err(crate::bind_world_object::host_error)?;
        if let Some(id) = media {
            chr_of(c)?.borrow_mut().read_print_media.insert(id.to_string(), ());
        }
        Ok(0)
    });
    b.method("isKnownMediaLine", |c| {
        let v = str_arg(c, 1).is_some_and(|s| chr_of(c).is_ok_and(|o| o.borrow().known_media_lines.contains_key(s.trim())));
        Ok(c.push(v))
    });
    b.method("addKnownMediaLine", |c| {
        if let Some(s) = str_arg(c, 1).filter(|s| !s.trim().is_empty()) {
            chr_of(c)?.borrow_mut().known_media_lines.insert(s.trim().to_string(), ());
        }
        Ok(0)
    });
    b.method("removeKnownMediaLine", |c| {
        if let Some(s) = str_arg(c, 1) {
            chr_of(c)?.borrow_mut().known_media_lines.remove(s.trim());
        }
        Ok(0)
    });
    b.method("clearKnownMediaLines", |c| {
        chr_of(c)?.borrow_mut().known_media_lines.clear();
        Ok(0)
    });
    // `tooDarkToRead()`: the square's light for this player is under 0.43.
    p.method("tooDarkToRead", |c| {
        let (square, index, driving) = {
            let chr = chr_of(c)?;
            let o = chr.borrow();
            (o.current_square_xyz(), o.player.player_index.max(0), o.environment.in_vehicle)
        };
        let v = match square {
            Some((x, y, z)) if !driving => {
                let sq = crate::bind_world::square_value(x, y, z);
                let light = call(c.thread, &sq, "getLightLevel", &[Value::from(index)])?;
                light.as_num().is_some_and(|l| l < 0.43)
            }
            _ => false,
        };
        Ok(c.push(v))
    });
    p.method("isFavouriteRecipe", |c| {
        let name = match c.arg(1) {
            Value::Str(s) => Some(s.to_string()),
            v @ Value::Object(_) => match call(c.thread, &v, "getName", &[])? {
                Value::Str(s) => Some(s.to_string()),
                _ => None,
            },
            _ => None,
        };
        let chr = chr_of(c)?;
        let v = name.is_some_and(|n| {
            // `BaseCraftingLogic.getFavouriteModDataString(recipe)`.
            let mut o = chr.borrow_mut();
            o.get_mod_data().get_str(&format!("craftFavourite:{n}")).truthy()
        });
        Ok(c.push(v))
    });
}

// ---- items hanging from the body (the hotbar) -------------------------------------

/// `initAttachedItems("Human")` on first use.
pub(crate) fn ensure_attached(chr: &LuaGameCharacterRef) -> LuaResult<()> {
    if chr.borrow().items.attached_items.is_some() {
        return Ok(());
    }
    let group = shared_characters().borrow_mut().attached_locations.get_group(Some("Human")).map_err(java_error)?;
    chr.borrow_mut().items.attached_items = Some(AttachedItems::new(group));
    Ok(())
}

/// The attached items as Lua sees them, for [`AttachedItemsObject::Of`].
pub(crate) fn attached_view(chr: &LuaGameCharacterRef) -> LuaResult<AttachedItems<LuaItem>> {
    ensure_attached(chr)?;
    let (group, items) = {
        let o = chr.borrow();
        (o.items.attached_items.as_ref().expect("just made").group().clone(), o.items.attached())
    };
    let mut view = AttachedItems::new(group);
    for (location, item) in items {
        let item = LuaItem(crate::bind_items::item_value(&item));
        view.set_item(Some(&location), Some(item)).map_err(java_error)?;
    }
    Ok(view)
}

/// Keeps what Lua did to an [`attached_view`].
pub(crate) fn store_attached(chr: &LuaGameCharacterRef, view: &AttachedItems<LuaItem>) -> LuaResult<()> {
    let mut items = AttachedItems::new(view.group().clone());
    for a in view.items() {
        if let Some(item) = crate::bind_items::item_arg_value(&a.item().0) {
            items.set_item(Some(a.location()), Some(item.borrow().id)).map_err(java_error)?;
        }
    }
    chr.borrow_mut().items.attached_items = Some(items);
    Ok(())
}

fn attached(b: &ClassBuilder) {
    b.method("getAttachedItems", |c| {
        let chr = chr_of(c)?;
        ensure_attached(&chr)?;
        let v = super::canonical((super::Handle::AttachedItems, Rc::as_ptr(&chr) as usize, 0), || {
            Value::Object(Rc::new(AttachedItemsObject::Of(chr.clone())))
        });
        Ok(c.push(v))
    });
    b.method("getAttachedItem", |c| {
        let location = str_arg(c, 1);
        let item = attached_view(&chr_of(c)?)?.item(location.as_deref()).map_err(java_error)?;
        Ok(c.push(item.map_or(Value::Nil, |i| i.0)))
    });
    b.method("setAttachedItem", |c| {
        let location = str_arg(c, 1);
        let id = opt_item_id(c, 2)?;
        let chr = chr_of(c)?;
        ensure_attached(&chr)?;
        let mut o = chr.borrow_mut();
        let items = o.items.attached_items.as_mut().expect("just made");
        items.set_item(location.as_deref(), id).map_err(java_error)?;
        Ok(0)
    });
    b.method("removeAttachedItem", |c| {
        let id = opt_item_id(c, 1)?;
        let chr = chr_of(c)?;
        if let (Some(id), Some(items)) = (id, chr.borrow_mut().items.attached_items.as_mut()) {
            items.remove(&id);
        }
        Ok(0)
    });
    b.method("clearAttachedItems", |c| {
        if let Some(items) = chr_of(c)?.borrow_mut().items.attached_items.as_mut() {
            items.clear();
        }
        Ok(0)
    });
    b.method("isAttachedItem", |c| {
        let id = opt_item_id(c, 1)?;
        let v = id.is_some_and(|id| {
            chr_of(c).is_ok_and(|o| o.borrow().items.attached_items.as_ref().is_some_and(|a| a.contains(&id)))
        });
        Ok(c.push(v))
    });
    b.method("getAttachedLocationGroup", |c| {
        let chr = chr_of(c)?;
        ensure_attached(&chr)?;
        let g = chr.borrow().items.attached_items.as_ref().expect("just made").group().clone();
        Ok(c.push(group_value(&g)))
    });
}

// ---- the note over the head -------------------------------------------------------

fn halo(b: &ClassBuilder) {
    // `setHaloNote(text[, time])` in green, or with its colour and time.
    for name in ["setHaloNote", "transmitHaloNote"] {
        b.method(name, |c| {
            let chr = chr_of(c)?;
            let Some(text) = str_arg(c, 1) else { return Ok(0) };
            let (rgb, time) = match c.nargs() {
                0..=2 => (None, None),
                3 => (None, Some(float_arg(c, 2))),
                _ => (Some((int_arg(c, 2), int_arg(c, 3), int_arg(c, 4))), Some(float_arg(c, 5))),
            };
            crate::chat::halo::set_note(&chr, &text, rgb.unwrap_or((0, 255, 0)), time);
            Ok(0)
        });
    }
    b.method("getHaloTimerCount", |c| {
        let v = crate::chat::halo::timer(&chr_of(c)?);
        Ok(c.push(float_value(v)))
    });
}

// ---- muscles, blood and dirt ------------------------------------------------------

/// A `BloodBodyPartType` argument: `None` for null.
fn blood_part_arg(c: &NativeCall<'_>, i: usize) -> Option<usize> {
    match c.arg(i) {
        Value::Object(o) => o.as_any().downcast_ref::<JavaEnum>().map(|e| e.ordinal as usize).filter(|&p| p < 17),
        Value::Num(n) => usize::try_from(n as i32).ok().filter(|&p| p < 17),
        _ => None,
    }
}

/// The work of one tick tires these parts of the character's body.
pub(crate) fn strain_parts(c: &mut NativeCall<'_>, chr: &Value, parts: &[String], f: f32) -> LuaResult<()> {
    let Some(target) = chr_from_value(chr) else { return Ok(()) };
    let chars = shared_characters();
    with_ctx(c, chr, |ctx| {
        target.borrow_mut().strain_parts(&chars.borrow(), ctx, parts, f);
        Ok(())
    })
}

fn body(b: &ClassBuilder) {
    use pz_characters::character::SimContext;
    use pz_characters::Characters;
    type Strain = fn(&mut LuaGameCharacter, &Characters, &dyn SimContext, f32);
    let strains: [(&str, Strain); 6] = [
        ("addArmMuscleStrain", |o, ch, ctx, f| o.add_arm_muscle_strain(ch, ctx, f)),
        ("addLeftArmMuscleStrain", |o, ch, ctx, f| o.add_left_arm_muscle_strain(ch, ctx, f)),
        ("addBothArmMuscleStrain", |o, ch, ctx, f| o.add_both_arm_muscle_strain(ch, ctx, f)),
        ("addBackMuscleStrain", |o, ch, ctx, f| {
            let _ = o.add_back_muscle_strain(ch, ctx, f);
        }),
        ("addNeckMuscleStrain", |o, ch, ctx, f| o.add_muscle_strain_to(ch, ctx, f, &["Neck"])),
        ("addRightLegMuscleStrain", |o, ch, ctx, f| {
            o.add_muscle_strain_to(ch, ctx, f, &["UpperLeg_R", "LowerLeg_R", "Foot_R"])
        }),
    ];
    for (name, strain) in strains {
        b.method(name, move |c| {
            let f = float_arg(c, 1);
            let chr = chr_of(c)?;
            let v = character_value(&chr);
            let chars = shared_characters();
            with_ctx(c, &v, |ctx| {
                strain(&mut chr.borrow_mut(), &chars.borrow(), ctx, f);
                Ok(())
            })?;
            Ok(0)
        });
    }
    // `addStiffness(BodyPartType, amount)`.
    b.method("addStiffness", |c| {
        let part = match c.arg(1) {
            Value::Object(o) => o.as_any().downcast_ref::<JavaEnum>().map(|e| e.ordinal as usize),
            Value::Num(n) => Some(n as usize),
            _ => None,
        };
        let amount = float_arg(c, 2);
        if let Some(p) = part {
            if let Some(p) = chr_of(c)?.borrow_mut().body_damage.parts.get_mut(p) {
                p.add_stiffness(amount);
            }
        }
        Ok(0)
    });
    b.method("exert", |c| {
        let f = float_arg(c, 1);
        let chars = shared_characters();
        let chars = chars.borrow();
        chr_of(c)?.borrow_mut().exert(&shared_script_manager(), &chars, f);
        Ok(0)
    });
    // `addDirt(part, count, allLayers)`: a random part without one, one
    // dirt without a count.
    for name in ["addDirt", "addLotsOfDirt"] {
        b.method(name, move |c| {
            let part = blood_part_arg(c, 1);
            let mut count = if matches!(c.arg(2), Value::Num(_)) { int_arg(c, 2) } else { pz_core::random::next(4) + 1 };
            if name == "addLotsOfDirt" {
                count = (count * 5).max(5);
            }
            let all = bool_arg(c, 3);
            let chr = chr_of(c)?;
            let v = character_value(&chr);
            with_ctx(c, &v, |ctx| {
                chr.borrow_mut().add_dirt_part(&shared_script_manager(), ctx, part, count, all);
                Ok(())
            })?;
            Ok(0)
        });
    }
    // `addHole(part[, allLayers])`: whether the clothes got one.
    b.method("addHole", |c| {
        let part = blood_part_arg(c, 1).unwrap_or_else(|| pz_core::random::outfit_rng::next_range(0, 17) as usize);
        let all = bool_arg(c, 2);
        let chr = chr_of(c)?;
        let v = character_value(&chr);
        let made = with_ctx(c, &v, |ctx| Ok(chr.borrow_mut().add_hole_at(&shared_script_manager(), ctx, part, all)))?;
        Ok(c.push(made))
    });
    // `addBlood(part, scratched, bitten, allLayers)`.
    b.method("addBlood", |c| {
        let part = blood_part_arg(c, 1);
        let (scratched, bitten, all) = (bool_arg(c, 2), bool_arg(c, 3), bool_arg(c, 4));
        let chr = chr_of(c)?;
        let v = character_value(&chr);
        with_ctx(c, &v, |ctx| {
            chr.borrow_mut().add_blood_part(&shared_script_manager(), ctx, part, scratched, bitten, all);
            Ok(())
        })?;
        Ok(0)
    });
    get!(b, "getAge", |o| o.age);
    set!(b, "setAge", int_arg, |o, v| o.age = v);
    get!(b, "getTotalBlood", |o| o.environment.total_blood);
    b.method("forceAwake", |c| {
        chr_of(c)?.borrow_mut().force_awake();
        Ok(0)
    });
    // `getFullName()`: the descriptor's names, "Bob Smith" without one.
    b.method("getFullName", |c| {
        let v = chr_of(c)?.borrow().descriptor.as_ref().map_or_else(
            || "Bob Smith".to_string(),
            |d| {
                let d = d.borrow();
                format!("{} {}", d.forename.as_deref().unwrap_or_default(), d.surname.as_deref().unwrap_or_default())
            },
        );
        Ok(c.push(v))
    });
    // `getItemVisuals([out])`: the visual of each worn item.
    b.method("getItemVisuals", |c| {
        let items = chr_of(c)?.borrow().items.worn().collect::<Vec<_>>();
        let mut visuals = Vec::new();
        for item in &items {
            let v = crate::bind_item_visual::get_visual(item)?;
            if !v.is_nil() {
                visuals.push(v);
            }
        }
        if let Value::Object(o) = c.arg(1) {
            if let Some(list) = o.as_any().downcast_ref::<JavaList>() {
                for v in visuals {
                    list.push(v)?;
                }
                return Ok(0);
            }
        }
        Ok(c.push(list_value(visuals)))
    });
    b.method("getVisual", |c| {
        let this = c.arg(0);
        let v = call(c.thread, &this, "getHumanVisual", &[])?;
        Ok(c.push(v))
    });
}

// ---- plain fields -------------------------------------------------------------------

fn plain_fields(b: &ClassBuilder) {
    set!(b, "setZombieKills", int_arg, |o, v| o.zombie_kills = v);
    field!(b, "getSurvivorKills", "setSurvivorKills", int_arg, survivor_kills);
    set!(b, "setLastHourSleeped", int_arg, |o, v| o.last_hour_sleeped = v);
    set!(b, "setTimeOfSleep", float_arg, |o, v| o.time_of_sleep = v);
    set!(b, "setDelayToSleep", float_arg, |o, v| o.delay_to_actually_sleep = v);
    field!(b, "getDepressEffect", "setDepressEffect", float_arg, depress_effect);
    field!(b, "getDepressDelta", "setDepressDelta", float_arg, depress_delta);
    field!(b, "getMaxWeightBase", "setMaxWeightBase", int_arg, max_weight_base);
    field!(b, "getLevelUpMultiplier", "setLevelUpMultiplier", float_arg, level_up_multiplier);
    field!(b, "getCorpseSicknessRate", "setCorpseSicknessRate", float_arg, corpse_sickness_rate);
    field!(b, "getPatience", "setPatience", int_arg, patience);
    field!(b, "getSlowFactor", "setSlowFactor", float_arg, player.slow_factor);
    field!(b, "getSlowTimer", "setSlowTimer", float_arg, player.slow_timer);
    field!(b, "getSpeedMod", "setSpeedMod", float_arg, vars.speed_mod);
    field!(b, "getMoveDelta", "setMoveDelta", float_arg, vars.move_delta);
    field!(b, "getMomentumScalar", "setMomentumScalar", float_arg, vars.momentum_scalar);
    field!(b, "getBeenSprintingFor", "setBeenSprintingFor", float_arg, vars.been_sprinting_for);
    field!(b, "getMeleeDelay", "setMeleeDelay", float_arg, vars.melee_delay);
    field!(b, "getStaggerTimeMod", "setStaggerTimeMod", float_arg, vars.stagger_time_mod);
    field!(b, "getLastFallSpeed", "setLastFallSpeed", float_arg, vars.last_fall_speed);
    field!(b, "getLastHitCount", "setLastHitCount", int_arg, vars.last_hit_count);
    field!(b, "getMaxTwist", "setMaxTwist", float_arg, vars.max_twist);
    field!(b, "isBumpDone", "setBumpDone", bool_arg, vars.bump_done);
    field!(b, "isBumpFall", "setBumpFall", bool_arg, vars.bump_fall);
    field!(b, "isBumpStaggered", "setBumpStaggered", bool_arg, vars.bump_staggered);
    field!(b, "getBumpFallType", "setBumpFallType", text_arg, vars.bump_fall_type);
    field!(b, "isOnBed", "setOnBed", bool_arg, vars.on_bed);
    field!(b, "isNearWallCrouching", "setNearWallCrouching", bool_arg, vars.near_wall_crouching);
    field!(b, "isStaggerBack", "setIsStaggerBack", bool_arg, vars.stagger_back);
    field!(b, "isIgnoreStaggerBack", "setIgnoreStaggerBack", bool_arg, vars.ignore_stagger_back);
    field!(b, "isHeadLookAround", "setHeadLookAround", bool_arg, vars.head_look_around);
    field!(b, "isShoveStompAnim", "setShoveStompAnim", bool_arg, vars.shove_stomp_anim);
    field!(b, "isOnKillDone", "setOnKillDone", bool_arg, vars.on_kill_done);
    field!(b, "isVehicleCollision", "setVehicleCollision", bool_arg, vars.vehicle_collision);
    field!(b, "isKilledByFall", "setKilledByFall", bool_arg, killed_by_fall);
    field!(b, "isHideWeaponModel", "setHideWeaponModel", bool_arg, vars.hide_weapon_model);
    field!(b, "isHideEquippedHandL", "setHideEquippedHandL", bool_arg, vars.hide_equipped_hand_l);
    field!(b, "isHideEquippedHandR", "setHideEquippedHandR", bool_arg, vars.hide_equipped_hand_r);
    field!(b, "isAnimatingBackwards", "setAnimatingBackwards", bool_arg, vars.animating_backwards);
    field!(b, "isDeferredMovementEnabled", "setDeferredMovementEnabled", bool_arg, vars.deferred_movement_enabled);
    field!(b, "isDoDeathSound", "setDoDeathSound", bool_arg, vars.do_death_sound);
    field!(b, "isPlayingDeathSound", "setPlayingDeathSound", bool_arg, vars.playing_death_sound);
    field!(b, "getShoutType", "setShoutType", text_arg, vars.shout_type);
    field!(b, "getShoutItemModel", "setShoutItemModel", text_arg, vars.shout_item_model);
    field!(b, "getFireKillRate", "setFireKillRate", float_arg, vars.fire_kill_rate);
    field!(b, "getFireSpreadProbability", "setFireSpreadProbability", int_arg, vars.fire_spread_probability);
    field!(b, "getCurrentVerticalAimAngle", "setCurrentVerticalAimAngle", float_arg, vars.current_vertical_aim_angle);
    field!(b, "getTargetVerticalAimAngle", "setTargetVerticalAimAngle", float_arg, vars.target_vertical_aim_angle);
    get!(b, "getAimAtFloorAmount", |o| o.aim_at_floor_amount());
    get!(b, "getNumTwistBones", |o| o.vars.num_twist_bones);
    get!(b, "getIdleSquareTime", |o| o.idle_square_time);
    get!(b, "getNumSurvivorsInVicinity", |o| o.num_survivors_in_vicinity);
    get!(b, "getClothingDiscomfortModifier", |o| o.clothing_discomfort_modifier);
    get!(b, "getPersistentOutfitID", |o| o.zombie.persistent_outfit_id);
    get!(b, "getOutfitName", |o| {
        o.zombie.outfit_name.clone().or_else(|| o.human_visual.as_ref().and_then(|v| v.outfit.clone()))
    });
    get!(b, "getSneakLimpSpeedScale", |o| o.vars.sneak_limp_speed_scale);
    get!(b, "getFootInjuryTimer", |o| o.player.foot_injury_timer);
    get!(b, "getClickSound", |o| o.vars.click_sound.clone());
    get!(b, "getHurtSound", |o| o.zombie.hurt_sound.clone());
}

// ---- hands and inventory --------------------------------------------------------------

/// Whether `item` is of `wanted`, a short or a full type.
fn is_type(item: &pz_inventory::InventoryItem, wanted: &str) -> bool {
    if wanted.contains('.') {
        item.get_full_type() == wanted
    } else {
        item.get_type() == wanted
    }
}

fn hands(b: &ClassBuilder) {
    for name in ["HasItem"] {
        b.method(name, |c| {
            let wanted = str_arg(c, 1);
            let v = wanted.is_none_or(|w| {
                chr_of(c).is_ok_and(|o| o.borrow().items.inventory_items().iter().any(|i| is_type(&i.borrow(), &w)))
            });
            Ok(c.push(v))
        });
    }
    b.method("hasItems", |c| {
        let (this, kind, count) = (c.arg(0), c.arg(1), int_arg(c, 2));
        let inventory = call(c.thread, &this, "getInventory", &[])?;
        let have = call(c.thread, &inventory, "getItemCount", &[kind])?.as_num().unwrap_or(0.0);
        Ok(c.push(have as i32 >= count))
    });
    b.method("hasEquipped", |c| {
        let wanted = text_arg(c, 1);
        let chr = chr_of(c)?;
        let o = chr.borrow();
        let v = [o.items.primary_hand_item(), o.items.secondary_hand_item()]
            .into_iter()
            .flatten()
            .any(|i| is_type(&i.borrow(), &wanted));
        Ok(c.push(v))
    });
    b.method("hasEquippedTag", |c| {
        let tag = crate::bind_items::tag_id_arg(c, 1);
        let chr = chr_of(c)?;
        let o = chr.borrow();
        let v = tag.is_some_and(|t| {
            [o.items.primary_hand_item(), o.items.secondary_hand_item()].into_iter().flatten().any(|i| i.borrow().has_tag(&t))
        });
        Ok(c.push(v))
    });
    for name in ["hasWornTag", "isWearingTag"] {
        b.method(name, |c| {
            let tag = crate::bind_items::tag_id_arg(c, 1);
            let chr = chr_of(c)?;
            let o = chr.borrow();
            let v = tag.is_some_and(|t| o.items.worn().any(|i| i.borrow().has_tag(&t)));
            Ok(c.push(v))
        });
    }
    for (name, primary) in [("dropPrimaryHandItem", true), ("dropSecondaryHandItem", false)] {
        b.method(name, move |c| {
            let this = c.arg(0);
            let item = {
                let chr = chr_of(c)?;
                let o = chr.borrow();
                if primary { o.items.primary_hand_item() } else { o.items.secondary_hand_item() }
            };
            if item.is_some() {
                call(c.thread, &this, if primary { "setPrimaryHandItem" } else { "setSecondaryHandItem" }, &[Value::Nil])?;
            }
            Ok(0)
        });
    }
    // `getUseHandWeapon()`: the weapon of the swing, else the held one.
    for name in ["getUseHandWeapon", "getAttackingWeapon"] {
        b.method(name, |c| {
            let item = {
                let chr = chr_of(c)?;
                let o = chr.borrow();
                o.vars
                    .use_hand_weapon
                    .and_then(|id| o.items.item(id))
                    .or_else(|| o.items.primary_hand_item())
                    .filter(|i| pz_characters::character::items::is_hand_weapon(&i.borrow()))
            };
            Ok(c.push(item.as_ref().map_or(Value::Nil, crate::bind_items::item_value)))
        });
    }
    b.method("setUseHandWeapon", |c| {
        let id = opt_item_id(c, 1)?;
        chr_of(c)?.borrow_mut().vars.use_hand_weapon = id;
        Ok(0)
    });
    get!(b, "getFireMode", |o| o.fire_mode());
    b.method("isWearingGloves", |c| {
        let v = chr_of(c)?.borrow().is_wearing_gloves(&shared_script_manager());
        Ok(c.push(v))
    });
    // `hasFullInventory()`, `getFreeInventoryCapacity()`.
    b.method("getFreeInventoryCapacity", |c| {
        let this = c.arg(0);
        let weight = call(c.thread, &this, "getInventoryWeight", &[])?.as_num().unwrap_or(0.0);
        let v = f64::from(chr_of(c)?.borrow().max_weight()) - weight;
        Ok(c.push(v.max(0.0)))
    });
    b.method("hasFullInventory", |c| {
        let this = c.arg(0);
        let weight = call(c.thread, &this, "getInventoryWeight", &[])?.as_num().unwrap_or(0.0);
        let v = weight >= f64::from(chr_of(c)?.borrow().max_weight());
        Ok(c.push(v))
    });
    // `playDropItemSound(item)`: the item's `dropSound`.
    b.method("playDropItemSound", |c| {
        let (this, item) = (c.arg(0), c.arg(1));
        let sound = call(c.thread, &item, "getDropSound", &[])?;
        let v = match &sound {
            Value::Str(s) if !s.is_empty() => call(c.thread, &this, "playSound", &[sound.clone()])?,
            _ => Value::Num(0.0),
        };
        Ok(c.push(v))
    });
    b.method("playSoundLocal", |c| {
        let (this, name) = (c.arg(0), c.arg(1));
        let v = call(c.thread, &this, "playSound", &[name])?;
        Ok(c.push(v))
    });
    b.method("playHurtSound", |c| {
        let (this, name) = (c.arg(0), chr_of(c)?.borrow().zombie.hurt_sound.clone());
        call(c.thread, &this, "playSound", &[Value::from(name)])?;
        Ok(0)
    });
    // `playEmote(name)`: the action group's `EventEmote` with its name.
    b.method("playEmote", |c| {
        let name = text_arg(c, 1);
        let chr = chr_of(c)?;
        let mut o = chr.borrow_mut();
        o.set_var_str("emote", &name);
        o.report_event("EventEmote");
        Ok(0)
    });
    // `StartTimedActionAnim(event[, type])`, `StopTimedActionAnim()`.
    b.method("StartTimedActionAnim", |c| {
        let (event, kind) = (text_arg(c, 1), str_arg(c, 2));
        let chr = chr_of(c)?;
        let mut o = chr.borrow_mut();
        o.report_event(&event);
        if let Some(kind) = kind {
            o.set_var_str("TimedActionType", &kind);
        }
        o.vars.performing_an_action = true;
        Ok(0)
    });
    b.method("StopTimedActionAnim", |c| {
        let chr = chr_of(c)?;
        let mut o = chr.borrow_mut();
        o.clear_var("TimedActionType");
        o.report_event("Event_TA_Exit");
        o.vars.performing_an_action = false;
        Ok(0)
    });
}

// ---- IsoPlayer -------------------------------------------------------------------------

fn player_fields(p: &ClassBuilder) {
    get!(p, "getOnlineID", |o| i32::from(o.player.online_id));
    set!(p, "setOnlineID", int_arg, |o, v| o.player.online_id = v as i16);
    field!(p, "isJustMoved", "setJustMoved", bool_arg, player.just_moved);
    get!(p, "isWalking", |o| o.player.is_walking);
    get!(p, "isWaiting", |o| o.player.waiting);
    set!(p, "setWaiting", bool_arg, |o, v| o.player.waiting = v);
    set!(p, "setNpc", bool_arg, |o, v| {
        o.player.npc = v;
        o.path.npc = v;
    });
    field!(p, "isShowTag", "setShowTag", bool_arg, player_fields.show_tag);
    field!(p, "isFactionPvp", "setFactionPvp", bool_arg, player_fields.faction_pvp);
    field!(p, "getTagPrefix", "setTagPrefix", text_arg, player_fields.tag_prefix);
    field!(p, "getAutoDrink", "setAutoDrink", bool_arg, player_fields.auto_drink);
    field!(p, "getMaxWeightDelta", "setMaxWeightDelta", float_arg, max_weight_delta);
    field!(p, "getMoveSpeed", "setMoveSpeed", float_arg, move_speed);
    field!(p, "getCombatSpeed", "setCombatSpeed", float_arg, vars.combat_speed);
    field!(p, "getTicksSinceSeenZombie", "setTicksSinceSeenZombie", int_arg, player.ticks_since_seen_zombie);
    field!(p, "getTimeSinceLastStab", "setTimeSinceLastStab", float_arg, player.time_since_last_stab);
    field!(p, "isInitiateAttack", "setInitiateAttack", bool_arg, vars.initiate_attack);
    field!(p, "isAttackStarted", "setAttackStarted", bool_arg, vars.attack_started);
    field!(p, "isAttackFromBehind", "setAttackFromBehind", bool_arg, vars.attack_from_behind);
    field!(p, "isPerformingAnAction", "setPerformingAnAction", bool_arg, vars.performing_an_action);
    field!(p, "isForceOverrideAnim", "setForceOverrideAnim", bool_arg, player.force_override_anim);
    field!(p, "isAuthorizedHandToHand", "setAuthorizedHandToHand", bool_arg, player.authorize_hand_to_hand);
    field!(
        p,
        "isAuthorizedHandToHandAction",
        "setAuthorizedHandToHandAction",
        bool_arg,
        player.authorize_hand_to_hand_action
    );
    set!(p, "setHasObstacleOnPath", bool_arg, |o, v| o.vars.has_obstacle_on_path = v);
    get!(p, "isIgnoreAutoVault", |o| o.vars.ignore_auto_vault);
    get!(p, "isBannedAttacking", |o| o.vars.banned_attacking);
    get!(p, "isMeleePressed", |o| o.vars.melee_pressed);
    get!(p, "isGrapplePressed", |o| o.vars.grapple_pressed);
    get!(p, "isTargetedByZombie", |o| o.player.targeted_by_zombie);
    get!(p, "isbSeenThisFrame", |o| o.player.seen_this_frame);
    get!(p, "isbCouldBeSeenThisFrame", |o| o.player.could_be_seen_this_frame);
    get!(p, "isSkeleton", |o| o.skeleton);
    get!(p, "getSleepingPillsTaken", |o| o.sleeping_pills_taken);
    p.method("setSleepingPillsTaken", |c| {
        let n = int_arg(c, 1);
        let chr = chr_of(c)?;
        let v = character_value(&chr);
        let chars = shared_characters();
        with_ctx(c, &v, |ctx| chr.borrow_mut().set_sleeping_pills_taken(&chars.borrow(), ctx, n))?;
        Ok(0)
    });
    p.method("resetSleepingPillsTaken", |c| {
        chr_of(c)?.borrow_mut().sleeping_pills_taken = 0;
        Ok(0)
    });
    p.method("hasAttachedAnimals", |c| {
        let v = !chr_of(c)?.borrow().player.attached_animals.is_empty();
        Ok(c.push(v))
    });
    p.method("getMoodleLevel", |c| {
        let (this, kind) = (c.arg(0), c.arg(1));
        let moodles = call(c.thread, &this, "getMoodles", &[])?;
        let v = call(c.thread, &moodles, "getMoodleLevel", &[kind])?;
        Ok(c.push(v))
    });
    // `setTagColor(ColorInfo)`.
    p.method("setTagColor", |c| {
        let color = c.arg(1);
        let mut at = |n: &str| -> LuaResult<f32> { Ok(call(c.thread, &color, n, &[])?.as_num().unwrap_or(1.0) as f32) };
        let rgb = [at("getR")?, at("getG")?, at("getB")?];
        chr_of(c)?.borrow_mut().player_fields.tag_color = rgb;
        Ok(0)
    });
    // `getTimeSurvived()`: years, months, days and hours, in words.
    p.method("getTimeSurvived", |c| {
        let hours = chr_of(c)?.borrow().hours_survived;
        Ok(c.push(time_survived(hours)))
    });
    for name in ["isOnlyPlayerAsleep"] {
        p.method(name, |c| {
            let v = crate::bind_players::num_players() == 1 && chr_of(c)?.borrow().is_asleep();
            Ok(c.push(v))
        });
    }
}

/// `IsoPlayer.getTimeSurvived()`.
fn time_survived(hours_survived: f64) -> String {
    let word = |key: &str| {
        crate::bind_text::with_translator_mut(|t| t.get_text(key, &[])).unwrap_or_else(|| key.to_string())
    };
    let hours = hours_survived as i32;
    let days = hours / 24;
    let (months, days_left) = (days / 30, days % 30);
    let (years, months) = (months / 12, months % 12);
    let mut parts = Vec::new();
    let mut add = |n: i32, one: &str, many: &str| {
        if n != 0 {
            parts.push(format!("{n} {}", word(if n == 1 { one } else { many })));
        }
    };
    add(years, "IGUI_Gametime_year", "IGUI_Gametime_years");
    add(months, "IGUI_Gametime_month", "IGUI_Gametime_months");
    add(days_left, "IGUI_Gametime_day", "IGUI_Gametime_days");
    add(hours % 24, "IGUI_Gametime_hour", "IGUI_Gametime_hours");
    if parts.is_empty() {
        let minutes = (hours_survived * 60.0) as i32;
        return format!("{minutes} {}", word("IGUI_Gametime_minutes"));
    }
    parts.join(", ")
}

#[cfg(test)]
#[path = "everyday_tests.rs"]
mod tests;
