//! Who lives in a hutch and what is in its nests.
//!
//! The animals inside are kept as a save has them. Lua gets a character of
//! the one it asks for, the same one for as long as nothing changes about
//! it, and that is what comes out.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use pz_inventory::item::InventoryItem;
use pz_inventory::saved::SavedItem;
use pz_inventory::shared::ItemRef;
use pz_kahlua::value::LuaObject;
use pz_world::save::animal::IsoAnimal;

use super::*;
use crate::bind_character_sim::{character_value, chr_from_value, LuaGameCharacterRef};
use crate::live_animals::{self, settle, LiveAnimals};

const NEST_CLASS: &str = "zombie.iso.objects.IsoHutch.NestBox";
type Hutch = IsoObjectRef;

/// A character of an animal inside, with the saved form it was made of.
struct Guest {
    hutch: Weak<RefCell<IsoObject>>,
    saved: IsoAnimal,
    chr: LuaGameCharacterRef,
}

/// An egg Lua has seen.
struct Seen {
    hutch: Weak<RefCell<IsoObject>>,
    egg: ItemRef,
}

thread_local! {
    static GUESTS: RefCell<Vec<Guest>> = const { RefCell::new(Vec::new()) };
    static EGGS: RefCell<Vec<Seen>> = const { RefCell::new(Vec::new()) };
}

/// Where the animals of a hutch are.
#[derive(Clone, Copy, PartialEq)]
enum Place {
    Inside(i32),
    Nest(usize),
}

fn is(hutch: &Hutch, weak: &Weak<RefCell<IsoObject>>) -> bool {
    std::ptr::eq(Rc::as_ptr(hutch), weak.as_ptr())
}

/// The object with the animals: a hutch of several squares has one.
fn master(c: &NativeCall<'_>) -> LuaResult<Hutch> {
    let obj = receiver_object(c)?;
    let link = in_hutch(&obj, |h, _| (h.linked_x > 0 && h.linked_y > 0).then_some((h.linked_x, h.linked_y, h.linked_z)))?;
    match link {
        Some(pos) => Ok(parts_at(pos)?.into_iter().next().unwrap_or(obj)),
        None => Ok(obj),
    }
}

fn with_master<R: Default>(hutch: &Hutch, f: impl FnOnce(&mut HutchMaster) -> R) -> LuaResult<R> {
    in_hutch(hutch, |h, _| h.master.as_mut().map(f).unwrap_or_default())
}

fn saved_at(hutch: &Hutch, place: Place) -> LuaResult<Option<IsoAnimal>> {
    with_master(hutch, |m| match place {
        Place::Inside(at) => m.animals.iter().find(|(p, _)| *p == at).map(|(_, a)| a.clone()),
        Place::Nest(i) => m.nest_boxes.get(i).and_then(|n| n.animal.clone()),
    })
}

/// The character of the animal at a place.
fn guest(live: &LiveAnimals, hutch: &Hutch, place: Place) -> LuaResult<Option<LuaGameCharacterRef>> {
    let Some(saved) = saved_at(hutch, place)? else { return Ok(None) };
    let known = GUESTS.with(|g| {
        let mut g = g.borrow_mut();
        g.retain(|g| g.hutch.strong_count() > 0);
        g.iter().find(|g| is(hutch, &g.hutch) && g.saved == saved).map(|g| g.chr.clone())
    });
    if known.is_some() {
        return Ok(known);
    }
    let Some(mut new) = settle::recall(live, &saved)? else { return Ok(None) };
    new.animal.hutch = Some(live.object_handle(hutch));
    if let Place::Nest(i) = place {
        new.animal.nest_box = i as i32;
    }
    let chr = settle::embody(live, new, live.next_id())?;
    GUESTS.with(|g| {
        let mut g = g.borrow_mut();
        g.retain(|g| !(is(hutch, &g.hutch) && g.saved.animal_id == saved.animal_id));
        g.push(Guest { hutch: Rc::downgrade(hutch), saved, chr: chr.clone() });
    });
    Ok(Some(chr))
}

