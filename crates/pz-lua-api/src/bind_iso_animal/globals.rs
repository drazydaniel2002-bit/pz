//! The animals of the world by themselves: `addAnimal`, `getAnimal`,
//! `IsoCell.getAnimals` and `BaseAnimalBehavior`.

use pz_characters::pz_animals::{Animal, AnimalBreed};

use super::ask::with_live;
use super::*;
use crate::expose::global;
use crate::live_animals::{self, settle};

const BEHAVIOR_CLASS: &str = "zombie.characters.animals.behavior.BaseAnimalBehavior";
const CELL_CLASS: &str = "zombie.iso.IsoCell";

/// `animal:getBehavior()`.
pub(super) struct LuaBehavior(LuaGameCharacterRef);

impl LuaObject for LuaBehavior {
    fn class_name(&self) -> &str {
        BEHAVIOR_CLASS
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// `new IsoAnimal(cell, x, y, z, type, breed, skeleton)`: `None` when there
/// is no world or the game has no such animal.
pub(super) fn made(
    at: (f32, f32, f32),
    kind: &str,
    breed: &Value,
    skeleton: bool,
) -> LuaResult<Option<LuaGameCharacterRef>> {
    let Some(live) = live_animals::current() else { return Ok(None) };
    let Some(def) = live.defs.def(kind) else { return Ok(None) };
    let breed: Option<AnimalBreed> = match breed {
        Value::Object(o) => {
            o.as_any().downcast_ref::<crate::bind_animals::LuaAnimalBreed>().map(|b| b.0.borrow().clone())
        }
        other => other.as_str().and_then(|n| def.breed_by_name(n).cloned()),
    };
    let breed = match (breed, def.breeds.len() as i32) {
        (None, n) if n > 0 => def.breeds.get(pz_core::random::next(n) as usize).cloned(),
        (breed, _) => breed,
    };
    let id = live.next_id();
    let place = Some((at.0.floor() as i32, at.1.floor() as i32, at.2.floor() as i32));
    let new = settle::with_env(&live, id, place, |env| Animal::construct(kind, breed.as_ref(), at, env))?;
    let Some(mut new) = new.transpose().map_err(java)? else { return Ok(None) };
    if skeleton {
        new.animal.should_be_skeleton = true;
        new.animal.skin_texture_name = def.texture_skeleton.clone().or(new.animal.skin_texture_name);
    }
    settle::embody(&live, new, id).map(Some)
}

fn behavior_of(c: &NativeCall<'_>) -> LuaResult<LuaGameCharacterRef> {
    let o = this::<LuaBehavior>(c)?;
    let animal = o.as_any().downcast_ref::<LuaBehavior>().unwrap().0.clone();
    Ok(animal)
}

pub(super) fn register(thread: &mut Thread, b: &crate::expose::ClassBuilder) {
    // addAnimal(cell, x, y, z, type, breed[, skeleton]): the caller puts it
    // in the world with addToWorld().
    global(thread, "addAnimal", |c| {
        let at = (num_arg(c, 1) as f32, num_arg(c, 2) as f32, num_arg(c, 3) as f32);
        let kind = str_arg(c, 4).unwrap_or_default();
        let animal = made(at, &kind, &c.arg(5), bool_arg(c, 6))?;
        Ok(c.push(animal.as_ref().map_or(Value::Nil, character_value)))
    });
    global(thread, "getAnimal", |c| {
        let id = int_arg(c, 0);
        let found = with_live(|live| live.by_animal_id(id));
        Ok(c.push(found.as_ref().map_or(Value::Nil, character_value)))
    });
    global(thread, "removeAnimal", |c| {
        let id = int_arg(c, 0);
        with_live(|live| {
            let animal = live.by_animal_id(id)?;
            let id = animal.try_borrow().ok()?.id;
            live.leaves(id)
        });
        Ok(0)
    });
    let cell = expose_class(thread, CELL_CLASS, None);
    cell.method("getAnimals", |c| {
        let all = with_live(|live| Some(live.list())).unwrap_or_default();
        Ok(c.push(list_value(all.iter().map(character_value).collect())))
    });

    b.method("getBehavior", |c| {
        let animal = animal_of(c)?;
        Ok(c.push(Value::Object(Rc::new(LuaBehavior(animal)))))
    });
    let h = expose_class(thread, BEHAVIOR_CLASS, None);
    macro_rules! on {
        ($name:literal, |$c:ident, $f:ident| $body:expr) => {
            h.method($name, |$c| {
                let animal = behavior_of($c)?;
                let mut animal = animal.try_borrow_mut().map_err(|_| busy())?;
                let v = match animal.animal_fields_mut() {
                    Some($f) => Lua::lua($body),
                    None => Value::Nil,
                };
                Ok($c.push(v))
            });
        };
    }
    on!("isDoingBehavior", |_c, f| f.animal.behavior.is_doing_behavior);
    on!("isWildAndHurt", |_c, f| f.animal.behavior.wild_and_hurt);
    on!("getWildDropDeadTimer", |_c, f| f.animal.behavior.wild_drop_dead_timer);
    on!("canBeAttached", |_c, f| f.def.as_ref().is_some_and(|d| d.adef.can_be_attached) && !f.animal.is_wild());
    macro_rules! set {
        ($name:literal, |$c:ident, $f:ident| $body:expr) => {
            h.method($name, |$c| {
                let animal = behavior_of($c)?;
                let mut animal = animal.try_borrow_mut().map_err(|_| busy())?;
                if let Some($f) = animal.animal_fields_mut() {
                    $body;
                }
                Ok(0)
            });
        };
    }
    set!("setBlockMovement", |c, f| f.animal.behavior.block_movement = bool_arg(c, 1));
    set!("setDoingBehavior", |c, f| f.animal.behavior.is_doing_behavior = bool_arg(c, 1));
    set!("setWildAndHurt", |c, f| f.animal.behavior.wild_and_hurt = bool_arg(c, 1));
    set!("setWildDropDeadTimer", |c, f| f.animal.behavior.wild_drop_dead_timer = num_arg(c, 1) as f32);
    set!("setHourBeforeLeavingHutch", |c, f| {
        let sim = crate::bind_character_sim::current_sim_context();
        let now = pz_characters::pz_animals::AnimalClock::calendar_millis(&pz_characters::character::animal::CtxClock(&*sim));
        f.animal.behavior.set_hour_before_leaving_hutch(int_arg(c, 1), now)
    });
    set!("resetBehaviorAction", |_c, f| {
        f.animal.behavior.is_doing_behavior = false;
        f.animal.behavior.behavior_action = None;
        f.animal.behavior.behavior_object = None;
    });
    h.method("callToHutch", |c| {
        let (animal, force) = (behavior_of(c)?, bool_arg(c, 2));
        let hutch = crate::bind_world_object::object_from_value(&c.arg(1)).map(|o| o.object.clone());
        let Some(live) = live_animals::current() else { return Ok(c.push(false)) };
        let hutch = hutch.map(|h| live.object_handle(&h));
        let goes = with_animal(&live, &animal, |a, me, env| a.behavior_call_to_hutch(hutch, force, me, env))?
            .transpose()
            .map_err(java)?;
        Ok(c.push(goes.unwrap_or(false)))
    });
    h.method("canEatThis", |c| {
        let animal = behavior_of(c)?;
        let item = crate::bind_items::item_arg_value(&c.arg(1));
        let eats = ask::ask(&animal, |_, _, _, d| {
            item.is_some_and(|i| i.try_borrow().is_ok_and(|i| ask::takes_from_hand(d, &i)))
        })?;
        Ok(c.push(eats.unwrap_or(false)))
    });
    h.method("forceFleeFromChr", |c| {
        let animal = behavior_of(c)?;
        let from = other(c, 1).and_then(|p| p.try_borrow().ok().map(|p| (p.id, (p.vars.x, p.vars.y))));
        if let Some((id, at)) = from {
            act::tell(&animal, move |a, cx| a.behavior_force_flee_from_chr(id, at, cx))?;
        }
        Ok(0)
    });
    h.method("goAttack", |c| {
        let animal = behavior_of(c)?;
        if let Some(id) = other(c, 1).and_then(|t| t.try_borrow().ok().map(|t| t.id)) {
            act::tell(&animal, move |a, cx| a.behavior_go_attack(id, cx))?;
        }
        Ok(0)
    });
    h.method("wanderIdle", |c| {
        act::tell(&behavior_of(c)?, |a, cx| a.behavior_wander_idle(cx))?;
        Ok(0)
    });
    h.method("checkBehavior", |c| {
        act::tell(&behavior_of(c)?, |a, cx| a.behavior_check_behavior(cx))?;
        Ok(0)
    });
    h.method("forceEatFromMom", |c| {
        act::tell(&behavior_of(c)?, |a, cx| a.behavior_force_eat_from_mom(cx))?;
        Ok(0)
    });
}
