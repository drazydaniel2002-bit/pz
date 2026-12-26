//! What Lua makes an animal do, or does to it: milk, shear, pet, feed,
//! lure, breed, move, make a sound, enter and leave the world.
//!
//! What only touches the animal happens at once. What needs the whole
//! world (walking somewhere, fleeing) is told to it
//! ([`LiveAnimals::tell`](crate::live_animals::LiveAnimals::tell)) and
//! done when it next updates, a frame later at most.

use pz_characters::character::state::StateCx;
use pz_characters::pz_animals::{character_ref, AnimalStat, Male};

use super::ask::{ask, food_of, takes_from_hand, with_live};
use super::*;
use crate::bind_characters::LuaItem;
use crate::expose::ClassBuilder;
use crate::live_animals::{self, settle, view};

/// `|animal, cx|` on the animal when it next updates.
pub(super) fn tell(
    animal: &LuaGameCharacterRef,
    order: impl FnOnce(&mut LuaGameCharacter, &mut StateCx<'_, LuaItem>) + 'static,
) -> LuaResult<()> {
    let id = animal.try_borrow().map_err(|_| busy())?.id;
    // One that is not in the world never updates.
    if let Some(live) = live_animals::current().filter(|l| l.by_id(id).is_some()) {
        live.tell(id, order);
    }
    Ok(())
}

fn husbandry(thread: &mut Thread, chr: &Value) -> LuaResult<i32> {
    crate::item_tooltip::chr::perk_level(thread, chr, "Husbandry")
}

/// `chr.getXp().AddXP(Perks.Husbandry, amount)`.
fn learn(thread: &mut Thread, chr: &Value, amount: i32) -> LuaResult<()> {
    let perk = crate::item_tooltip::chr::static_field(thread, "Perks", "Husbandry");
    let xp = method(thread, chr, "getXp", &[])?;
    method(thread, &xp, "AddXP", &[perk, Value::from(amount)])?;
    Ok(())
}

/// The breed's sound `id` (`idle`, `stressed`, `death`…) from where the
/// animal is.
fn breed_sound(animal: &LuaGameCharacterRef, id: &str) -> LuaResult<()> {
    let (name, at) = {
        let a = animal.try_borrow().map_err(|_| busy())?;
        let name = a
            .animal_fields()
            .and_then(|f| f.animal.breed()?.sound(id)?.sound_name.clone());
        (name, [a.vars.x, a.vars.y, a.vars.z])
    };
    if let Some(name) = name {
        crate::bind_audio::sound_system().borrow_mut().play_world_clip(&name, at, true);
    }
    Ok(())
}

/// What the animal gives when it is milked once: how much our own measure,
/// a fifth of a litre and a little more for who knows how.
const MILK_AT_ONCE: f32 = 0.2;

/// `milkAnimal(chr, bucket)`: the vessel, with what came out.
fn milk(c: &mut NativeCall<'_>) -> LuaResult<usize> {
    let (animal, chr, bucket) = (animal_of(c)?, c.arg(1), c.arg(2));
    if bucket.is_nil() {
        return Ok(c.push(Value::Nil));
    }
    let fluid = method(c.thread, &bucket, "getFluidContainer", &[])?;
    let room = method(c.thread, &fluid, "getFreeCapacity", &[])?.as_num().unwrap_or(0.0) as f32;
    let level = husbandry(c.thread, &chr)?;
    let given = ask(&animal, |a, _, cx, d| {
        let kind = a.breed().and_then(|b| b.milk_type.clone())?;
        if !d.can_be_milked || !a.data.can_have_milk {
            return None;
        }
        let amount = (MILK_AT_ONCE * (1.0 + level as f32 * 0.05)).min(a.data.milk_qty).min(room);
        (amount > 0.0).then(|| {
            let left = a.data.milk_qty - amount;
            a.data_set_milk_quantity(left, cx, &mut GameDraws);
            (kind, amount)
        })
    })?
    .flatten();
    if let Some((kind, amount)) = given {
        method(c.thread, &fluid, "addFluid", &[Value::str(&kind), amount.lua()])?;
    }
    Ok(c.push(bucket))
}

/// `shearAnimal(chr, shears)`: whether there was wool to cut. Each call
/// cuts one unit, which is one item of the breed's wool.
fn shear(c: &mut NativeCall<'_>) -> LuaResult<usize> {
    let animal = animal_of(c)?;
    let cut = ask(&animal, |a, me, cx, _| {
        let kind = a.breed().and_then(|b| b.wool_type.clone())?;
        let left = a.data.wool_qty - 1.0;
        (left >= 0.0).then(|| {
            a.data_set_wool_quantity(left, true, me, cx);
            kind
        })
    })?
    .flatten();
    let Some(kind) = cut else { return Ok(c.push(false)) };
    if let Some(wool) = crate::bind_items::try_create_item(&kind, 1.0)? {
        crate::bind_items::initialise_item(c.thread, &wool);
        match other(c, 1) {
            Some(chr) => {
                let bag = chr.try_borrow().map_err(|_| busy())?.items.inventory.clone();
                crate::bind_item_container::add_item(c.thread, &bag, Some(wool))?;
            }
            None => {
                if let Some(square) = square_of(&animal)? {
                    crate::world_actions::place(square, &wool, 0.5, 0.5, 0.0)?;
                }
            }
        }
    }
    Ok(c.push(true))
}

/// `petAnimal(chr)`.
fn pet(c: &mut NativeCall<'_>) -> LuaResult<usize> {
    let (animal, chr) = (animal_of(c)?, c.arg(1));
    let id = player_online_id(&chr);
    let level = husbandry(c.thread, &chr)?;
    let liked = ask(&animal, |a, _, _, _| {
        let ready = a.pet_timer_done();
        a.pet_animal(id, level, false, &mut GameDraws);
        ready
    })?;
    breed_sound(&animal, "petting")?;
    if liked == Some(true) {
        learn(c.thread, &chr, 5 + pz_core::random::next(5))?;
    }
    Ok(0)
}

/// The animal eats `item` out of the hand of `chr`.
fn eat_from_hand(c: &mut NativeCall<'_>) -> LuaResult<usize> {
    let animal = animal_of(c)?;
    let (chr, item) = (c.arg(1), crate::bind_items::item_arg_value(&c.arg(2)));
    let (Some(live), Some(item)) = (live_animals::current(), item) else { return Ok(0) };
    let id = player_online_id(&chr);
    let level = husbandry(c.thread, &chr)?;
    let handle = live.item_handle(&item);
    with_animal(&live, &animal, |a, me, env| {
        // Food from a hand is trust: what it is worth is our own measure.
        a.add_acceptance(id, 0, 5.0 + level as f32 * 0.5, env.rand);
        a.change_stress(-10.0);
        a.data_eat_item(handle, false, me, env)
    })?
    .transpose()
    .map_err(java)?;
    let mut a = animal.try_borrow_mut().map_err(|_| busy())?;
    a.set_var_str("idleAction", "eat");
    Ok(0)
}

/// `tryLure(chr, item)`: it comes if it eats that and trusts or needs
/// enough.
pub(super) fn try_lure(
    animal: &LuaGameCharacterRef,
    chr: &LuaGameCharacterRef,
    item: Option<&pz_inventory::shared::ItemRef>,
) -> LuaResult<bool> {
    let (who, trust_of) = {
        let p = chr.try_borrow().map_err(|_| busy())?;
        (p.id, p.player.online_id)
    };
    let willing = ask(animal, |a, me, _, d| {
        let tasty = item.is_none_or(|i| i.try_borrow().is_ok_and(|i| takes_from_hand(d, &i)));
        if !d.can_be_feed_by_hand || !tasty || a.is_wild() || a.stress_level > 70.0 {
            return false;
        }
        // Out of a hundred: how much it trusts and how hungry it is. Our
        // own measure.
        let will = a.acceptance_level(trust_of, &mut GameDraws) + pz_characters::pz_animals::AnimalCharacter::stat(me, AnimalStat::Hunger) * 100.0 - a.stress_level / 2.0;
        will > pz_core::random::next(60) as f32
    })?;
    if willing != Some(true) {
        return Ok(false);
    }
    let mut a = animal.try_borrow_mut().map_err(|_| busy())?;
    if let Some(f) = a.animal_fields_mut() {
        f.lured_by = Some(who);
        f.walk_to_char_luring = false;
        f.lured_start_timer = (10 + pz_core::random::next(50)) as f32;
    }
    Ok(true)
}

/// Where the animal goes when it is let go.
fn square_of(animal: &LuaGameCharacterRef) -> LuaResult<Option<(i32, i32, i32)>> {
    let a = animal.try_borrow().map_err(|_| busy())?;
    Ok(Some((a.vars.x.floor() as i32, a.vars.y.floor() as i32, a.vars.z.floor() as i32)))
}

fn put_in_world(animal: &LuaGameCharacterRef) -> LuaResult<()> {
    if let Some(live) = live_animals::current() {
        settle::come_to_life(&live, animal)?;
    }
    if let Some(f) = animal.try_borrow_mut().map_err(|_| busy())?.animal_fields_mut() {
        f.exists_in_world = true;
    }
    Ok(())
}

fn take_from_world(animal: &LuaGameCharacterRef) -> LuaResult<()> {
    let id = animal.try_borrow().map_err(|_| busy())?.id;
    if let Some(live) = live_animals::current() {
        live.leaves(id);
    }
    if let Some(f) = animal.try_borrow_mut().map_err(|_| busy())?.animal_fields_mut() {
        f.exists_in_world = false;
    }
    Ok(())
}

/// `copyFrom(animal)`.
fn copy(from: &LuaGameCharacterRef, to: &LuaGameCharacterRef) -> LuaResult<()> {
    if Rc::ptr_eq(from, to) {
        return Ok(());
    }
    let from = from.try_borrow().map_err(|_| busy())?;
    let mut to = to.try_borrow_mut().map_err(|_| busy())?;
    let Some(source) = from.animal_fields() else { return Ok(()) };
    if let Some(f) = to.animal_fields_mut() {
        f.animal.copy_from(&source.animal);
        f.animal.skin_texture_name = source.animal.skin_texture_name.clone();
        f.animal.mother_id = source.animal.mother_id;
    }
    use pz_characters::pz_animals::AnimalCharacter;
    to.hours_survived = from.hours_survived;
    to.health = from.health;
    for stat in [AnimalStat::Hunger, AnimalStat::Thirst] {
        let v = AnimalCharacter::stat(&*from, stat);
        to.set_stat(stat, v);
    }
    let female = AnimalCharacter::is_female(&*from);
    to.set_female(female);
    Ok(())
}

/// Registers the actions on `IsoAnimal` (`b`) and `AnimalData` (`data`).
pub(super) fn register(thread: &mut Thread, b: &ClassBuilder, data: &ClassBuilder) {
    b.method("milkAnimal", milk);
    b.method("shearAnimal", shear);
    b.method("petAnimal", pet);
    b.method("feedFromHand", eat_from_hand);
    b.method("eatFromLured", eat_from_hand);
    b.method("tryLure", |c| {
        let animal = animal_of(c)?;
        if let Some(chr) = other(c, 1) {
            let item = crate::bind_items::item_arg_value(&c.arg(2));
            try_lure(&animal, &chr, item.as_ref())?;
        }
        Ok(0)
    });
    b.method("cancelLuring", |c| {
        tell(&animal_of(c)?, |a, cx| a.animal_cancel_luring(cx))?;
        Ok(0)
    });

    // ---- moving ----
    b.method("pathToLocation", |c| {
        let (x, y, z) = (int_arg(c, 1), int_arg(c, 2), int_arg(c, 3));
        tell(&animal_of(c)?, move |a, cx| a.animal_path_to_location(x, y, z, cx))?;
        Ok(0)
    });
    b.method("pathToCharacter", |c| {
        let animal = animal_of(c)?;
        if let Some(id) = other(c, 1).and_then(|t| t.try_borrow().ok().map(|t| t.id)) {
            tell(&animal, move |a, cx| a.animal_path_to_character(id, cx))?;
        }
        Ok(0)
    });
    b.method("pathToTrough", |c| {
        let animal = animal_of(c)?;
        let trough = crate::bind_world_object::object_from_value(&c.arg(1)).map(|o| o.object.clone());
        let handle = with_live(|live| trough.map(|t| live.object_handle(&t)));
        if let Some(handle) = handle {
            tell(&animal, move |a, cx| {
                a.animal_path_to_trough(handle, cx);
            })?;
        }
        Ok(0)
    });
    b.method("fleeTo", |c| {
        let animal = animal_of(c)?;
        if let Some((x, y, z)) = crate::bind_world::square_coords(&c.arg(1)) {
            tell(&animal, move |a, cx| {
                a.set_var_bool("animalRunning", true);
                a.animal_path_to_location(x, y, z, cx);
            })?;
        }
        Ok(0)
    });
    b.method("forceWanderNow", |c| {
        tell(&animal_of(c)?, |a, cx| {
            let near = |v: f32, n: i32| v.floor() as i32 + n - 5;
            let (dx, dy) = (cx.ctx.rand_next(11), cx.ctx.rand_next(11));
            let (x, y, z) = (near(a.vars.x, dx), near(a.vars.y, dy), a.vars.z.floor() as i32);
            a.animal_path_to_location(x, y, z, cx);
        })?;
        Ok(0)
    });
    b.method("stopAllMovementNow", |c| {
        let animal = animal_of(c)?;
        // What it was doing ends here even if it is not in the world.
        if let Ok(mut a) = animal.try_borrow_mut() {
            a.vars.moving = false;
        }
        tell(&animal, |a, cx| a.animal_stop_all_movement_now(cx))?;
        Ok(0)
    });
    b.method("killed", |c| {
        let animal = animal_of(c)?;
        let by = other(c, 1).and_then(|p| p.try_borrow().ok().map(|p| (p.id, (p.vars.x, p.vars.y))));
        tell(&animal, move |a, cx| {
            let (id, at) = by.map_or((None, (a.vars.x, a.vars.y)), |(id, at)| (Some(id), at));
            a.animal_killed(id, at, cx);
        })?;
        Ok(0)
    });
    b.method("alertOtherAnimals", |c| {
        let alert = bool_arg(c, 2);
        tell(&animal_of(c)?, move |a, cx| a.animal_alert_other_animals(alert, cx))?;
        Ok(0)
    });

    // ---- family ----
    b.method("fertilize", |c| {
        let (animal, male, force) = (animal_of(c)?, other(c, 1), bool_arg(c, 2));
        let force = force || male.is_none();
        match male.filter(|m| !Rc::ptr_eq(m, &animal)) {
            None => ask(&animal, |a, _, cx, _| a.fertilize(if force { Male::None } else { Male::This }, force, cx, &mut GameDraws))?,
            Some(male) => {
                let mut male = male.try_borrow_mut().map_err(|_| busy())?;
                male.with_animal(|m, _| ask(&animal, |a, _, cx, _| a.fertilize(Male::Other(m), force, cx, &mut GameDraws)))
                    .transpose()?
                    .flatten()
            }
        }
        .transpose()
        .map_err(java)?;
        Ok(0)
    });
    b.method("addBaby", |c| {
        let animal = animal_of(c)?;
        let Some(live) = live_animals::current() else { return Ok(c.push(Value::Nil)) };
        let baby = with_animal(&live, &animal, |a, me, env| a.add_baby(me, env))?
            .transpose()
            .map_err(java)?
            .flatten()
            .and_then(view::character_id);
        // It is born now, not when the animals next update.
        settle::settle(c.thread, &live);
        let baby = baby.and_then(|id| live.by_id(id));
        Ok(c.push(baby.as_ref().map_or(Value::Nil, character_value)))
    });
    b.method("addEgg", |c| {
        let (animal, meta) = (animal_of(c)?, bool_arg(c, 1));
        let Some(live) = live_animals::current() else { return Ok(c.push(false)) };
        let laid = with_animal(&live, &animal, |a, me, env| a.add_egg(meta, me, env))?.transpose().map_err(java)?;
        settle::settle(c.thread, &live);
        Ok(c.push(laid.unwrap_or(false)))
    });
    b.method("debugForceEgg", |c| {
        let animal = animal_of(c)?;
        let Some(live) = live_animals::current() else { return Ok(0) };
        with_animal(&live, &animal, |a, me, env| a.add_egg(false, me, env))?.transpose().map_err(java)?;
        settle::settle(c.thread, &live);
        Ok(0)
    });
    b.method("createEgg", |c| {
        let animal = animal_of(c)?;
        let Some(live) = live_animals::current() else { return Ok(c.push(Value::Nil)) };
        let egg = with_animal(&live, &animal, |a, _, env| a.create_egg(env))?.transpose().map_err(java)?.flatten();
        let egg = egg.and_then(|e| live.item(e));
        Ok(c.push(egg.as_ref().map_or(Value::Nil, crate::bind_items::item_value)))
    });
    b.method("setMother", |c| {
        let (animal, mother) = (animal_of(c)?, other(c, 1));
        let mother = mother.and_then(|m| m.try_borrow().ok().and_then(|m| Some((m.id, m.animal_fields()?.animal.animal_id))));
        if let Some(f) = animal.try_borrow_mut().map_err(|_| busy())?.animal_fields_mut() {
            f.animal.mother = mother.map(|(id, _)| character_ref(id));
            f.animal.mother_id = mother.map_or(0, |(_, id)| id);
        }
        if let Some((id, _)) = mother {
            tell(&animal, move |a, cx| a.animal_set_mother(id, cx))?;
        }
        Ok(0)
    });

    // ---- what it is ----
    b.method("copyFrom", |c| {
        if let Some(from) = other(c, 1) {
            copy(&from, &animal_of(c)?)?;
        }
        Ok(0)
    });
    b.method("setData", |c| {
        let animal = animal_of(c)?;
        let from = match c.arg(1) {
            Value::Object(o) => o.as_any().downcast_ref::<LuaAnimalData>().map(|d| d.0.clone()),
            _ => None,
        };
        if let Some(from) = from.filter(|f| !Rc::ptr_eq(f, &animal)) {
            let d = from.try_borrow().map_err(|_| busy())?.animal_fields().map(|f| f.animal.data.clone());
            if let (Some(f), Some(d)) = (animal.try_borrow_mut().map_err(|_| busy())?.animal_fields_mut(), d) {
                f.animal.data = d;
            }
        }
        Ok(0)
    });
    b.method("randomizeAge", |c| {
        ask(&animal_of(c)?, |a, me, cx, d| {
            let oldest = (a.max_age_geriatric(cx) * 0.8) as i32;
            let span = (oldest - d.min_age).max(1);
            a.set_age_debug(d.min_age + pz_core::random::next(span), me, cx)
        })?
        .transpose()
        .map_err(java)?;
        Ok(0)
    });
    b.method("setMaxSizeDebug", |c| {
        ask(&animal_of(c)?, |a, _, cx, _| {
            if let Ok(max) = a.max_size(cx) {
                a.data_set_size_forced(max);
            }
        })?;
        Ok(0)
    });
    b.method("setDZone", |c| {
        let animal = animal_of(c)?;
        let zone = crate::bind_designation::zone_argument(&c.arg(1)).ok();
        let zone = with_live(|live| zone.map(|z| live.zone_handle(&z)));
        if let Some(f) = animal.try_borrow_mut().map_err(|_| busy())?.animal_fields_mut() {
            f.animal.d_zone = zone;
            // It looks at where it is as soon as it can.
            f.animal.zone_check_timer = 0.0;
        }
        Ok(0)
    });
    b.method("setHook", |c| {
        let animal = animal_of(c)?;
        let hook = crate::bind_world_object::object_from_value(&c.arg(1)).and_then(|o| view::position(&o.object));
        let mut a = animal.try_borrow_mut().map_err(|_| busy())?;
        if let Some(f) = a.animal_fields_mut() {
            f.animal.hook = hook;
        }
        Ok(0)
    });
    b.method("setShouldFollowWall", |c| {
        let follow = bool_arg(c, 1);
        if let Some(f) = animal_of(c)?.try_borrow_mut().map_err(|_| busy())?.animal_fields_mut() {
            f.animal.should_follow_wall = follow;
        }
        Ok(0)
    });
    b.method("setLastCellSavedTo", |c| {
        let (x, y) = (int_arg(c, 1), int_arg(c, 2));
        if let Some(f) = animal_of(c)?.try_borrow_mut().map_err(|_| busy())?.animal_fields_mut() {
            f.animal.last_cell_saved_to_x = x;
            f.animal.last_cell_saved_to_y = y;
        }
        Ok(0)
    });
    b.method("debugAgeAway", |c| {
        let (animal, hours) = (animal_of(c)?, int_arg(c, 1));
        let Some(live) = live_animals::current() else { return Ok(0) };
        with_animal(&live, &animal, |a, me, env| {
            for _ in 0..hours.clamp(0, 24 * 365) {
                a.data_hour_grow(true, me, env)?;
            }
            a.data_grow_up(true, me, env)
        })?
        .transpose()
        .map_err(java)?;
        settle::settle(c.thread, &live);
        Ok(0)
    });

    // ---- sounds ----
    b.method("playBreedSound", |c| {
        let id = str_arg(c, 1).unwrap_or_default();
        breed_sound(&animal_of(c)?, &id)?;
        // The number of a playing sound: none can be asked about.
        Ok(c.push(0))
    });
    for (name, id) in [("playDeadSound", "death"), ("playStressedSound", "stressed"), ("playSoundDebug", "idle")] {
        b.method(name, move |c| {
            breed_sound(&animal_of(c)?, id)?;
            Ok(0)
        });
    }

    // ---- the world ----
    b.method("addToWorld", |c| {
        put_in_world(&animal_of(c)?)?;
        Ok(0)
    });
    for name in ["removeFromWorld", "remove", "delete"] {
        b.method(name, |c| {
            take_from_world(&animal_of(c)?)?;
            Ok(0)
        });
    }
    // Leaving the world is leaving the square; Lua always asks for both.
    b.method("removeFromSquare", |_| Ok(0));
    // What the engine does by itself.
    for name in [
        "update", "updateStress", "updateLOS", "updateVocalProperties", "updateLoopingSounds", "unloaded",
        "updateLastTimeSinceUpdate", "removeFromUpdateLists", "sendExtraUpdateToClients", "sendImmediateToClients",
        "initializeStates", "drawRope", "renderShadow", "renderlast", "debugRandomIdleAnim", "debugRandomHappyAnim",
        "debugForceSit", "setAnimalZone",
    ] {
        b.method(name, |_| Ok(0));
    }

    // ---- its data ----
    data.method("setAttachedPlayer", |c| {
        let animal = animal_of(c)?;
        leash(&animal, other(c, 1).as_ref())?;
        Ok(0)
    });
    data.method("setAttachedTree", |c| {
        let animal = animal_of(c)?;
        let tree = crate::bind_world_object::object_from_value(&c.arg(1)).map(|o| o.object.clone());
        let at = tree.as_ref().and_then(view::position).map(|(x, y, _)| (x, y));
        let tree = with_live(|live| tree.as_ref().map(|t| live.object_handle(t)));
        if let Some(f) = animal.try_borrow_mut().map_err(|_| busy())?.animal_fields_mut() {
            f.animal.data_set_attached_tree(tree, at);
        }
        Ok(0)
    });
    data.method("setBreed", |c| {
        let breed = match c.arg(1) {
            Value::Object(o) => {
                o.as_any().downcast_ref::<crate::bind_animals::LuaAnimalBreed>().map(|b| b.0.borrow().clone())
            }
            _ => None,
        };
        if let Some(f) = animal_of(c)?.try_borrow_mut().map_err(|_| busy())?.animal_fields_mut() {
            f.animal.data.breed = breed;
        }
        Ok(0)
    });
    data.method("updateLastTimeMilked", |c| {
        ask(&animal_of(c)?, |a, _, cx, _| a.data_update_last_time_milked(cx))?;
        Ok(0)
    });
    data.method("updateLastPregnancyTime", |c| {
        ask(&animal_of(c)?, |a, _, cx, _| a.data_update_last_pregnancy_time(cx))?;
        Ok(0)
    });
    data.method("checkFertilizedTime", |c| {
        ask(&animal_of(c)?, |a, _, cx, _| a.data_check_fertilized_time(cx))?;
        Ok(0)
    });
    data.method("resetEatingCheck", |c| {
        ask(&animal_of(c)?, |a, me, _, _| a.data_reset_eating_check(me))?;
        Ok(0)
    });
    data.method("eatItem", |c| {
        let (animal, item, ground) = (animal_of(c)?, crate::bind_items::item_arg_value(&c.arg(1)), bool_arg(c, 2));
        if let (Some(live), Some(item)) = (live_animals::current(), item) {
            let handle = live.item_handle(&item);
            with_animal(&live, &animal, |a, me, env| a.data_eat_item(handle, ground, me, env))?.transpose().map_err(java)?;
        }
        Ok(0)
    });
    for (name, grow_up) in [("hourGrow", false), ("growUp", true)] {
        data.method(name, move |c| {
            let (animal, meta) = (animal_of(c)?, bool_arg(c, 1));
            let Some(live) = live_animals::current() else { return Ok(0) };
            with_animal(&live, &animal, |a, me, env| {
                if grow_up {
                    a.data_grow_up(meta, me, env)
                } else {
                    a.data_hour_grow(meta, me, env)
                }
            })?
            .transpose()
            .map_err(java)?;
            settle::settle(c.thread, &live);
            Ok(0)
        });
    }
    register_player(thread);
}

/// `setAttachedPlayer(chr)`: the leash changes hands.
pub(super) fn leash(animal: &LuaGameCharacterRef, holder: Option<&LuaGameCharacterRef>) -> LuaResult<()> {
    let (id, before) = {
        let mut a = animal.try_borrow_mut().map_err(|_| busy())?;
        let id = a.id;
        let Some(f) = a.animal_fields_mut() else { return Ok(()) };
        let before = f.animal.data.attached_player.and_then(view::character_id);
        f.animal.data.attached_player = holder.and_then(|h| h.try_borrow().ok()).map(|h| character_ref(h.id));
        if holder.is_some() {
            f.animal.data.attached_tree = None;
        }
        (id, before)
    };
    if let Some(old) = before.and_then(player_by_id) {
        old.try_borrow_mut().map_err(|_| busy())?.player.attached_animals.retain(|a| *a != id);
    }
    if let Some(h) = holder {
        let mut h = h.try_borrow_mut().map_err(|_| busy())?;
        if !h.player.attached_animals.contains(&id) {
            h.player.attached_animals.push(id);
        }
    }
    Ok(())
}

/// The animals among `ids`.
fn animals(ids: &[i32]) -> Vec<LuaGameCharacterRef> {
    with_live(|live| Some(ids.iter().filter_map(|id| live.by_id(*id)).collect())).unwrap_or_default()
}

/// What `IsoPlayer` has to do with animals.
fn register_player(thread: &mut Thread) {
    let p = expose_class(thread, ISO_PLAYER_CLASS, None);
    p.method("getAttachedAnimals", |c| {
        let ids = animal_char(c)?.try_borrow().map_err(|_| busy())?.player.attached_animals.clone();
        Ok(c.push(list_value(animals(&ids).iter().map(character_value).collect())))
    });
    p.method("getLuredAnimals", |c| {
        let ids = animal_char(c)?.try_borrow().map_err(|_| busy())?.player.lured_animals.clone();
        Ok(c.push(list_value(animals(&ids).iter().map(character_value).collect())))
    });
    p.method("addAttachedAnimal", |c| {
        let me = animal_char(c)?;
        if let Some(a) = other(c, 1) {
            leash(&a, Some(&me))?;
        }
        Ok(0)
    });
    p.method("removeAttachedAnimal", |c| {
        if let Some(a) = other(c, 1) {
            leash(&a, None)?;
        }
        Ok(0)
    });
    p.method("removeAllAttachedAnimals", |c| {
        let me = animal_char(c)?;
        let ids = std::mem::take(&mut me.try_borrow_mut().map_err(|_| busy())?.player.attached_animals);
        for a in animals(&ids) {
            leash(&a, None)?;
        }
        Ok(0)
    });
    p.method("setIsLuringAnimals", |c| {
        let on = bool_arg(c, 1);
        animal_char(c)?.try_borrow_mut().map_err(|_| busy())?.player.luring_animals = on;
        Ok(0)
    });
    p.method("lureAnimal", |c| {
        let (me, item) = (animal_char(c)?, crate::bind_items::item_arg_value(&c.arg(1)));
        let (x, y, z) = {
            let mut p = me.try_borrow_mut().map_err(|_| busy())?;
            p.player.luring_animals = true;
            (p.vars.x, p.vars.y, p.vars.z.floor())
        };
        let near: Vec<_> = with_live(|live| {
            let close = |a: &LuaGameCharacterRef| {
                a.try_borrow().is_ok_and(|a| {
                    a.vars.z.floor() == z && (a.vars.x - x).hypot(a.vars.y - y) < LURE_DISTANCE && a.health > 0.0
                })
            };
            Some(live.list().into_iter().filter(close).collect())
        })
        .unwrap_or_default();
        for a in near {
            try_lure(&a, &me, item.as_ref())?;
        }
        Ok(0)
    });
    p.method("stopLuringAnimals", |c| {
        let (me, eat) = (animal_char(c)?, bool_arg(c, 1));
        let ids = {
            let mut p = me.try_borrow_mut().map_err(|_| busy())?;
            p.player.luring_animals = false;
            std::mem::take(&mut p.player.lured_animals)
        };
        let this = c.arg(0);
        for a in animals(&ids) {
            if eat {
                if let Some(item) = food_of(&a, &me)?.first() {
                    let args = [this.clone(), crate::bind_items::item_value(item)];
                    method(c.thread, &character_value(&a), "eatFromLured", &args)?;
                }
            }
            tell(&a, |a, cx| a.animal_cancel_luring(cx))?;
        }
        Ok(0)
    });
    // The movement of the player's arm is the timed action's.
    p.method("petAnimal", |_| Ok(0));
    p.method("getUseableAnimal", |c| {
        let me = animal_char(c)?;
        let (x, y, z) = {
            let p = me.try_borrow().map_err(|_| busy())?;
            (p.vars.x + p.vars.forward_x * 0.7, p.vars.y + p.vars.forward_y * 0.7, p.vars.z.floor())
        };
        let nearest = with_live(|live| {
            let far = |a: &LuaGameCharacterRef| {
                let a = a.try_borrow().ok()?;
                let there = a.vars.z.floor() == z && a.animal_fields().is_some_and(|f| !f.animal.is_wild());
                there.then(|| (a.vars.x - x).hypot(a.vars.y - y)).filter(|d| *d < 1.5)
            };
            live.list()
                .into_iter()
                .filter_map(|a| Some((far(&a)?, a)))
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, a)| a)
        });
        Ok(c.push(nearest.as_ref().map_or(Value::Nil, character_value)))
    });
}

/// How far an animal smells what is offered to it: our own measure.
const LURE_DISTANCE: f32 = 15.0;