/// Where in the hutch the animal `chr` is.
fn place_of(hutch: &Hutch, chr: &LuaGameCharacterRef) -> LuaResult<Option<Place>> {
    let id = {
        let a = chr.try_borrow().map_err(|_| borrowed("IsoAnimal"))?;
        let Some(f) = a.animal_fields() else { return Ok(None) };
        f.animal.animal_id
    };
    with_master(hutch, |m| {
        let inside = m.animals.iter().find(|(_, a)| a.animal_id == id).map(|(p, _)| Place::Inside(*p));
        inside.or_else(|| {
            m.nest_boxes
                .iter()
                .position(|n| n.animal.as_ref().is_some_and(|a| a.animal_id == id))
                .map(Place::Nest)
        })
    })
}

/// The animal is not in the hutch any more. Whether it was.
fn take_out(hutch: &Hutch, chr: &LuaGameCharacterRef) -> LuaResult<bool> {
    let Some(place) = place_of(hutch, chr)? else { return Ok(false) };
    with_master(hutch, |m| match place {
        Place::Inside(at) => m.animals.retain(|(p, _)| *p != at),
        Place::Nest(i) => m.nest_boxes[i].animal = None,
    })?;
    GUESTS.with(|g| g.borrow_mut().retain(|g| !Rc::ptr_eq(&g.chr, chr)));
    let mut a = chr.try_borrow_mut().map_err(|_| borrowed("IsoAnimal"))?;
    if let Some(f) = a.animal_fields_mut() {
        f.animal.hutch = None;
        f.animal.nest_box = -1;
        f.animal.data.hutch_position = -1;
    }
    Ok(true)
}

/// The square in front of the door.
fn entry(hutch: &Hutch) -> LuaResult<SquarePos> {
    let (x, y, z) = coordinate(hutch)?;
    Ok((x + number(hutch, "enterSpotX"), y + number(hutch, "enterSpotY"), z))
}

/// `addAnimalOutside(animal)`: at the door, whether it was inside or not.
fn outside(live: &LiveAnimals, hutch: &Hutch, chr: &LuaGameCharacterRef) -> LuaResult<()> {
    take_out(hutch, chr)?;
    let (x, y, z) = entry(hutch)?;
    settle::stand(chr, x as f32 + 0.5, y as f32 + 0.5, z as f32)?;
    settle::come_to_life(live, chr)
}

fn animal_arg(c: &NativeCall<'_>, i: usize) -> Option<LuaGameCharacterRef> {
    chr_from_value(&c.arg(i)).filter(|a| a.try_borrow().is_ok_and(|a| a.animal_fields().is_some()))
}

/// Out of the world, out of a hand: it is in the hutch now.
fn no_longer_elsewhere(live: &LiveAnimals, chr: &LuaGameCharacterRef) -> LuaResult<()> {
    let id = chr.try_borrow().map_err(|_| borrowed("IsoAnimal"))?.id;
    crate::bind_iso_animal::untie(chr)?;
    if live.by_id(id).is_some_and(|a| Rc::ptr_eq(&a, chr)) {
        live.leaves(id);
    }
    Ok(())
}

fn into_nest(live: &LiveAnimals, hutch: &Hutch, chr: &LuaGameCharacterRef) -> LuaResult<bool> {
    let nest = with_master(hutch, |m| m.nest_boxes.iter().position(|n| n.animal.is_none()))?;
    let Some(nest) = nest else { return Ok(false) };
    take_out(hutch, chr)?;
    let mut new = settle::disembody(chr)?;
    new.animal.nest_box = nest as i32;
    let saved = settle::record(live, &new)?;
    with_master(hutch, |m| m.nest_boxes[nest].animal = Some(saved))?;
    no_longer_elsewhere(live, chr)?;
    Ok(true)
}

// ---- eggs ----

