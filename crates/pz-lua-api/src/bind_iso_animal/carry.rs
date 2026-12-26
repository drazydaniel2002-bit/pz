//! An animal in someone's hands: `AnimalInventoryItem`, which holds the
//! live animal once somebody looked at it and its saved bytes until then.
//!
//! Put down, it is in the world again, the same animal.

use std::cell::Ref;

use pz_characters::pz_animals::{Animal, AnimalClock};
use pz_inventory::carried_animal::{CarriedAnimal, LiveAnimal};
use pz_inventory::item::{InventoryItem, ItemKind};
use pz_inventory::shared::ItemRef;
use pz_world::save::io::{Reader, Writer};
use pz_world::zone_save::WORLD_VERSION;

use super::ask::ask;
use super::*;
use crate::live_animals::{self, settle, LiveAnimals};

const CLASS: &str = "zombie.inventory.types.AnimalInventoryItem";

/// The live animal of an item.
struct Carried(LuaGameCharacterRef);

impl LiveAnimal for Carried {
    fn bytes(&self) -> Option<Vec<u8>> {
        let live = live_animals::current()?;
        saved_form(&live, &self.0).ok()
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// `IsoAnimal.save` without what says which kind of object it is.
pub(crate) fn saved_form(live: &LiveAnimals, animal: &LuaGameCharacterRef) -> LuaResult<Vec<u8>> {
    let saved = settle::record(live, &settle::disembody(animal)?)?;
    let sim = crate::bind_character_sim::current_sim_context();
    let now = pz_characters::character::animal::CtxClock(&*sim).calendar_millis();
    let mut w = Writer::new();
    saved.save_body(&mut w, now);
    Ok(w.buf)
}

/// The animal of [`saved_form`]. The game writes the kind of object before
/// it in some places: with or without, it is found.
pub(crate) fn from_saved_form(live: &LiveAnimals, bytes: &[u8]) -> LuaResult<Option<LuaGameCharacterRef>> {
    for skip in [0, 2] {
        let Some(body) = bytes.get(skip..) else { break };
        let read = settle::with_env(live, live.next_id(), None, |env| {
            let new = Animal::load(&mut Reader::new(body), WORLD_VERSION, env)?;
            let known = new.animal.animal_type.as_deref().is_some_and(|t| env.ctx.def(t).is_some());
            Ok::<_, pz_characters::pz_animals::java::JavaException>(known.then_some(new))
        })?;
        if let Some(Ok(Some(new))) = read {
            return settle::embody(live, new, live.next_id()).map(Some);
        }
    }
    Ok(None)
}

/// The animals of a trailer as the game writes them: how many and each one
/// with its kind of object.
pub(crate) fn saved_list(live: &LiveAnimals, animals: &[LuaGameCharacterRef]) -> LuaResult<Vec<u8>> {
    let mut out = vec![0];
    for a in animals.iter().take(i8::MAX as usize) {
        let body = saved_form(live, a)?;
        out.extend([1, live.class_id.get() as u8]);
        out.extend(body);
        out[0] += 1;
    }
    Ok(out)
}

/// The animals of [`saved_list`].
pub(crate) fn from_saved_list(live: &LiveAnimals, bytes: &[u8]) -> LuaResult<Vec<LuaGameCharacterRef>> {
    let mut animals = Vec::new();
    let mut r = Reader::new(bytes);
    let unreadable = |_| LuaError::runtime("the animals of the trailer cannot be read");
    for _ in 0..r.i8().map_err(unreadable)?.max(0) {
        let _serialize_and_class = (r.i8().map_err(unreadable)?, r.i8().map_err(unreadable)?);
        let id = live.next_id();
        let new = settle::with_env(live, id, None, |env| Animal::load(&mut r, WORLD_VERSION, env))?;
        let Some(new) = new.transpose().map_err(java)? else { break };
        animals.push(settle::embody(live, new, id)?);
    }
    Ok(animals)
}

/// The item with `animal` leaves the hands and the bags of `chr`.
pub(crate) fn out_of_hands(
    thread: &mut Thread,
    chr: &LuaGameCharacterRef,
    animal: &LuaGameCharacterRef,
) -> LuaResult<()> {
    let (inventory, hands) = {
        let c = chr.try_borrow().map_err(|_| busy())?;
        (c.items.inventory.clone(), [c.items.primary_hand_item(), c.items.secondary_hand_item()])
    };
    let holds = |item: &ItemRef| {
        with_carried(item, |a| {
            a.live().is_some_and(|l| l.as_any().downcast_ref::<Carried>().is_some_and(|c| Rc::ptr_eq(&c.0, animal)))
        })
        .is_ok_and(|h| h == Some(true))
    };
    let this = character_value(chr);
    for (hand, set) in hands.iter().zip(["setPrimaryHandItem", "setSecondaryHandItem"]) {
        if hand.as_ref().is_some_and(|i| holds(i)) {
            method(thread, &this, set, &[Value::Nil])?;
        }
    }
    let items = inventory.try_borrow().map_err(|_| busy())?.items.to_vec();
    for item in items.iter().filter(|i: &&ItemRef| holds(i)) {
        pz_inventory::shared::remove_item(&inventory, item);
        with_carried(item, |a| a.set_live(None))?;
    }
    Ok(())
}

fn carried(item: &InventoryItem) -> Option<&CarriedAnimal> {
    match &item.kind {
        ItemKind::Animal(a) => Some(a),
        _ => None,
    }
}

fn with_carried<R>(item: &ItemRef, f: impl FnOnce(&CarriedAnimal) -> R) -> LuaResult<Option<R>> {
    let item: Ref<'_, InventoryItem> = item.try_borrow().map_err(|_| busy())?;
    Ok(carried(&item).map(f))
}

/// `item.getAnimal()`.
pub(crate) fn animal_in(item: &ItemRef) -> LuaResult<Option<LuaGameCharacterRef>> {
    let known = with_carried(item, |a| {
        let live = a.live().and_then(|l| l.as_any().downcast_ref::<Carried>().map(|c| c.0.clone()));
        (live, a.is_empty())
    })?;
    match known {
        None | Some((None, true)) => return Ok(None),
        Some((Some(animal), _)) => return Ok(Some(animal)),
        Some((None, false)) => (),
    }
    let Some(live) = live_animals::current() else { return Ok(None) };
    let bytes = with_carried(item, CarriedAnimal::bytes)?.unwrap_or_default();
    let Some(animal) = from_saved_form(&live, &bytes)? else { return Ok(None) };
    with_carried(item, |a| a.set_live(Some(Rc::new(Carried(animal.clone())))))?;
    Ok(Some(animal))
}

/// `item.setAnimal(animal)`: with an animal, what it weighs, its icon and
/// its name are the item's.
pub(crate) fn put_in(thread: &mut Thread, item: &ItemRef, animal: Option<LuaGameCharacterRef>) -> LuaResult<()> {
    let holds = with_carried(item, |a| {
        a.set_live(animal.clone().map(|animal| Rc::new(Carried(animal)) as Rc<dyn LiveAnimal>));
    })?;
    if holds.is_some() && animal.is_some() {
        describe(thread, item)?;
    }
    Ok(())
}

/// `initAnimalData()`.
fn describe(thread: &mut Thread, item: &ItemRef) -> LuaResult<()> {
    let Some(animal) = animal_in(item)? else { return Ok(()) };
    let about = ask(&animal, |a, me, _, d| {
        // What it is to carry grows with it.
        let weight = d.base_encumbrance * a.data.size.max(0.1);
        (weight, a.data_inventory_icon_texture_name(me).ok().flatten(), name_of(a))
    })?;
    let Some((weight, icon, name)) = about else { return Ok(()) };
    {
        let mut item = item.try_borrow_mut().map_err(|_| busy())?;
        if weight > 0.0 {
            item.weight = weight;
            item.actual_weight = weight;
            item.custom_weight = true;
        }
        if let Some(name) = name {
            item.name = name;
            item.custom_name = true;
        }
    }
    if let Some(icon) = icon {
        let texture = call_global(thread, "getTexture", &[Value::str(&icon)])?;
        if !texture.is_nil() {
            method(thread, &crate::bind_items::item_value(item), "setTexture", &[texture])?;
        }
    }
    Ok(())
}

/// How it is called: its own name, or its kind.
pub(super) fn name_of(a: &Animal) -> Option<String> {
    if let Some(own) = a.custom_name.as_ref().filter(|n| !n.is_empty()) {
        return Some(own.clone());
    }
    let kind = a.animal_type.as_deref()?;
    let key = format!("IGUI_AnimalType_{kind}");
    Some(crate::item_tooltip::tr(&key)).filter(|t| *t != key).or_else(|| Some(kind.to_string()))
}

/// The animal of `item` stands on `square` again. `false` when the item
/// holds none.
pub(crate) fn put_down(item: &ItemRef, (x, y, z): (i32, i32, i32), dx: f32, dy: f32) -> LuaResult<bool> {
    let Some(animal) = animal_in(item)? else { return Ok(false) };
    let Some(live) = live_animals::current() else { return Ok(false) };
    settle::stand(&animal, x as f32 + dx.clamp(0.1, 0.9), y as f32 + dy.clamp(0.1, 0.9), z as f32)?;
    settle::come_to_life(&live, &animal)?;
    // The item is empty from here on: the animal is in one place only.
    with_carried(item, |a| a.set_live(None))?;
    Ok(true)
}

/// What the floor makes of `item`: `true` for an animal, which stands on
/// the square instead.
pub(crate) fn dropped(
    square: (i32, i32, i32),
    item: &ItemRef,
    dx: f32,
    dy: f32,
) -> pz_inventory::floor_drop::HostResult<bool> {
    use pz_entity::runtime_load::RuntimeHostError::Borrowed;
    let is_animal = item.try_borrow().map_err(|_| Borrowed("dropped item"))?.template.class == pz_inventory::template::ItemClass::Animal;
    if !is_animal {
        return Ok(false);
    }
    put_down(item, square, dx, dy).map_err(|_| Borrowed("the animal that is put down"))
}

pub(super) fn register(thread: &mut Thread) {
    let b = expose_class(thread, CLASS, Some(crate::bind_items::INVENTORY_ITEM_CLASS));
    b.method("getAnimal", |c| {
        let animal = animal_in(&crate::bind_items::item_arg(c, 0)?)?;
        Ok(c.push(animal.as_ref().map_or(Value::Nil, character_value)))
    });
    b.method("setAnimal", |c| {
        let item = crate::bind_items::item_arg(c, 0)?;
        put_in(c.thread, &item, other(c, 1))?;
        Ok(0)
    });
    b.method("initAnimalData", |c| {
        let item = crate::bind_items::item_arg(c, 0)?;
        describe(c.thread, &item)?;
        Ok(0)
    });
    b.method("shouldUpdateInWorld", |c| Ok(c.push(false)));
}
