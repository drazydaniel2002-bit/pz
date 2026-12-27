//! Zombies and corpses Lua makes: `createZombie`, `addZombiesInOutfit`, the
//! area and building ones, `spawnHorde` and `IsoDeadBody.new`.
//!
//! The horde is the engine's plain list ([`crate::zombies_at_hand`]). What
//! Lua makes is a whole zombie from the first moment, as the script goes on
//! to dress it and comb it in its next lines; it waits here until that call
//! ends, when the engine takes it into the list ([`take`]). The Lua object
//! stays the same.

use std::cell::RefCell;
use std::rc::Rc;

use pz_characters::character::zombie::ZombieSpawn;
use pz_characters::character::GameCharacter;
use pz_characters::survivor::SurvivorDesc;
use pz_kahlua::{LuaError, LuaResult, NativeCall, Thread, Value};
use pz_world::IsoDirections;

use crate::bind_character_sim::{character_value, chr_from_value, LuaGameCharacter, LuaGameCharacterRef};
use crate::bind_characters::{shared_characters, LuaItem};
use crate::bind_java_util::JavaList;
use crate::bind_registry::shared_script_manager;
use crate::expose::{bool_arg, expose_class, str_arg};

/// The clothes a zombie is asked to put on.
pub enum Dress<'a> {
    /// `dressInPersistentOutfit(name)`: with its dirt, blood and weapons.
    Persistent(&'a str),
    /// `dressInNamedOutfit(name)`: the clothes alone.
    Named(&'a str),
    /// `dressInRandomOutfit()`: what people wore where it stands.
    Random,
}

/// The engine's wardrobe: it knows the zones of the map and the sandbox.
pub type Dresser = fn(&Thread, &mut LuaGameCharacter, Dress<'_>) -> Result<(), String>;

#[derive(Default)]
struct Waiting {
    made: Vec<LuaGameCharacterRef>,
    gone: Vec<LuaGameCharacterRef>,
    dresser: Option<Dresser>,
}

thread_local! {
    static WAITING: RefCell<Waiting> = RefCell::new(Waiting::default());
}

pub fn install_dresser(dresser: Dresser) {
    WAITING.with(|w| w.borrow_mut().dresser = Some(dresser));
}

pub(crate) fn reset_session_handles() {
    WAITING.with(|w| {
        let mut w = w.borrow_mut();
        w.made.clear();
        w.gone.clear();
    });
}

/// What Lua did since the last time: the zombies it made and the ids of the
/// ones of the list it took off the world.
pub fn take() -> (Vec<LuaGameCharacterRef>, Vec<i32>) {
    let (made, gone) = WAITING.with(|w| {
        let mut w = w.borrow_mut();
        (std::mem::take(&mut w.made), std::mem::take(&mut w.gone))
    });
    let left = |z: &LuaGameCharacterRef| gone.iter().any(|g| Rc::ptr_eq(g, z));
    let ids = gone.iter().filter_map(|z| z.try_borrow().ok().map(|z| z.id)).filter(|id| *id != 0).collect();
    (made.into_iter().filter(|z| !left(z)).collect(), ids)
}

/// `chr.removeFromWorld()`.
fn leave(chr: LuaGameCharacterRef) {
    WAITING.with(|w| {
        let mut w = w.borrow_mut();
        if !w.gone.iter().any(|g| Rc::ptr_eq(g, &chr)) {
            w.gone.push(chr);
        }
    });
}

fn dress(thread: &Thread, chr: &LuaGameCharacterRef, what: Dress<'_>) {
    let Some(dresser) = WAITING.with(|w| w.borrow().dresser) else { return };
    let done = match chr.try_borrow_mut() {
        Ok(mut chr) => dresser(thread, &mut chr, what),
        Err(_) => Err("the zombie is being changed".into()),
    };
    if let Err(e) = done {
        eprintln!("A zombie Lua made could not dress: {e}");
    }
}

/// The zombie a script asks for.
#[derive(Default)]
pub(crate) struct Order<'a> {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub descriptor: Option<(Rc<RefCell<SurvivorDesc<LuaItem>>>, i32)>,
    pub dir: Option<IsoDirections>,
    pub female: Option<bool>,
    pub outfit: Option<&'a str>,
    pub health: Option<f32>,
}

/// Whether something can stand there: the square is loaded, or there is no
/// map at all (the menu, a test).
fn somewhere(x: f32, y: f32, z: f32) -> bool {
    crate::bind_world::try_with_world_read(|w| {
        let square = |c: &pz_world::IsoCell| c.get_grid_square(x.floor() as i32, y.floor() as i32, z.floor() as i32);
        Ok(w.cell.as_ref().is_none_or(|c| square(c).is_some()))
    })
    .unwrap_or(false)
}

/// Makes the zombie; it enters the world when the running call ends. `None`
/// where the map is not loaded.
pub(crate) fn make(thread: &Thread, order: Order<'_>) -> LuaResult<Option<LuaGameCharacterRef>> {
    let Order { x, y, z, .. } = order;
    if !somewhere(x, y, z) {
        return Ok(None);
    }
    let made = body(&order)?;
    WAITING.with(|w| w.borrow_mut().made.push(made.clone()));
    if let Some(outfit) = order.outfit {
        dress(thread, &made, Dress::Persistent(outfit));
    }
    if let Some(health) = order.health {
        made.borrow_mut().health = health;
    }
    Ok(Some(made))
}

/// The zombie alone, which never enters the world.
pub(crate) fn body(order: &Order<'_>) -> LuaResult<LuaGameCharacterRef> {
    let sm = shared_script_manager();
    let chars = shared_characters();
    let ctx = crate::bind_character_sim::current_sim_context();
    let mut create_survivor = || {
        let mut chars = chars.borrow_mut();
        let mut d = SurvivorDesc::<LuaItem>::new(&mut chars, &sm)?;
        if let Some(female) = order.female {
            d.set_female(female);
        }
        Ok(Rc::new(RefCell::new(d)))
    };
    let spawn = ZombieSpawn { descriptor: order.descriptor.clone(), create_survivor: &mut create_survivor };
    let mut zombie = GameCharacter::new_zombie(&sm, &*ctx, spawn)
        .map_err(|e| LuaError::runtime(format!("a zombie could not be made: {e}")))?;
    zombie.pop_set_position(order.x, order.y);
    zombie.vars.z = order.z;
    zombie.vars.last_z = order.z;
    zombie.path.current_square = Some((order.x.floor() as i32, order.y.floor() as i32, order.z.floor() as i32));
    zombie.vars.target = None;
    zombie.vars.time_since_seen_flesh = 100_000.0;
    zombie.zombie.dress_in_random_outfit = order.outfit.is_none();
    if let Some(dir) = order.dir {
        zombie.set_forward_iso_direction(dir);
    }
    if let Some(female) = order.female {
        zombie.set_female_etc(female);
    }
    Ok(Rc::new(RefCell::new(zombie)))
}

/// Several at once: `places` says where the `i`th goes and `chance` how
/// many of a hundred are women.
pub(crate) fn several(
    thread: &Thread,
    total: usize,
    outfit: Option<&str>,
    chance: Option<i32>,
    health: Option<f32>,
    places: impl Fn(usize) -> (f32, f32, f32),
) -> LuaResult<Vec<LuaGameCharacterRef>> {
    let mut made = Vec::with_capacity(total.min(4096));
    for i in 0..total {
        let (x, y, z) = places(i);
        let female = chance.map(|chance| pz_core::random::next(100) < chance);
        let order = Order { x, y, z, female, outfit, health, ..Default::default() };
        made.extend(make(thread, order)?);
    }
    Ok(made)
}

/// The `ArrayList<IsoZombie>` those globals return.
pub(crate) fn list(made: &[LuaGameCharacterRef]) -> Value {
    Value::Object(Rc::new(JavaList::new(made.iter().map(character_value).collect())))
}

fn zombie(c: &NativeCall<'_>, i: usize) -> LuaResult<LuaGameCharacterRef> {
    chr_from_value(&c.arg(i)).ok_or_else(|| LuaError::runtime("Expected an IsoZombie"))
}

/// `new IsoDeadBody(chr, wasCorpseAlready[, addToSquareAndWorld])`: the
/// character becomes the corpse where it is, and leaves the world if it is a
/// zombie.
fn new_dead_body(c: &mut NativeCall<'_>) -> LuaResult<usize> {
    let chr = zombie(c, 0)?;
    let onto_the_map = c.nargs() < 3 || bool_arg(c, 2);
    let death_time = crate::bind_climate::shared_game_time().borrow().world_age_hours() as f32;
    let mut made = None;
    let done = chr
        .try_borrow_mut()
        .map_err(|_| crate::bind_world_object::borrowed("the character that becomes a corpse"))?
        .become_dead_body(death_time, |body| {
            let at = (body.base.x.floor() as i32, body.base.y.floor() as i32, body.base.z.floor() as i32);
            let body = Rc::new(RefCell::new(body));
            made = Some(body.clone());
            !onto_the_map || put_down(at, &body)
        });
    done.map_err(|e| LuaError::runtime(format!("IsoDeadBody: {e}")))?;
    let Some(body) = made else { return Ok(c.push(Value::Nil)) };
    if chr.borrow().is_zombie() {
        leave(chr);
    }
    let value = crate::bind_dead_body::dead_body_value(&body);
    if onto_the_map {
        crate::bind_character_sim::fire_event(c.thread, "OnContainerUpdate", std::slice::from_ref(&value));
        crate::bind_character_sim::fire_event(c.thread, "OnDeadBodySpawn", std::slice::from_ref(&value));
    }
    Ok(c.push(value))
}

/// The corpse on its square, counted for the smell and the flies.
fn put_down((x, y, z): (i32, i32, i32), body: &pz_world::save::visual::DeadBodyRef) -> bool {
    crate::bind_world::with_world_state_cell(|w| {
        let Ok(mut w) = w.try_borrow_mut() else { return false };
        let w = &mut *w;
        let (Some(cell), Some(meta)) = (w.cell.as_mut(), w.meta_grid.as_ref()) else { return false };
        let Some(square) = cell.get_grid_square(x, y, z) else { return false };
        square.borrow_mut().push_corpse(body.clone());
        if let Err(e) = pz_world::dead_body::corpse_count::corpse_added(cell, meta, x, y, z) {
            eprintln!("CorpseCount.corpseAdded: {e:?}");
        }
        true
    })
}

pub(crate) fn register(thread: &mut Thread) {
    let b = expose_class(
        thread,
        crate::bind_character_sim::ISO_ZOMBIE_CLASS,
        Some(crate::bind_character_sim::ISO_GAME_CHARACTER_CLASS),
    );
    b.method("removeFromWorld", |c| {
        leave(zombie(c, 0)?);
        Ok(0)
    });
    // Off the world it is on no square either.
    b.method("removeFromSquare", |_| Ok(0));
    b.method("dressInPersistentOutfit", |c| {
        if let Some(name) = str_arg(c, 1) {
            dress(c.thread, &zombie(c, 0)?, Dress::Persistent(&name));
        }
        Ok(0)
    });
    b.method("dressInNamedOutfit", |c| {
        if let Some(name) = str_arg(c, 1) {
            dress(c.thread, &zombie(c, 0)?, Dress::Named(&name));
        }
        Ok(0)
    });
    b.method("dressInRandomOutfit", |c| {
        dress(c.thread, &zombie(c, 0)?, Dress::Random);
        Ok(0)
    });
    b.method("DoZombieInventory", |c| {
        let z = zombie(c, 0)?;
        let mut z = z.try_borrow_mut().map_err(|_| crate::bind_world_object::borrowed("IsoZombie"))?;
        crate::zombie_inventory::do_zombie_inventory(c.thread, &mut z).map_err(|e| LuaError::runtime(e.to_string()))?;
        Ok(0)
    });
    let b = expose_class(thread, crate::bind_dead_body::ISO_DEAD_BODY, Some(crate::bind_dead_body::ISO_MOVING_OBJECT));
    b.static_fn("new", new_dead_body);
}