/// The item Lua sees of an egg in a nest.
fn seen(hutch: &Hutch, egg: &SavedItem) -> Option<ItemRef> {
    let SavedItem::Item(egg) = egg else { return None };
    EGGS.with(|e| {
        let mut e = e.borrow_mut();
        e.retain(|s| s.hutch.strong_count() > 0);
        let known = e.iter().find(|s| is(hutch, &s.hutch) && s.egg.borrow().id == egg.id);
        if let Some(s) = known {
            return Some(s.egg.clone());
        }
        let item: ItemRef = Rc::new(RefCell::new(InventoryItem::clone(egg)));
        e.push(Seen { hutch: Rc::downgrade(hutch), egg: item.clone() });
        Some(item)
    })
}

fn egg_id(egg: &SavedItem) -> Option<i32> {
    match egg {
        SavedItem::Item(i) => Some(i.id),
        SavedItem::Raw(_) => None,
    }
}

fn eggs(hutch: &Hutch, nest: usize) -> LuaResult<Vec<SavedItem>> {
    with_master(hutch, |m| m.nest_boxes.get(nest).map(|n| n.eggs.clone()).unwrap_or_default())
}

/// Takes the egg with the item id `id` out of the nests that `which` lets.
fn take_egg(hutch: &Hutch, which: impl Fn(usize) -> bool, id: i32) -> LuaResult<Option<ItemRef>> {
    let egg = with_master(hutch, |m| {
        m.nest_boxes.iter_mut().enumerate().filter(|(i, _)| which(*i)).find_map(|(_, n)| {
            let at = n.eggs.iter().position(|e| egg_id(e) == Some(id))?;
            Some(n.eggs.remove(at))
        })
    })?;
    let item = egg.as_ref().and_then(|e| seen(hutch, e));
    EGGS.with(|e| e.borrow_mut().retain(|s| !(is(hutch, &s.hutch) && s.egg.borrow().id == id)));
    Ok(item)
}

fn put_egg(hutch: &Hutch, nest: usize, egg: &ItemRef) -> LuaResult<()> {
    let saved = SavedItem::Item(Box::new(egg.try_borrow().map_err(|_| borrowed("egg"))?.clone()));
    with_master(hutch, |m| {
        if let Some(n) = m.nest_boxes.get_mut(nest) {
            n.eggs.push(saved);
        }
    })?;
    EGGS.with(|e| e.borrow_mut().push(Seen { hutch: Rc::downgrade(hutch), egg: egg.clone() }));
    Ok(())
}

/// `replaceEgg(original, new)`: in the same place of the nest.
fn swap_egg(hutch: &Hutch, which: impl Fn(usize) -> bool, old: i32, new: &ItemRef) -> LuaResult<bool> {
    let saved = SavedItem::Item(Box::new(new.try_borrow().map_err(|_| borrowed("egg"))?.clone()));
    with_master(hutch, |m| {
        for (_, n) in m.nest_boxes.iter_mut().enumerate().filter(|(i, _)| which(*i)) {
            if let Some(egg) = n.eggs.iter_mut().find(|e| egg_id(e) == Some(old)) {
                *egg = saved;
                return true;
            }
        }
        false
    })
}

fn item_id(v: &Value) -> Option<i32> {
    crate::bind_items::item_arg_value(v).and_then(|i| i.try_borrow().ok().map(|i| i.id))
}

/// Every egg on the ground before the door.
fn drop_eggs(hutch: &Hutch) -> LuaResult<()> {
    let at = entry(hutch)?;
    let all = with_master(hutch, |m| m.nest_boxes.iter_mut().flat_map(|n| std::mem::take(&mut n.eggs)).collect::<Vec<_>>())?;
    for egg in all {
        if let Some(item) = seen(hutch, &egg) {
            let mut spot = || pz_core::random::next(80) as f32 / 100.0 + 0.1;
            crate::world_actions::place(at, &item, spot(), spot(), 0.0)?;
        }
    }
    EGGS.with(|e| e.borrow_mut().retain(|s| !is(hutch, &s.hutch)));
    Ok(())
}

/// `IsoHutch.NestBox`.
struct LuaNest {
    hutch: Hutch,
    index: usize,
}

