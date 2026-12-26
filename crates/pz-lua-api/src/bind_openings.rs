//! Doors, windows, window frames, curtains and barricades as the menus and
//! the timed actions use them: open and lock them, hang and take down
//! sheets, nail planks and metal on them, tie sheet ropes to them.

use pz_characters::character::player::context::{have_this_key_id, DoorActor};
use pz_characters::character::state::{StateWorld, ThumpInfo, ThumpTarget};
use pz_kahlua::{LuaResult, NativeCall, Thread, Value};
use pz_pathfind::mover::ObjectRef;
use pz_world::objects::ObjectKind;
use pz_world::{IsoDirections, IsoObjectRef};
use pz_world_states::door::{door_state, edit_door};
use pz_world_states::openings::BarricadePiece;
use pz_world_states::{StatesWorldAdapter, Thumper};

use crate::bind_character_sim::{chr_from_value, LuaGameCharacterRef};
use crate::bind_climb::with_query_world;
use crate::bind_world_object::{borrowed, object_ref, object_value, unsupported, ISO_OBJECT};
use crate::expose::{bool_arg, expose_class, int_arg, str_arg, ClassBuilder};
use crate::world_actions::{act, thumper_of};

const DOOR: &str = "zombie.iso.objects.IsoDoor";
const WINDOW: &str = "zombie.iso.objects.IsoWindow";
const FRAME: &str = "zombie.iso.objects.IsoWindowFrame";
const THUMPABLE: &str = "zombie.iso.objects.IsoThumpable";
const CURTAIN: &str = "zombie.iso.objects.IsoCurtain";
const BARRICADE: &str = "zombie.iso.objects.IsoBarricade";

type Pos = (i32, i32, i32);

/// The receiver on the map; `None` when it is not on it.
fn target(c: &NativeCall<'_>) -> LuaResult<Option<ObjectRef>> {
    object_ref(&c.arg(0))
}

fn body(v: &Value) -> LuaResult<IsoObjectRef> {
    crate::bind_world_object::object_from_value(v)
        .map(|o| o.object.clone())
        .ok_or_else(|| crate::bind_java_util::class_cast(v, ISO_OBJECT))
}

/// A question about the receiver where it stands.
fn ask<T>(c: &NativeCall<'_>, f: impl FnOnce(&StatesWorldAdapter<'_>, ObjectRef) -> T) -> LuaResult<Option<T>> {
    let Some(r) = target(c)? else { return Ok(None) };
    with_query_world(|a| Ok(f(a, r))).map(Some)
}

fn push_object(c: &mut NativeCall<'_>, o: Option<IsoObjectRef>) -> LuaResult<usize> {
    let v = match &o {
        Some(o) => object_value(o)?,
        None => Value::Nil,
    };
    Ok(c.push(v))
}

