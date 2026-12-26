//! What the animals did, applied to the world once nobody of it is
//! borrowed: births, eaten items, troughs, eggs and hutches.

use std::cell::RefCell;
use std::rc::Rc;

use pz_characters::character::animal::CtxClock;
use pz_characters::character::fire::CtxRand;
use pz_characters::character::SimContext;
use pz_characters::pz_animals::{
    save::gene_to_saved, Animal, AnimalCtx, AnimalEnv, AnimalGene, NewAnimal,
};
use pz_inventory::saved::SavedItem;
use pz_inventory::shared::{self, ItemRef};
use pz_kahlua::{LuaError, LuaResult, Thread, Value};
use pz_world::objects::HutchMaster;
use pz_world::save::animal::IsoAnimal;
use pz_world::IsoObjectRef;
use pz_world_states::AnimalSurroundings;

use super::view::{self, AnimalView};
use super::{LiveAnimals, Todo};
use crate::bind_character_sim::{LuaGameCharacter, LuaGameCharacterRef};
use crate::bind_characters::shared_characters;
use crate::bind_world_object::{borrowed, hutch, trough};

/// How many eggs a nest holds.
pub const EGGS_PER_NEST: usize = 10;

/// `me` for the animal at place `n` of a hutch, which no character has.
const IN_HUTCH: i32 = i32::MIN;

pub fn saved_gene(gene: &AnimalGene) -> pz_inventory::item::AnimalGene {
    gene_to_saved(gene)
}

fn java(e: pz_characters::pz_animals::JavaException) -> LuaError {
    LuaError::runtime(format!("java.lang.{}", e.0))
}

/// The character of an animal made outside the world (a birth, a herd that
/// arrives, a save). It is not in the world yet: see [`LiveAnimals::enters`].
pub fn embody(live: &LiveAnimals, new: NewAnimal, id: i32) -> LuaResult<LuaGameCharacterRef> {
    let sm = crate::bind_registry::shared_script_manager();
    let chars = shared_characters();
    let mut c = LuaGameCharacter::new_animal(&sm, &mut chars.borrow_mut())
        .map_err(|e| LuaError::runtime(e.to_string()))?;
    c.id = id;
    let kind = new.animal.animal_type.clone();
    if let Some(f) = c.animal_fields_mut() {
        f.construction = new.chr.construction;
        f.animal = new.animal;
        super::define(f, &live.defs);
        if !f.initialized {
            return Err(LuaError::runtime(format!("no definition for the animal {kind:?}")));
        }
    }
    c.apply_animal_character_values(&chars.borrow(), &new.chr);
    crate::bind_states::with_state_registry(|registry| {
        c.animal_character_init(registry, &mut live.groups.borrow_mut())
    });
    c.path.current_square = Some((new.chr.x.floor() as i32, new.chr.y.floor() as i32, new.chr.z.floor() as i32));
    Ok(Rc::new(RefCell::new(c)))
}

/// Puts the character of an animal at a place, still.
pub fn stand(animal: &LuaGameCharacterRef, x: f32, y: f32, z: f32) -> LuaResult<()> {
    let mut a = animal.try_borrow_mut().map_err(|_| borrowed("IsoAnimal"))?;
    a.vars.x = x;
    a.vars.y = y;
    a.vars.z = z;
    a.vars.last_x = x;
    a.vars.last_y = y;
    a.vars.last_z = z;
    a.vars.next_x = x;
    a.vars.next_y = y;
    a.path.current_square = Some((x.floor() as i32, y.floor() as i32, z.floor() as i32));
    Ok(())
}

/// `addToWorld()` of an animal Lua made or carried: it lives where it
/// stands.
pub fn come_to_life(live: &LiveAnimals, animal: &LuaGameCharacterRef) -> LuaResult<()> {
    {
        let mut a = animal.try_borrow_mut().map_err(|_| borrowed("IsoAnimal"))?;
        if live.list().iter().any(|l| Rc::ptr_eq(l, animal)) {
            return Ok(());
        }
        let Some(f) = a.animal_fields_mut() else { return Ok(()) };
        if !super::define(f, &live.defs) {
            return Ok(());
        }
        f.animal.held_by = None;
        f.animal.hutch = None;
        f.animal.d_zone = None;
        f.animal.zone_check_timer = 0.0;
        crate::bind_states::with_state_registry(|registry| {
            a.animal_character_init(registry, &mut live.groups.borrow_mut())
        });
        if a.id == 0 || live.by_id(a.id).is_some() {
            a.id = live.next_id();
        }
        let square = (a.vars.x.floor() as i32, a.vars.y.floor() as i32, a.vars.z.floor() as i32);
        a.path.current_square = Some(square);
    }
    live.enters(animal.clone());
    Ok(())
}