impl LuaObject for LuaNest {
    fn class_name(&self) -> &str {
        NEST_CLASS
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

fn nest(c: &NativeCall<'_>) -> LuaResult<(Hutch, usize)> {
    let o = crate::expose::this::<LuaNest>(c)?;
    let n = o.as_any().downcast_ref::<LuaNest>().unwrap();
    Ok((n.hutch.clone(), n.index))
}

fn item_or_nil(item: Option<ItemRef>) -> Value {
    item.as_ref().map_or(Value::Nil, crate::bind_items::item_value)
}

fn register_nest(t: &mut Thread) {
    let n = expose_class(t, NEST_CLASS, None);
    n.method("getIndex", |c| {
        let (_, i) = nest(c)?;
        Ok(c.push(i as f64))
    });
    n.method("getEggsNb", |c| {
        let (hutch, i) = nest(c)?;
        Ok(c.push(eggs(&hutch, i)?.len() as f64))
    });
    n.method("getEgg", |c| {
        let (hutch, i) = nest(c)?;
        let at = int_arg(c, 1);
        let egg = usize::try_from(at).ok().and_then(|at| eggs(&hutch, i).ok()?.get(at).cloned());
        Ok(c.push(item_or_nil(egg.and_then(|e| seen(&hutch, &e)))))
    });
    n.method("addEgg", |c| {
        let (hutch, i) = nest(c)?;
        put_egg(&hutch, i, &crate::bind_items::item_arg(c, 1)?)?;
        Ok(0)
    });
    // By its place, and the egg is returned; or the egg, and whether it was
    // there.
    n.method("removeEgg", |c| {
        let (hutch, i) = nest(c)?;
        if let Some(id) = item_id(&c.arg(1)) {
            let there = take_egg(&hutch, |n| n == i, id)?.is_some();
            return Ok(c.push(there));
        }
        let at = int_arg(c, 1);
        let id = usize::try_from(at).ok().and_then(|at| eggs(&hutch, i).ok()?.get(at).and_then(egg_id));
        let egg = match id {
            Some(id) => take_egg(&hutch, |n| n == i, id)?,
            None => None,
        };
        Ok(c.push(item_or_nil(egg)))
    });
    n.method("replaceEgg", |c| {
        let (hutch, i) = nest(c)?;
        let (Some(old), Some(new)) = (item_id(&c.arg(1)), crate::bind_items::item_arg_value(&c.arg(2))) else {
            return Ok(c.push(false));
        };
        let done = swap_egg(&hutch, |n| n == i, old, &new)?;
        Ok(c.push(done))
    });
}

pub(super) fn register(t: &mut Thread) {
    register_nest(t);
    let class = expose_class(t, CLASS, Some(ISO_OBJECT));

    // ---- who is inside ----
    class.method("getAnimal", |c| {
        let (hutch, at) = (master(c)?, int_arg(c, 1));
        let Some(live) = live_animals::current() else { return Ok(c.push(Value::Nil)) };
        let animal = guest(&live, &hutch, Place::Inside(at))?;
        Ok(c.push(animal.as_ref().map_or(Value::Nil, character_value)))
    });
    class.method("getAnimalInNestBox", |c| {
        let (hutch, at) = (master(c)?, int_arg(c, 1));
        let (Some(live), Ok(at)) = (live_animals::current(), usize::try_from(at)) else { return Ok(c.push(Value::Nil)) };
        let animal = guest(&live, &hutch, Place::Nest(at))?;
        Ok(c.push(animal.as_ref().map_or(Value::Nil, character_value)))
    });
    class.method("getAnimalInside", |c| {
        let hutch = master(c)?;
        let Some(live) = live_animals::current() else { return Ok(c.push(Value::Nil)) };
        let mut places: Vec<i32> = with_master(&hutch, |m| m.animals.iter().map(|(p, _)| *p).collect())?;
        places.sort_unstable();
        let map = crate::bind_java_util::JavaMap::hash_map();
        for at in places {
            if let Some(a) = guest(&live, &hutch, Place::Inside(at))? {
                map.put(crate::bind_java_util::integer_value(at), character_value(&a));
            }
        }
        Ok(c.push(Value::Object(Rc::new(map))))
    });
    // The dead ones are still among the animals here: taken out, they are
    // the body on the ground.
    class.method("getDeadBody", |c| Ok(c.push(Value::Nil)));
    class.method("addAnimalInside", |c| {
        let hutch = master(c)?;
        let (Some(live), Some(a)) = (live_animals::current(), animal_arg(c, 1)) else { return Ok(c.push(false)) };
        take_out(&hutch, &a)?;
        let in_ = settle::go_in(&live, &hutch, &a)?;
        if in_ {
            no_longer_elsewhere(&live, &a)?;
        }
        Ok(c.push(in_))
    });
    class.method("addAnimalInNestBox", |c| {
        let hutch = master(c)?;
        let (Some(live), Some(a)) = (live_animals::current(), animal_arg(c, 1)) else { return Ok(c.push(false)) };
        let in_ = into_nest(&live, &hutch, &a)?;
        Ok(c.push(in_))
    });
    class.method("addAnimalOutside", |c| {
        let hutch = master(c)?;
        if let (Some(live), Some(a)) = (live_animals::current(), animal_arg(c, 1)) {
            outside(&live, &hutch, &a)?;
        }
        Ok(0)
    });
    for name in ["removeAnimal", "tryFindAndRemoveAnimalFromNestBox"] {
        class.method(name, |c| {
            let hutch = master(c)?;
            if let Some(a) = animal_arg(c, 1) {
                take_out(&hutch, &a)?;
            }
            Ok(0)
        });
    }
    class.method("tryRemoveAnimalFromWorld", |c| {
        if let (Some(live), Some(a)) = (live_animals::current(), animal_arg(c, 1)) {
            no_longer_elsewhere(&live, &a)?;
        }
        Ok(0)
    });
    class.method("killAnimal", |c| {
        let hutch = master(c)?;
        let Some(a) = animal_arg(c, 1) else { return Ok(0) };
        let place = place_of(&hutch, &a)?;
        a.try_borrow_mut().map_err(|_| borrowed("IsoAnimal"))?.health = 0.0;
        with_master(&hutch, |m| match place {
            Some(Place::Inside(at)) => {
                m.animals.iter_mut().filter(|(p, _)| *p == at).for_each(|(_, a)| a.health = 0.0);
            }
            Some(Place::Nest(i)) => {
                if let Some(a) = m.nest_boxes[i].animal.as_mut() {
                    a.health = 0.0;
                }
            }
            None => (),
        })?;
        Ok(0)
    });
    class.method("releaseAllAnimals", |c| {
        release_all(&master(c)?)?;
        Ok(0)
    });

    // ---- the nests ----
    class.method("getNestBox", |c| {
        let (hutch, i) = (master(c)?, int_arg(c, 1));
        let there = with_master(&hutch, |m| usize::try_from(i).is_ok_and(|i| i < m.nest_boxes.len()))?;
        if !there {
            return Ok(c.push(Value::Nil));
        }
        Ok(c.push(Value::Object(Rc::new(LuaNest { hutch, index: i as usize }))))
    });
    for name in ["addEgg", "addMetaEgg"] {
        class.method(name, |c| {
            let hutch = master(c)?;
            let (Some(live), Some(a)) = (live_animals::current(), animal_arg(c, 1)) else { return Ok(c.push(false)) };
            let mut new = settle::disembody(&a)?;
            let laid = settle::lay(&live, &hutch, &mut new.animal)?;
            if let Some(f) = a.try_borrow_mut().map_err(|_| borrowed("IsoAnimal"))?.animal_fields_mut() {
                f.animal.data.clutch_size = new.animal.data.clutch_size;
            }
            Ok(c.push(laid))
        });
    }
    class.method("removeEgg", |c| {
        let hutch = master(c)?;
        if let Some(id) = item_id(&c.arg(1)) {
            take_egg(&hutch, |_| true, id)?;
        }
        Ok(0)
    });
    class.method("replaceEgg", |c| {
        let hutch = master(c)?;
        if let (Some(old), Some(new)) = (item_id(&c.arg(1)), crate::bind_items::item_arg_value(&c.arg(2))) {
            swap_egg(&hutch, |_| true, old, &new)?;
        }
        Ok(0)
    });
    class.method("dropAllEggs", |c| {
        drop_eggs(&master(c)?)?;
        Ok(0)
    });
    class.method("haveRoomForNewEggs", |c| {
        let hutch = master(c)?;
        let room = with_master(&hutch, |m| m.nest_boxes.iter().any(|n| n.eggs.len() < settle::EGGS_PER_NEST))?;
        Ok(c.push(room))
    });

    // ---- the hutch itself ----
    class.method("getEntrySq", |c| {
        let (x, y, z) = entry(&master(c)?)?;
        Ok(c.push(crate::bind_world::square_value(x, y, z)))
    });
    class.method("haveEggHatchDoor", |c| {
        let hutch = master(c)?;
        let def = definition(c.thread, &hutch)?;
        Ok(c.push(def.get_str("eggHatchDoors").as_table().is_some_and(|t| !t.entries().is_empty())))
    });
    for (name, both) in [("isAllDoorClosed", true), ("isEggHatchDoorClosed", false)] {
        class.method(name, move |c| {
            let hutch = master(c)?;
            let (open, hatch) = with_master(&hutch, |m| (m.open, m.open_egg_hatch))?;
            Ok(c.push(!hatch && !(both && open)))
        });
    }
    class.method("isOwner", |c| {
        let slave = in_hutch(&receiver_object(c)?, |h, _| h.linked_x > 0 && h.linked_y > 0)?;
        Ok(c.push(!slave))
    });
    class.method("getAllHutchObjects", |c| {
        let all = all_parts(&master(c)?)?;
        let all = all.iter().map(object_value).collect::<LuaResult<Vec<_>>>()?;
        Ok(c.push(crate::bind_java_util::list_value(all)))
    });
    // What was in it stays before its door.
    class.method("removeHutch", |c| {
        let hutch = master(c)?;
        release_all(&hutch)?;
        drop_eggs(&hutch)?;
        let parts = all_parts(&hutch)?;
        unregister_master(&hutch)?;
        for part in parts {
            let pos = coordinate(&part)?;
            apply_tile(c.thread, pos, PlacedTile::Remove { object: part, transmit: false, safe: Some(false) })?;
        }
        Ok(0)
    });
    class.method("reforceUpdate", |_| {
        if let Some(live) = live_animals::current() {
            live.hutch_hour.set(-1);
        }
        Ok(0)
    });
}

fn release_all(hutch: &Hutch) -> LuaResult<()> {
    let Some(live) = live_animals::current() else { return Ok(()) };
    let places: Vec<Place> = with_master(hutch, |m| {
        let inside = m.animals.iter().map(|(p, _)| Place::Inside(*p));
        let nests = m.nest_boxes.iter().enumerate().filter(|(_, n)| n.animal.is_some()).map(|(i, _)| Place::Nest(i));
        inside.chain(nests).collect()
    })?;
    for place in places {
        if let Some(a) = guest(&live, hutch, place)? {
            outside(&live, hutch, &a)?;
        }
    }
    Ok(())
}

/// The hutch and its other squares.
fn all_parts(hutch: &Hutch) -> LuaResult<Vec<Hutch>> {
    let (x, y, z) = coordinate(hutch)?;
    let mut all = vec![hutch.clone()];
    // The largest of the game is within these squares.
    for pos in (-8..=8).flat_map(|dx| (-8..=8).flat_map(move |dy| (0..=1).map(move |dz| (x + dx, y + dy, z + dz)))) {
        for part in parts_at(pos)? {
            let ours = in_hutch(&part, |h, _| (h.linked_x, h.linked_y, h.linked_z) == (x, y, z))?;
            if ours && !Rc::ptr_eq(&part, hutch) {
                all.push(part);
            }
        }
    }
    Ok(all)
}