/// The answer is another object of the map.
fn ask_object(
    c: &mut NativeCall<'_>,
    f: impl FnOnce(&StatesWorldAdapter<'_>, ObjectRef) -> Option<ObjectRef>,
) -> LuaResult<usize> {
    let o = ask(c, |a, r| f(a, r).and_then(|o| a.object_ref(o)))?.flatten();
    push_object(c, o)
}

fn push_square(c: &mut NativeCall<'_>, p: Option<Pos>) -> usize {
    c.push(p.map_or(Value::Nil, |(x, y, z)| crate::bind_world::square_value(x, y, z)))
}

fn thumper(c: &NativeCall<'_>, i: usize) -> LuaResult<Option<Thumper>> {
    chr_from_value(&c.arg(i)).as_ref().map(thumper_of).transpose()
}

/// The square a character stands on.
fn standing(actor: &LuaGameCharacterRef) -> LuaResult<Pos> {
    let a = actor.try_borrow().map_err(|_| borrowed("acting character"))?;
    Ok(a.path.current_square.unwrap_or((a.vars.x.floor() as i32, a.vars.y.floor() as i32, a.vars.z.floor() as i32)))
}

/// The receiver after `f` changed it on the map.
fn change<T>(
    c: &mut NativeCall<'_>,
    actor: Option<&LuaGameCharacterRef>,
    f: impl FnOnce(&mut StatesWorldAdapter<'_>, ObjectRef) -> T,
) -> LuaResult<Option<T>> {
    let Some(r) = target(c)? else { return Ok(None) };
    act(c.thread, actor, |a| f(a, r))
}

fn door_actor<T>(actor: &LuaGameCharacterRef, f: impl FnOnce(&DoorActor<'_>, i32) -> T) -> LuaResult<T> {
    let square = standing(actor)?;
    let (inventory, id) = {
        let a = actor.try_borrow().map_err(|_| borrowed("acting character"))?;
        (a.items.inventory.clone(), a.id)
    };
    let have_key = |key: i32| have_this_key_id(&inventory, key);
    Ok(f(&DoorActor { square, have_key: &have_key }, id))
}

/// `ToggleDoor(chr)`: with its lock, its sounds and its other halves.
fn toggle_door(c: &mut NativeCall<'_>) -> LuaResult<usize> {
    let Some(actor) = chr_from_value(&c.arg(1)) else {
        change(c, None, |a, r| a.toggle_door_silent(r))?;
        return Ok(0);
    };
    let Some(r) = target(c)? else { return Ok(0) };
    let done = door_actor(&actor, |d, id| act(c.thread, Some(&actor), |a| a.toggle_player_door(r, id, d)))??;
    if let Some(Err(e)) = done {
        return Err(crate::bind_world_object::host_error(e));
    }
    Ok(0)
}

fn thump_info(a: &StatesWorldAdapter<'_>, r: ObjectRef) -> Option<ThumpInfo> {
    StateWorld::<crate::bind_characters::LuaItem>::thump_info(a, ThumpTarget::Object(r), -1)
}

fn give(c: &mut NativeCall<'_>, actor: &LuaGameCharacterRef, item: &str, count: usize) -> LuaResult<()> {
    let inventory = actor.try_borrow().map_err(|_| borrowed("acting character"))?.items.inventory.clone();
    for _ in 0..count {
        crate::bind_item_container::add_item_type(c.thread, &inventory, item)?;
    }
    if count > 0 {
        crate::bind_character_sim::fire_container_update(c.thread);
    }
    Ok(())
}

fn take(actor: &LuaGameCharacterRef, item: &str, count: i32) -> LuaResult<()> {
    let inventory = actor.try_borrow().map_err(|_| borrowed("acting character"))?.items.inventory.clone();
    for _ in 0..count {
        if crate::bind_item_container::remove_one_of(&inventory, item, true).is_none() {
            break;
        }
    }
    Ok(())
}

/// What `IsoWindow`, `IsoWindowFrame`, `IsoThumpable` and `IsoDoor` share
/// (`BarricadeAble`).
fn register_barricadeable(b: &ClassBuilder) {
    b.method("getOppositeSquare", |c| {
        let p = ask(c, |a, r| a.opposite_square(r))?.flatten();
        Ok(push_square(c, p))
    });
    b.method("isBarricadeAllowed", |c| {
        let v = ask(c, |a, r| a.barricade_allowed(r))?.unwrap_or(false);
        Ok(c.push(v))
    });
    b.method("isBarricaded", |c| {
        let v = ask(c, |a, r| a.barricade_of(r, false).or_else(|| a.barricade_of(r, true)).is_some())?;
        Ok(c.push(v.unwrap_or(false)))
    });
    b.method("getBarricadeOnSameSquare", |c| ask_object(c, |a, r| a.barricade_of(r, false)));
    b.method("getBarricadeOnOppositeSquare", |c| ask_object(c, |a, r| a.barricade_of(r, true)));
    b.method("getBarricadeForCharacter", |c| {
        let chr = thumper(c, 1)?;
        ask_object(c, |a, r| a.barricade_of(r, chr.is_some_and(|t| a.is_beyond(r, (t.x, t.y)))))
    });
    b.method("getBarricadeOppositeCharacter", |c| {
        let chr = thumper(c, 1)?;
        ask_object(c, |a, r| a.barricade_of(r, !chr.is_some_and(|t| a.is_beyond(r, (t.x, t.y)))))
    });
    b.method("getIndoorSquare", |c| {
        let p = ask(c, |a, r| a.indoor_square(r))?;
        Ok(push_square(c, p))
    });
    b.method("getAddSheetSquare", |c| {
        let Some(actor) = chr_from_value(&c.arg(1)) else { return Ok(c.push(Value::Nil)) };
        let at = standing(&actor)?;
        let p = ask(c, |a, r| a.sheet_side(r, at))?.flatten();
        Ok(push_square(c, p))
    });
    for name in ["HasCurtains", "getCurtain"] {
        b.method(name, |c| ask_object(c, |a, r| a.curtains_of(r)));
    }
    b.method("canAddCurtain", |c| {
        let v = ask(c, |a, r| a.can_add_sheet(r))?.unwrap_or(false);
        Ok(c.push(v))
    });
    b.method("addSheet", |c| {
        // `addSheet(chr)`, or `addSheet(inside, chr)` of a door.
        let inside = match c.arg(1) {
            Value::Bool(inside) => Some(inside),
            _ => None,
        };
        let actor = chr_from_value(&c.arg(if inside.is_some() { 2 } else { 1 }));
        let at = match &actor {
            Some(actor) => Some(standing(actor)?),
            None => None,
        };
        let hung = change(c, actor.as_ref(), |a, r| {
            let own = (r.x, r.y, r.z);
            let side = match inside {
                Some(true) => own,
                Some(false) => a.opposite_square(r).unwrap_or(own),
                None => at.unwrap_or(own),
            };
            a.add_sheet(r, side)
        })?;
        if let (Some(true), Some(actor)) = (hung, &actor) {
            take(actor, "Sheet", 1)?;
            crate::bind_character_sim::fire_container_update(c.thread);
        }
        Ok(0)
    });
    b.method("removeSheet", remove_sheet);
    b.method("getFacingPosition", facing_position);
    b.method("getThumpCondition", |c| {
        let v = ask(c, |a, r| a.thump_condition(r))?.unwrap_or(1.0);
        Ok(c.push(f64::from(v)))
    });
    b.method("getThumpableFor", |c| {
        let chr = thumper(c, 1)?;
        ask_object(c, |a, r| a.thumpable_for(r, chr.as_ref()))
    });
}

fn remove_sheet(c: &mut NativeCall<'_>) -> LuaResult<usize> {
    let actor = chr_from_value(&c.arg(1));
    let off = change(c, actor.as_ref(), |a, r| a.remove_sheet(r))?;
    if let (Some(true), Some(actor)) = (off, &actor) {
        give(c, actor, "Base.Sheet", 1)?;
    }
    Ok(0)
}

/// `getFacingPosition(pos)`: writes it into the `Vector2`.
fn facing_position(c: &mut NativeCall<'_>) -> LuaResult<usize> {
    let at = ask(c, |a, r| thump_info(a, r).map(|i| i.facing_position))?.flatten();
    let out = c.arg(1);
    if let (Some((x, y)), Value::Object(o)) = (at, &out) {
        if let Some(v) = o.as_any().downcast_ref::<crate::bind_misc_classes::Vector2>() {
            v.x.set(x);
            v.y.set(y);
        }
    }
    Ok(c.push(out))
}

/// `canAddSheetRope`, `countAddSheetRope`, `haveSheetRope`, `addSheetRope`
/// and `removeSheetRope` of a window, a frame or a thumpable window.
fn register_ropes(b: &ClassBuilder) {
    b.method("canAddSheetRope", |c| {
        let v = ask(c, |a, r| a.can_add_sheet_rope(r))?.unwrap_or(false);
        Ok(c.push(v))
    });
    b.method("countAddSheetRope", |c| {
        let v = ask(c, |a, r| a.count_add_sheet_rope(r))?.unwrap_or(0);
        Ok(c.push(v))
    });
    b.method("haveSheetRope", |c| {
        let v = ask(c, |a, r| a.have_sheet_rope(r))?.unwrap_or(false);
        Ok(c.push(v))
    });
    b.method("addSheetRope", |c| {
        let actor = chr_from_value(&c.arg(1));
        let ty = str_arg(c, 2).unwrap_or_else(|| "Sheet".into());
        let used = change(c, actor.as_ref(), |a, r| a.add_sheet_rope(r, &ty))?.unwrap_or(0);
        if let Some(actor) = actor.as_ref().filter(|_| used > 0) {
            take(actor, &ty, used)?;
            take(actor, "Nails", 1)?;
            crate::bind_character_sim::fire_container_update(c.thread);
        }
        Ok(c.push(used > 0))
    });
    b.method("removeSheetRope", |c| {
        let actor = chr_from_value(&c.arg(1));
        let pieces = change(c, actor.as_ref(), |a, r| a.remove_sheet_rope(r))?.unwrap_or_default();
        if let Some(actor) = &actor {
            for piece in &pieces {
                give(c, actor, piece, 1)?;
            }
        }
        Ok(c.push(!pieces.is_empty()))
    });
}

/// The state of a door or a built door.
fn door_field(c: &NativeCall<'_>, f: impl FnOnce(&pz_world_states::door::DoorState) -> bool) -> LuaResult<bool> {
    let o = body(&c.arg(0))?;
    let o = o.try_borrow().map_err(|_| borrowed("door"))?;
    Ok(door_state(&o).is_some_and(|d| f(&d)))
}

/// What `IsoDoor` and the door `IsoThumpable` share.
fn register_doors(b: &ClassBuilder) {
    b.method("ToggleDoor", toggle_door);
    b.method("ToggleDoorActual", toggle_door);
    b.method("ToggleDoorSilent", |c| {
        change(c, None, |a, r| a.toggle_door_silent(r))?;
        Ok(0)
    });
    for name in ["IsOpen", "isOpen"] {
        b.method(name, |c| Ok(c.push(door_field(c, |d| d.open)?)));
    }
    b.method("isNorth", |c| Ok(c.push(door_field(c, |d| d.north)?)));
    b.method("isLocked", |c| Ok(c.push(door_field(c, |d| d.locked)?)));
    b.method("isLockedByKey", |c| Ok(c.push(door_field(c, |d| d.locked_by_key)?)));
    for name in ["setLocked", "setIsLocked"] {
        b.method(name, |c| {
            let lock = bool_arg(c, 1);
            edit(c, |_, locked, _| *locked = lock)
        });
    }
    b.method("setOpen", |c| {
        let v = bool_arg(c, 1);
        edit(c, |open, _, _| *open = v)
    });
    b.method("setLockedByKey", |c| {
        let lock = bool_arg(c, 1);
        if change(c, None, |a, r| a.set_door_locked_by_key(r, lock))?.is_none() {
            return edit(c, |_, locked, by_key| (*locked, *by_key) = (lock, lock));
        }
        Ok(0)
    });
    b.method("isObstructed", |c| {
        let v = ask(c, |a, r| a.door_obstructed(r))?.unwrap_or(false);
        Ok(c.push(v))
    });
    b.method("checkKeyId", |c| {
        let key = match change(c, None, |a, r| a.store_door_key_id(r))? {
            Some(key) => key,
            None => body(&c.arg(0))?.try_borrow().map_err(|_| borrowed("door"))?.key_id,
        };
        Ok(c.push(key))
    });
    b.method("isExteriorDoor", |c| {
        let v = ask(c, |a, r| a.is_exterior_door(r))?.unwrap_or(false);
        Ok(c.push(v))
    });
    b.method("isExterior", |c| {
        let v = ask(c, |a, r| a.is_exterior_door(r))?.unwrap_or(false);
        Ok(c.push(v))
    });
    b.method("getOtherSideOfDoor", |c| {
        let Some(actor) = chr_from_value(&c.arg(1)) else { return Ok(c.push(Value::Nil)) };
        let at = standing(&actor)?;
        let p = ask(c, |a, r| a.other_side_of_door(r, at))?.flatten();
        Ok(push_square(c, p))
    });
    b.method("isAdjacentToSquare", adjacent_to_square);
    b.method("getSpriteEdge", |c| {
        let ignore = bool_arg(c, 1);
        let d = ask(c, |a, r| a.door_edge(r, ignore))?.flatten();
        Ok(c.push(direction(d)))
    });
    b.method("getSoundPrefix", |c| {
        let v = ask(c, |a, r| a.object_ref(r).map(|o| a.sound_prefix(&o.borrow())))?.flatten();
        Ok(c.push(Value::str(&v.unwrap_or_else(|| "WoodDoor".into()))))
    });
    b.method("getThumpSound", |c| {
        let v = ask(c, |a, r| thump_info(a, r).map(|i| i.thump_sound))?.flatten();
        Ok(c.push(Value::str(&v.unwrap_or_else(|| "ZombieThumpGeneric".into()))))
    });
    b.method("destroy", |c| {
        let actor = chr_from_value(&c.arg(1));
        change(c, actor.as_ref(), |a, r| a.destroy_from_outside(r))?;
        Ok(0)
    });
    b.method("couldBeOpen", |c| {
        let v = ask(c, |a, r| !a.door_obstructed(r))?.unwrap_or(false);
        Ok(c.push(v && !door_field(c, |d| d.locked)?))
    });
    b.method("getRenderEffectMaster", |c| Ok(c.push(c.arg(0))));
}

fn edit(c: &NativeCall<'_>, f: impl FnOnce(&mut bool, &mut bool, &mut bool)) -> LuaResult<usize> {
    let o = body(&c.arg(0))?;
    edit_door(&mut *o.try_borrow_mut().map_err(|_| borrowed("door"))?, f);
    Ok(0)
}

fn direction(d: Option<IsoDirections>) -> Value {
    d.map_or(Value::Nil, |d| crate::expose::enum_value(crate::bind_iso_enums::ISO_DIRECTIONS, &format!("{d:?}")))
}

/// `isAdjacentToSquare(square)`: one of the two sides of the edge.
fn adjacent_to_square(c: &mut NativeCall<'_>) -> LuaResult<usize> {
    let at = crate::bind_world::square_coords(&c.arg(1));
    let v = ask(c, |a, r| at.is_some_and(|p| p == (r.x, r.y, r.z) || a.opposite_square(r) == Some(p)))?;
    Ok(c.push(v.unwrap_or(false)))
}

fn register_iso_door(b: &ClassBuilder) {
    fn door<T>(c: &NativeCall<'_>, f: impl FnOnce(&mut pz_world::objects::IsoDoor) -> T) -> LuaResult<T> {
        let o = body(&c.arg(0))?;
        let mut o = o.try_borrow_mut().map_err(|_| borrowed("IsoDoor body"))?;
        match &mut o.kind {
            ObjectKind::Door(d) => Ok(f(d)),
            _ => Err(unsupported("IsoDoor method on another object kind")),
        }
    }
    b.method("getHealth", |c| Ok(c.push(door(c, |d| d.health)?)));
    b.method("getMaxHealth", |c| Ok(c.push(door(c, |d| d.max_health)?)));
    b.method("setHealth", |c| {
        let v = int_arg(c, 1);
        door(c, |d| d.health = v)?;
        Ok(0)
    });
    b.method("isDestroyed", |c| {
        let gone = target(c)?.is_none();
        Ok(c.push(gone || door(c, |d| d.health <= 0)?))
    });
    b.method("isHoppable", |c| Ok(c.push(false)));
    b.method("getObjectName", |c| Ok(c.push("Door")));
    b.method("isCurtainOpen", |c| Ok(c.push(door(c, |d| d.has_curtain && d.curtain_open)?)));
    for name in ["setCurtainOpen", "transmitSetCurtainOpen"] {
        b.method(name, |c| {
            let open = bool_arg(c, 1);
            if door(c, |d| d.has_curtain && d.curtain_open != open)? {
                change(c, None, |a, r| a.toggle_curtain(r, None))?;
            }
            Ok(0)
        });
    }
    b.method("toggleCurtain", |c| {
        let was = door(c, |d| d.has_curtain.then_some(d.curtain_open))?;
        change(c, None, |a, r| a.toggle_curtain(r, None))?;
        if let (Some(open), Some(r)) = (was, target(c)?) {
            let name = if open { "CurtainShortClose" } else { "CurtainShortOpen" };
            crate::bind_audio::sound_system().borrow_mut().play_world_clip(
                name,
                [r.x as f32 + 0.5, r.y as f32 + 0.5, r.z as f32],
                true,
            );
        }
        Ok(0)
    });
    b.method("getSheetSquare", |c| {
        let inside = door(c, |d| d.has_curtain.then_some(d.curtain_inside))?;
        let p = ask(c, |a, r| match inside {
            Some(true) => Some((r.x, r.y, r.z)),
            Some(false) => a.opposite_square(r),
            None => None,
        })?;
        Ok(push_square(c, p.flatten()))
    });
    b.method("isFacingSheet", |c| {
        let Some(actor) = chr_from_value(&c.arg(1)) else { return Ok(c.push(false)) };
        let (at, dir) = {
            let a = actor.try_borrow().map_err(|_| borrowed("acting character"))?;
            (a.path.current_square, a.vars.dir)
        };
        let v = ask(c, |a, r| a.is_facing_sheet(r, at, dir))?.unwrap_or(false);
        Ok(c.push(v))
    });
    // The key a player left in the lock goes with the door.
    b.method("haveKey", |c| Ok(c.push(false)));
    b.method("setHaveKey", |_| Ok(0));

    for (name, index) in [("getDoubleDoorIndex", true), ("getGarageDoorIndex", false)] {
        b.static_fn(name, move |c| {
            let r = object_ref(&c.arg(0))?;
            let v = match r {
                Some(r) => with_query_world(|a| Ok(if index { a.double_door_index(r) } else { a.garage_door_index(r) }))?,
                None => -1,
            };
            Ok(c.push(v))
        });
    }
    b.static_fn("getDoubleDoorPartnerIndex", |c| {
        let v = match int_arg(c, 0) {
            1 => 2,
            2 => 1,
            3 => 4,
            4 => 3,
            _ => -1,
        };
        Ok(c.push(v))
    });
    b.static_fn("getDoubleDoorObject", |c| {
        let index = int_arg(c, 1);
        static_object(c, |a, r| a.double_door_object(r, index))
    });
    b.static_fn("getGarageDoorNext", |c| static_object(c, |a, r| a.garage_neighbour(r, true)));
    b.static_fn("getGarageDoorPrev", |c| static_object(c, |a, r| a.garage_neighbour(r, false)));
    b.static_fn("getGarageDoorFirst", |c| {
        static_object(c, |a, r| (a.garage_door_index(r) > 0).then(|| a.door_parts(r).first().copied()).flatten())
    });
    for name in ["destroyDoubleDoor", "destroyGarageDoor"] {
        b.static_fn(name, move |c| {
            let Some(r) = object_ref(&c.arg(0))? else { return Ok(c.push(false)) };
            let double = name == "destroyDoubleDoor";
            let part = with_query_world(|a| Ok(if double { a.double_door_index(r) } else { a.garage_door_index(r) } > 0))?;
            if part {
                act(c.thread, None, |a| a.destroy_from_outside(r))?;
            }
            Ok(c.push(part))
        });
    }
}

/// A static function of `IsoDoor` that finds another part of a door.
fn static_object(
    c: &mut NativeCall<'_>,
    f: impl FnOnce(&StatesWorldAdapter<'_>, ObjectRef) -> Option<ObjectRef>,
) -> LuaResult<usize> {
    let o = match object_ref(&c.arg(0))? {
        Some(r) => with_query_world(|a| Ok(f(a, r).and_then(|o| a.object_ref(o))))?,
        None => None,
    };
    push_object(c, o)
}

fn register_iso_window(b: &ClassBuilder) {
    fn pane<T>(c: &NativeCall<'_>, f: impl FnOnce(&mut pz_world::objects::IsoWindow) -> T) -> LuaResult<T> {
        let o = body(&c.arg(0))?;
        let mut o = o.try_borrow_mut().map_err(|_| borrowed("IsoWindow body"))?;
        match &mut o.kind {
            ObjectKind::Window(w) => Ok(f(w)),
            _ => Err(unsupported("IsoWindow method on another object kind")),
        }
    }
    b.method("getHealth", |c| Ok(c.push(pane(c, |w| w.health)?)));
    b.method("setHealth", |c| {
        let v = int_arg(c, 1);
        pane(c, |w| w.health = v)?;
        Ok(0)
    });
    b.method("isInvincible", |c| {
        let north = pane(c, |w| w.north)?;
        let v = ask(c, |a, r| {
            a.find(r).is_some_and(|(sq, o)| a.window_invincible(&sq.borrow(), &o.borrow(), north))
        })?;
        Ok(c.push(v.unwrap_or(false)))
    });
    b.method("smashWindow", |c| {
        let alarm = c.nargs() < 3 || bool_arg(c, 2);
        change(c, None, |a, r| a.smash_window(r, alarm))?;
        Ok(0)
    });
    b.method("setSmashed", |c| {
        if bool_arg(c, 1) {
            change(c, None, |a, r| a.smash_window(r, false))?;
        } else {
            pane(c, |w| w.destroyed = false)?;
        }
        Ok(0)
    });
    b.method("addBrokenGlass", |c| {
        // On the side away from who broke it, or the side named.
        let chr = thumper(c, 1)?;
        let across = bool_arg(c, 1);
        change(c, None, |a, r| {
            let across = match chr {
                Some(t) => !a.is_beyond(r, (t.x, t.y)),
                None => across,
            };
            let at = if across { a.opposite_square(r) } else { Some((r.x, r.y, r.z)) };
            if let Some(at) = at {
                a.square_add_broken_glass(at);
            }
        })?;
        Ok(0)
    });
    b.method("openCloseCurtain", |c| {
        let actor = chr_from_value(&c.arg(1));
        let id = actor.as_ref().and_then(|a| a.try_borrow().ok().map(|a| a.id));
        change(c, actor.as_ref(), |a, r| a.toggle_curtain(r, id))?;
        Ok(0)
    });
    b.method("isExterior", |c| {
        let v = ask(c, |a, r| {
            let inside = |p: Option<Pos>| {
                p.and_then(|(x, y, z)| a.cell.get_grid_square(x, y, z)).is_some_and(|s| s.borrow().room_id != -1)
            };
            inside(Some((r.x, r.y, r.z))) != inside(a.opposite_square(r))
        })?;
        Ok(c.push(v.unwrap_or(false)))
    });
    b.method("canOpen", |c| {
        let v = pane(c, |w| !w.perma_locked && !w.destroyed && w.open_sprite.is_some())?;
        Ok(c.push(v))
    });
    b.method("isBlocked", |c| {
        let v = ask(c, |a, r| a.barricade_of(r, false).or_else(|| a.barricade_of(r, true)).is_some())?;
        Ok(c.push(v.unwrap_or(false)))
    });
    b.method("getObjectName", |c| Ok(c.push("Window")));
    b.method("isAdjacentToSquare", adjacent_to_square);
}

fn register_frame(b: &ClassBuilder) {
    b.method("isNorth", |c| {
        let v = ask(c, |a, r| a.opening_north(r))?.flatten().unwrap_or(false);
        Ok(c.push(v))
    });
    b.method("getObjectName", |c| Ok(c.push("WindowFrame")));
    fn window(a: &StatesWorldAdapter<'_>, r: ObjectRef) -> Option<ObjectRef> {
        let north = a.opening_north(r)?;
        let sq = a.cell.get_grid_square(r.x, r.y, r.z)?;
        let sq = sq.borrow();
        let id = sq.get_window_facing(pz_world::square::EdgeFacing::of_north(north)).map(|w| w.borrow().id)?;
        Some(ObjectRef { id, ..r })
    }
    b.method("getWindow", |c| ask_object(c, window));
    b.method("hasWindow", |c| {
        let v = ask(c, |a, r| window(a, r).is_some())?.unwrap_or(false);
        Ok(c.push(v))
    });
}

fn register_curtain(b: &ClassBuilder) {
    fn curtain<T>(c: &NativeCall<'_>, f: impl FnOnce(&pz_world::objects::IsoCurtain) -> T) -> LuaResult<T> {
        let o = body(&c.arg(0))?;
        let o = o.try_borrow().map_err(|_| borrowed("IsoCurtain body"))?;
        match &o.kind {
            ObjectKind::Curtain(d) => Ok(f(d)),
            _ => Err(unsupported("IsoCurtain method on another object kind")),
        }
    }
    for name in ["IsOpen", "isCurtainOpen", "isOpen"] {
        b.method(name, |c| Ok(c.push(curtain(c, |d| d.open)?)));
    }
    for name in ["isNorth", "getNorth"] {
        b.method(name, |c| Ok(c.push(curtain(c, |d| d.north)?)));
    }
    b.method("ToggleDoor", |c| {
        let actor = chr_from_value(&c.arg(1));
        let id = actor.as_ref().and_then(|a| a.try_borrow().ok().map(|a| a.id));
        change(c, actor.as_ref(), |a, r| a.toggle_curtain(r, id))?;
        Ok(0)
    });
    b.method("ToggleDoorSilent", |c| {
        change(c, None, |a, r| a.toggle_curtain(r, None))?;
        Ok(0)
    });
    b.method("removeSheet", remove_sheet);
    b.method("getObjectAttachedTo", |c| ask_object(c, |a, r| a.curtain_target(r)));
    b.method("canInteractWith", |c| {
        let Some(actor) = chr_from_value(&c.arg(1)) else { return Ok(c.push(false)) };
        let at = standing(&actor)?;
        let v = ask(c, |a, r| a.can_reach_curtain(r, at))?.unwrap_or(false);
        Ok(c.push(v))
    });
    b.method("getSoundPrefix", |c| {
        let v = ask(c, |a, r| a.curtain_sound_prefix(r))?.unwrap_or_else(|| "CurtainShort".into());
        Ok(c.push(Value::str(&v)))
    });
    b.method("getOppositeSquare", |c| {
        let p = ask(c, |a, r| a.curtain_far_side(r))?.flatten();
        Ok(push_square(c, p))
    });
    b.method("isAdjacentToSquare", |c| {
        let at = crate::bind_world::square_coords(&c.arg(1));
        let v = ask(c, |a, r| at.is_some_and(|p| p == (r.x, r.y, r.z) || a.curtain_far_side(r) == Some(p)))?;
        Ok(c.push(v.unwrap_or(false)))
    });
    b.method("getFacingPosition", facing_position);
    b.method("getObjectName", |c| Ok(c.push("Curtain")));
}

fn register_barricade(b: &ClassBuilder) {
    b.static_fn("AddBarricadeToObject", |c| {
        let Some(r) = object_ref(&c.arg(0))? else { return Ok(c.push(Value::Nil)) };
        let chr = thumper(c, 1)?;
        let across = bool_arg(c, 1);
        let o = act(c.thread, None, |a| {
            let across = chr.map_or(across, |t| a.is_beyond(r, (t.x, t.y)));
            a.add_barricade(r, across).and_then(|b| a.object_ref(b))
        })?
        .flatten();
        push_object(c, o)
    });
    b.static_fn("GetBarricadeOnSquare", |c| {
        let at = crate::bind_world::square_coords(&c.arg(0));
        let dir = crate::bind_character_sim::control::direction_arg(c, 1).ok();
        let o = match at.zip(dir) {
            Some((at, dir)) => with_query_world(|a| Ok(a.barricade_at(at, dir).and_then(|b| a.object_ref(b))))?,
            None => None,
        };
        push_object(c, o)
    });
    for (name, opposite) in [("GetBarricadeForCharacter", false), ("GetBarricadeOppositeCharacter", true)] {
        b.static_fn(name, move |c| {
            let chr = thumper(c, 1)?;
            static_object(c, |a, r| {
                let beyond = chr.is_some_and(|t| a.is_beyond(r, (t.x, t.y)));
                a.barricade_of(r, beyond != opposite)
            })
        });
    }
    b.method("getBarricadedObject", |c| ask_object(c, |a, r| a.barricaded_object(r)));
    b.method("getFacingPosition", facing_position);
    b.method("getThumpCondition", |c| {
        let v = ask(c, |a, r| a.thump_condition(r))?.unwrap_or(1.0);
        Ok(c.push(f64::from(v)))
    });
    b.method("Damage", |c| {
        let amount = crate::expose::num_arg(c, 1) as f32;
        change(c, None, |a, r| a.barricade_damage(r, amount))?;
        Ok(0)
    });
    for (name, piece) in [
        ("addPlank", BarricadePiece::Plank),
        ("addMetal", BarricadePiece::MetalSheet),
        ("addMetalBar", BarricadePiece::MetalBar),
    ] {
        b.method(name, move |c| {
            let actor = chr_from_value(&c.arg(1));
            let mut share = 1.0;
            if !c.arg(2).is_nil() {
                let item = crate::bind_world_object::item_argument(&c.arg(2))?;
                let item = item.try_borrow().map_err(|_| borrowed("barricade piece"))?;
                let max = item.condition_max;
                if max > 0 {
                    share = item.condition as f32 / max as f32;
                }
            }
            if let Some(actor) = &actor {
                let characters = crate::bind_characters::shared_characters();
                let perk = if piece == BarricadePiece::Plank { "Woodwork" } else { "MetalWelding" };
                let actor = actor.try_borrow().map_err(|_| borrowed("acting character"))?;
                share *= actor.barricade_strength_mod(&characters.borrow(), perk);
            }
            change(c, actor.as_ref(), |a, r| a.barricade_add(r, piece, share))?;
            Ok(0)
        });
    }
    for (name, piece, item) in [
        ("removePlank", BarricadePiece::Plank, "Base.Plank"),
        ("removeMetal", BarricadePiece::MetalSheet, "Base.SheetMetal"),
        ("removeMetalBar", BarricadePiece::MetalBar, "Base.MetalBar"),
    ] {
        b.method(name, move |c| {
            let actor = chr_from_value(&c.arg(1));
            let Some(left) = change(c, actor.as_ref(), |a, r| a.barricade_remove(r, piece))?.flatten() else {
                return Ok(c.push(Value::Nil));
            };
            let Some(new) = crate::bind_items::try_create_item(item, 1.0)? else { return Ok(c.push(Value::Nil)) };
            crate::bind_items::initialise_item(c.thread, &new);
            {
                let mut i = new.borrow_mut();
                let max = i.condition_max;
                if max > 0 {
                    i.condition = ((left * max as f32) as i32).clamp(1, max);
                }
            }
            Ok(c.push(crate::bind_items::item_value(&new)))
        });
    }
}

pub(crate) fn register(thread: &mut Thread) {
    let door = expose_class(thread, DOOR, Some(ISO_OBJECT));
    register_barricadeable(&door);
    register_doors(&door);
    register_iso_door(&door);
    let thumpable = expose_class(thread, THUMPABLE, Some(ISO_OBJECT));
    register_barricadeable(&thumpable);
    register_doors(&thumpable);
    register_ropes(&thumpable);
    let window = expose_class(thread, WINDOW, Some(ISO_OBJECT));
    register_barricadeable(&window);
    register_ropes(&window);
    register_iso_window(&window);
    let frame = expose_class(thread, FRAME, Some(ISO_OBJECT));
    register_barricadeable(&frame);
    register_ropes(&frame);
    register_frame(&frame);
    let curtain = expose_class(thread, CURTAIN, Some(ISO_OBJECT));
    register_curtain(&curtain);
    let barricade = expose_class(thread, BARRICADE, Some(ISO_OBJECT));
    register_barricade(&barricade);
}

#[cfg(test)]
mod tests;