/// The butcher's hook on a square.
pub fn hook_at((x, y, z): (i32, i32, i32)) -> Option<IsoObjectRef> {
    crate::bind_world::look_at_world(|w| {
        let square = w.cell.as_ref()?.get_grid_square(x, y, z)?;
        let square = square.try_borrow().ok()?;
        let is_hook = |o: &pz_world::IsoObjectRef| {
            o.try_borrow().is_ok_and(|o| matches!(o.kind, pz_world::ObjectKind::ButcherHook))
        };
        let hook = square.objects.iter().map(|o| o.ref_handle()).find(is_hook);
        hook
    })
}

/// An animal of the world as it is outside of it.
pub fn disembody(animal: &LuaGameCharacterRef) -> LuaResult<NewAnimal> {
    let a = animal.try_borrow().map_err(|_| borrowed("IsoAnimal"))?;
    let chars = shared_characters();
    let chr = a.animal_character_values(&chars.borrow());
    match (a.animal_fields(), chr) {
        (Some(f), Some(chr)) => Ok(NewAnimal { animal: f.animal.clone(), chr }),
        _ => Err(LuaError::runtime("expected an animal")),
    }
}

/// Runs `f` with the animal logic's environment, over the loaded world as
/// the animal `me` sees it. `None` without a world.
pub fn with_env<R>(
    live: &LiveAnimals,
    me: i32,
    at: Option<(i32, i32, i32)>,
    f: impl FnOnce(&mut AnimalEnv<'_>) -> R,
) -> LuaResult<Option<R>> {
    let ctx = crate::bind_character_sim::current_sim_context();
    let ctx: &dyn SimContext = &*ctx;
    let stat_defs = {
        let chars = shared_characters();
        let chars = chars.borrow();
        pz_characters::character::animal::ordered_stat_decls(&chars.sim.character_stats)
            .map_err(|e| LuaError::runtime(e.to_string()))?
    };
    let manager = crate::bind_sprites::manager()?;
    let mut sprites = manager.try_borrow_mut().map_err(|_| borrowed("IsoSpriteManager"))?;
    crate::bind_world::with_world_state_cell(|w| {
        let mut w = w.try_borrow_mut().map_err(|_| borrowed("IsoWorld"))?;
        let state = &mut *w;
        let (Some(cell), Some(meta)) = (state.cell.as_mut(), state.meta_grid.as_ref()) else { return Ok(None) };
        let around = AnimalSurroundings { cell, meta, sprites: &mut sprites, characters: None, actor: None };
        let mut world = AnimalView::new(live, around, me, at);
        let (clock, sandbox) = (CtxClock(ctx), ctx.animal_sandbox());
        Ok(Some(f(&mut AnimalEnv {
            ctx: AnimalCtx { defs: &live.defs, clock: &clock, sandbox: &sandbox },
            rand: &mut CtxRand(ctx),
            world: &mut world,
            stat_defs,
            patience_range: (LuaGameCharacter::PATIENCE_MIN, LuaGameCharacter::PATIENCE_MAX),
        })))
    })
}

/// The saved form of an animal, as a hutch, a trailer or a hand keeps it.
pub fn record(live: &LiveAnimals, new: &NewAnimal) -> LuaResult<IsoAnimal> {
    let ctx = crate::bind_character_sim::current_sim_context();
    let (clock, sandbox) = (CtxClock(&*ctx), ctx.animal_sandbox());
    let mother = Some(new.animal.mother_id).filter(|m| *m > 0);
    let ctx = AnimalCtx { defs: &live.defs, clock: &clock, sandbox: &sandbox };
    new.animal.to_saved(&new.chr, ctx, mother).map_err(java)
}

/// The animal of a saved form.
pub fn recall(live: &LiveAnimals, saved: &IsoAnimal) -> LuaResult<Option<NewAnimal>> {
    with_env(live, IN_HUTCH, None, |env| Animal::from_saved(saved, env))?.transpose().map_err(java)
}

/// Does what the animals left to do.
pub fn settle(thread: &mut Thread, live: &LiveAnimals) {
    // What is done here may leave more to do.
    for _ in 0..4 {
        let todo = std::mem::take(&mut *live.todo.borrow_mut());
        if todo.is_empty() {
            break;
        }
        for t in todo {
            if let Err(e) = one(thread, live, t) {
                (thread.log)(&format!("animals: {e}"));
            }
        }
    }
    live.eaten.borrow_mut().clear();
    live.made.borrow_mut().clear();
}

fn one(thread: &mut Thread, live: &LiveAnimals, todo: Todo) -> LuaResult<()> {
    match todo {
        Todo::Arrives { id, animal, vehicle, replaces } => {
            let old = replaces.and_then(|id| live.leaves(id));
            let new = embody(live, *animal, id)?;
            if let Some(old) = &old {
                take_the_place_of(&new, old);
            }
            live.enters(new);
            if let Some(v) = vehicle {
                live.vehicles.borrow_mut().insert(id, v);
            }
        }
        Todo::Leaves(id) => {
            live.leaves(id);
        }
        Todo::Drop { square, item, x, y, z } => {
            crate::bind_items::initialise_item(thread, &item);
            crate::world_actions::place(square, &item, x, y, z)?;
        }
        Todo::Eaten { item, on_ground } => eaten(thread, &item, on_ground)?,
        Todo::TroughChanged { trough, .. } => trough_changed(thread, &trough)?,
        Todo::EnterHutch { hutch, animal } => {
            let Some(a) = live.leaves(animal) else { return Ok(()) };
            if !go_in(live, &hutch, &a)? {
                live.enters(a);
            }
        }
        Todo::LayInNest { hutch, animal } => {
            let Some(a) = live.by_id(animal) else { return Ok(()) };
            let mut new = disembody(&a)?;
            lay(live, &hutch, &mut new.animal)?;
            let mut a = a.try_borrow_mut().map_err(|_| borrowed("IsoAnimal"))?;
            if let Some(f) = a.animal_fields_mut() {
                f.animal.data.clutch_size = new.animal.data.clutch_size;
            }
        }
        Todo::ToggleHutch(hutch) => hutch::toggle_door(thread, &hutch)?,
        // Inside, [`hutch_hour`] sees to it.
        Todo::DiesInHutch { animal, .. } => {
            if let Some(a) = live.by_id(animal) {
                a.try_borrow_mut().map_err(|_| borrowed("IsoAnimal"))?.health = 0.0;
            }
        }
        Todo::GrassGone((x, y, z)) => {
            let square = crate::bind_world::square_value(x, y, z);
            if !square.is_nil() {
                let remove = thread.table_get(&square, &Value::str("removeGrass"))?;
                thread.call1(&remove, &[square])?;
            }
        }
        Todo::OffTheLeash { animal, .. } => {
            if let Some(a) = live.by_id(animal) {
                if let Some(f) = a.try_borrow_mut().map_err(|_| borrowed("IsoAnimal"))?.animal_fields_mut() {
                    f.animal.data.attached_player = None;
                }
            }
        }
        Todo::BackOnHook { square: (x, y, z), animal } => {
            if let Some(hung) = live.by_id(animal) {
                let mut a = hung.try_borrow_mut().map_err(|_| borrowed("IsoAnimal"))?;
                if let Some(f) = a.animal_fields_mut() {
                    f.animal.hook = Some((x, y, z));
                    f.animal.on_hook = true;
                }
                a.set_var_bool("onhook", true);
                drop(a);
                if let Some(hook) = hook_at((x, y, z)) {
                    crate::bind_world_object::butcher_tracks::hang(&hook, Some(&hung));
                }
            }
        }
    }
    Ok(())
}

/// The grown form stands where the young one stood.
fn take_the_place_of(new: &LuaGameCharacterRef, old: &LuaGameCharacterRef) {
    let (Ok(mut n), Ok(o)) = (new.try_borrow_mut(), old.try_borrow()) else { return };
    let (x, y, z) = (o.vars.x, o.vars.y, o.vars.z);
    n.vars.x = x;
    n.vars.y = y;
    n.vars.z = z;
    n.vars.last_x = x;
    n.vars.last_y = y;
    n.vars.last_z = z;
    n.vars.next_x = x;
    n.vars.next_y = y;
    n.vars.dir = o.vars.dir;
    n.path.current_square = o.path.current_square;
}

fn eaten(thread: &mut Thread, item: &ItemRef, on_ground: Option<IsoObjectRef>) -> LuaResult<()> {
    if let Some(object) = on_ground {
        if let Some(pos) = view::position(&object) {
            let gone = crate::bind_map_objects::PlacedTile::Remove { object, transmit: false, safe: Some(false) };
            crate::bind_map_objects::apply_tile(thread, pos, gone)?;
        }
        return Ok(());
    }
    let Some(container) = shared::container_of(item) else { return Ok(()) };
    shared::remove_item(&container, item);
    let parent = {
        let mut c = container.try_borrow_mut().map_err(|_| borrowed("ItemContainer"))?;
        c.draw_dirty = true;
        c.dirty = true;
        crate::bind_item_container::parent_of(&c)
    };
    if let Some(object) = crate::bind_world_object::object_from_value(&parent).map(|o| o.object.clone()) {
        if matches!(object.try_borrow().map_err(|_| borrowed("trough"))?.kind, pz_world::ObjectKind::FeedingTrough(_)) {
            trough_changed(thread, &object)?;
        }
    }
    Ok(())
}

/// The trough shows what is left in it and Lua's farm hears of it.
fn trough_changed(thread: &mut Thread, object: &IsoObjectRef) -> LuaResult<()> {
    let object = trough::master(object)?.unwrap_or_else(|| object.clone());
    trough::check_container(thread, &object)?;
    trough::overlay(&object, true)?;
    trough::notify_global(thread, &object)
}

// ---- hutches ----

/// The first free place of a hutch, the one the animal prefers if it can.
fn free_place(m: &HutchMaster, preferred: i32, max: i32) -> Option<i32> {
    let free = |p: &i32| !m.animals.iter().any(|(at, _)| at == p);
    Some(preferred).filter(|p| (0..max).contains(p)).filter(free).or_else(|| (0..max).find(free))
}

/// `addAnimalInside(animal)`: whether there was room.
pub fn go_in(live: &LiveAnimals, hutch: &IsoObjectRef, animal: &LuaGameCharacterRef) -> LuaResult<bool> {
    let max = hutch::number(hutch, "maxAnimals");
    let mut new = disembody(animal)?;
    let preferred = new.animal.data.preferred_hutch_position;
    let Some(place) = view::with_hutch(hutch, |m, _| free_place(m, preferred, max)).flatten() else {
        return Ok(false);
    };
    new.animal.data.hutch_position = place;
    new.animal.data.preferred_hutch_position = place;
    let saved = record(live, &new)?;
    view::with_hutch(hutch, |m, _| m.animals.push((place, saved)));
    Ok(true)
}

/// `releaseAnimal`: the animal at `place` comes out of the door.
pub fn come_out(
    live: &LiveAnimals,
    hutch: &IsoObjectRef,
    place: i32,
    id: i32,
) -> LuaResult<Option<LuaGameCharacterRef>> {
    let Some((x, y, z)) = view::position(hutch) else { return Ok(None) };
    let (dx, dy) = (hutch::number(hutch, "enterSpotX"), hutch::number(hutch, "enterSpotY"));
    let taken = view::with_hutch(hutch, |m, _| {
        let i = m.animals.iter().position(|(p, _)| *p == place)?;
        Some(m.animals.remove(i).1)
    });
    let Some(saved) = taken.flatten() else { return Ok(None) };
    let Some(mut new) = recall(live, &saved)? else { return Ok(None) };
    new.animal.data.hutch_position = -1;
    new.animal.hutch = None;
    new.chr.x = (x + dx) as f32 + 0.5;
    new.chr.y = (y + dy) as f32 + 0.5;
    new.chr.z = z as f32;
    let animal = embody(live, new, id)?;
    live.enters(animal.clone());
    Ok(Some(animal))
}

/// An egg in the first nest with room for it. Whether there was one.
pub(crate) fn lay(live: &LiveAnimals, hutch: &IsoObjectRef, animal: &mut Animal) -> LuaResult<bool> {
    let room = |m: &HutchMaster| m.nest_boxes.iter().position(|b| b.eggs.len() < EGGS_PER_NEST);
    let Some(nest) = view::with_hutch(hutch, |m, _| room(m)).flatten() else { return Ok(false) };
    let egg = with_env(live, IN_HUTCH, None, |env| animal.create_egg(env))?.transpose().map_err(java)?.flatten();
    let Some(egg) = egg.and_then(|e| live.item(e)) else { return Ok(false) };
    let egg = egg.try_borrow().map_err(|_| borrowed("egg"))?.clone();
    view::with_hutch(hutch, |m, _| m.nest_boxes[nest].eggs.push(SavedItem::Item(Box::new(egg))));
    Ok(true)
}

/// `IsoHutch.update()`, once an hour of the game: the animals inside grow,
/// lay and dirty it, and in the morning, with the door open, they come out.
/// `ids` gives the character ids of the ones that do.
pub fn hutch_hour(
    thread: &mut Thread,
    live: &LiveAnimals,
    hutches: &[IsoObjectRef],
    mut ids: impl FnMut() -> i32,
) {
    let ctx = crate::bind_character_sim::current_sim_context();
    let hour = pz_characters::pz_animals::AnimalClock::hour(&CtxClock(&*ctx));
    if live.hutch_hour.replace(hour) == hour {
        return;
    }
    for hutch in hutches {
        if let Err(e) = one_hutch(live, hutch, hour, &mut ids) {
            (thread.log)(&format!("hutch: {e}"));
        }
    }
}

fn one_hutch(
    live: &LiveAnimals,
    hutch: &IsoObjectRef,
    hour: i32,
    ids: &mut dyn FnMut() -> i32,
) -> LuaResult<()> {
    let Some((open, inside)) = view::with_hutch(hutch, |m, _| (m.open, m.animals.clone())) else { return Ok(()) };
    let handle = live.object_handle(hutch);
    let at = view::position(hutch);
    for (place, saved) in inside {
        if saved.health <= 0.0 {
            continue;
        }
        let Some(mut new) = recall(live, &saved)? else { return Ok(()) };
        new.animal.hutch = Some(handle);
        let me = IN_HUTCH + 1 + place;
        with_env(live, me, at, |env| {
            let NewAnimal { animal, chr } = &mut new;
            animal.data_hour_grow(false, chr, env)?;
            if hour == 0 {
                animal.data_grow_up(false, chr, env)?;
            }
            let now = env.ctx.clock.calendar_millis();
            animal.data_check_eggs(now, false, chr, env)
        })?
        .transpose()
        .map_err(java)?;
        // What it did that is about itself; the rest waits its turn.
        let mut mine = Vec::new();
        live.todo.borrow_mut().retain_mut(|t| {
            let own = match t {
                Todo::LayInNest { animal, .. } | Todo::DiesInHutch { animal, .. } => *animal == me,
                Todo::Arrives { replaces, .. } => *replaces == Some(me),
                _ => false,
            };
            if own {
                mine.push(std::mem::replace(t, Todo::Leaves(me)));
            }
            !own
        });
        for t in mine {
            match t {
                Todo::LayInNest { .. } => {
                    lay(live, hutch, &mut new.animal)?;
                }
                Todo::DiesInHutch { .. } => new.chr.health = 0.0,
                Todo::Arrives { animal, .. } => new = *animal,
                _ => (),
            }
        }
        new.animal.hutch = None;
        new.animal.data.hutch_position = place;
        let grown = record(live, &new)?;
        // How much is our own measure: a full henhouse is dirty in a week.
        let dirt = new.animal.data.size.max(0.2) * 0.5;
        view::with_hutch(hutch, |m, _| {
            m.hutch_dirt = (m.hutch_dirt + dirt).min(100.0);
            if let Some((_, a)) = m.animals.iter_mut().find(|(p, _)| *p == place) {
                *a = grown;
            }
        });
        let def = new.animal.animal_type.as_deref().and_then(|t| live.defs.def(t));
        if open && new.chr.health > 0.0 && def.is_some_and(|d| !d.is_inside_hutch_time(hour)) {
            come_out(live, hutch, place, ids())?;
        }
    }
    Ok(())
}
