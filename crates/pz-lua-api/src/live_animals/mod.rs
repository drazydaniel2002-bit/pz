//! The animals that live in the loaded world: who they are, what they know
//! of the farm around them ([`farm`]), how the animal logic sees the world
//! ([`view`]) and what is done for them once nothing of the world is
//! borrowed ([`settle`]).
//!
//! The engine lends the animals to its character list while they update; a
//! function called from Lua reaches one animal at a time. Both go through
//! the same [`view::AnimalView`].

pub mod farm;
pub mod settle;
pub mod trailer;
pub mod view;
pub mod voice;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use pz_characters::character::animal::hurt::AnimalAttack;
use pz_characters::character::animal::{AnimalDefValues, AnimalFields};
use pz_characters::character::state::{ActionGroups, StateCx};
use pz_characters::pz_animals::{character_ref, AnimalDefinitionTables, NewAnimal, ObjectRef};
use pz_characters::CharacterList;
use pz_inventory::item::InventoryItem;
use pz_inventory::shared::ItemRef;
use pz_world::designation::{DesignationZone, DesignationZoneRef};
use pz_world::{IsoObject, IsoObjectRef};

use crate::bind_character_sim::{LuaGameCharacter, LuaGameCharacterRef};
use crate::bind_characters::LuaItem;

/// The handles of [`Handles`] have both high bits, which neither a square
/// nor a character handle has.
const HANDLE: u64 = 3 << 62;

type Pos = (i32, i32, i32);

/// A thing of the world the animal logic keeps a handle of.
#[derive(Clone)]
enum Thing {
    Object(Weak<RefCell<IsoObject>>),
    Item(Weak<RefCell<InventoryItem>>),
    Zone(Weak<RefCell<DesignationZone>>),
}

impl Thing {
    fn alive(&self) -> bool {
        match self {
            Thing::Object(w) => w.strong_count() > 0,
            Thing::Item(w) => w.strong_count() > 0,
            Thing::Zone(w) => w.strong_count() > 0,
        }
    }
}

/// Handles for the things that are only reachable by reference. A handle
/// stays the same for as long as its thing lives and is never reused.
#[derive(Default)]
struct Handles {
    things: HashMap<u64, Thing>,
    by_address: HashMap<usize, u64>,
    next: u64,
}

impl Handles {
    fn handle(&mut self, address: usize, thing: impl FnOnce() -> Thing) -> ObjectRef {
        if let Some(h) = self.by_address.get(&address) {
            // Another thing may live where a dead one was.
            if self.things.get(h).is_some_and(Thing::alive) {
                return HANDLE | h;
            }
        }
        if self.things.len() > 4096 {
            self.things.retain(|_, t| t.alive());
            let things = &self.things;
            self.by_address.retain(|_, h| things.contains_key(h));
        }
        self.next += 1;
        self.things.insert(self.next, thing());
        self.by_address.insert(address, self.next);
        HANDLE | self.next
    }

    fn get(&self, handle: ObjectRef) -> Option<&Thing> {
        (handle & HANDLE == HANDLE).then(|| self.things.get(&(handle & !HANDLE))).flatten()
    }
}

/// What an animal did that needs the Lua thread, the item code or the list
/// of animals itself.
pub(crate) enum Todo {
    /// A baby, or the grown form of `replaces`.
    Arrives { id: i32, animal: Box<NewAnimal>, vehicle: Option<i16>, replaces: Option<i32> },
    /// The animal leaves the world without a trace (it has walked away, or
    /// went into its hutch).
    Leaves(i32),
    Drop { square: Pos, item: ItemRef, x: f32, y: f32, z: f32 },
    /// An eaten item: off the ground or out of its container.
    Eaten { item: ItemRef, on_ground: Option<IsoObjectRef> },
    TroughChanged { trough: IsoObjectRef, water: bool },
    EnterHutch { hutch: IsoObjectRef, animal: i32 },
    LayInNest { hutch: IsoObjectRef, animal: i32 },
    ToggleHutch(IsoObjectRef),
    DiesInHutch { hutch: IsoObjectRef, animal: i32 },
    GrassGone(Pos),
    OffTheLeash { animal: i32, player: Option<i16> },
    BackOnHook { square: Pos, animal: i32 },
}

/// The live animals of the loaded world.
pub struct LiveAnimals {
    pub defs: Rc<AnimalDefinitionTables>,
    /// The states each kind of animal goes through.
    pub groups: RefCell<ActionGroups>,
    live: RefCell<Vec<LuaGameCharacterRef>>,
    handles: RefCell<Handles>,
    pub farm: RefCell<farm::Farm>,
    pub(crate) todo: RefCell<Vec<Todo>>,
    /// Items that are eaten but still lie where they were.
    eaten: RefCell<Vec<ItemRef>>,
    /// Items made for an animal that nothing holds yet.
    made: RefCell<Vec<ItemRef>>,
    /// Character ids for the animals that are born while the others update.
    ids: RefCell<Vec<i32>>,
    /// The vehicle each carried animal is in.
    pub vehicles: RefCell<HashMap<i32, i16>>,
    /// The attacks that reached a player while the animals updated.
    pub attacks: RefCell<Vec<(i32, AnimalAttack)>>,
    /// The ones that followed their trail off the loaded map.
    pub walked_off: RefCell<Vec<i32>>,
    /// While they are lent: each one's id and how hard it hits what is
    /// built.
    lent: RefCell<Vec<(i32, i32)>>,
    pub(crate) hutch_hour: Cell<i32>,
    stand_ins: RefCell<CharacterList<LuaItem>>,
    /// What Lua told them to do, done when they next update: only then is
    /// the whole world at hand.
    told: RefCell<Vec<(i32, Order)>>,
    /// The number a save gives to animals among the kinds of things.
    pub class_id: Cell<i8>,
    voices: RefCell<voice::Voices>,
}

/// Something an animal is told to do.
pub type Order = Box<dyn FnOnce(&mut LuaGameCharacter, &mut StateCx<'_, LuaItem>)>;

thread_local! {
    static LIVE: RefCell<Option<Rc<LiveAnimals>>> = const { RefCell::new(None) };
}

/// The animals of the loaded world; `None` before a world is loaded.
pub fn current() -> Option<Rc<LiveAnimals>> {
    LIVE.with(|l| l.borrow().clone())
}

pub fn install(live: Option<Rc<LiveAnimals>>) {
    LIVE.with(|l| *l.borrow_mut() = live);
}

impl LiveAnimals {
    pub fn new(defs: Rc<AnimalDefinitionTables>, groups: ActionGroups) -> Rc<Self> {
        Rc::new(LiveAnimals {
            defs,
            groups: RefCell::new(groups),
            live: RefCell::default(),
            handles: RefCell::default(),
            farm: RefCell::default(),
            todo: RefCell::default(),
            eaten: RefCell::default(),
            made: RefCell::default(),
            ids: RefCell::default(),
            vehicles: RefCell::default(),
            attacks: RefCell::default(),
            walked_off: RefCell::default(),
            lent: RefCell::default(),
            hutch_hour: Cell::new(-1),
            stand_ins: RefCell::default(),
            told: RefCell::default(),
            class_id: Cell::new(0),
            voices: RefCell::default(),
        })
    }

    pub fn list(&self) -> Vec<LuaGameCharacterRef> {
        self.live.borrow().clone()
    }
    pub fn len(&self) -> usize {
        self.live.borrow().len()
    }
    pub fn is_empty(&self) -> bool {
        self.live.borrow().is_empty()
    }
    /// The animal with the character id `id`.
    pub fn by_id(&self, id: i32) -> Option<LuaGameCharacterRef> {
        self.live.borrow().iter().find(|a| a.try_borrow().is_ok_and(|a| a.id == id)).cloned()
    }
    /// The animal with the saved id `animal_id` (`getAnimalID()`).
    pub fn by_animal_id(&self, animal_id: i32) -> Option<LuaGameCharacterRef> {
        self.live
            .borrow()
            .iter()
            .find(|a| {
                a.try_borrow().is_ok_and(|a| a.animal_fields().is_some_and(|f| f.animal.animal_id == animal_id))
            })
            .cloned()
    }

    /// Puts an animal in the world. Its id is already set.
    pub fn enters(&self, animal: LuaGameCharacterRef) {
        {
            let mut a = animal.borrow_mut();
            let id = a.id;
            if let Some(f) = a.animal_fields_mut() {
                f.animal.self_ref = character_ref(id);
                f.exists_in_world = true;
            }
        }
        let mut live = self.live.borrow_mut();
        if !live.iter().any(|a| Rc::ptr_eq(a, &animal)) {
            live.push(animal);
        }
    }

    /// Takes an animal out of the world and returns it.
    pub fn leaves(&self, id: i32) -> Option<LuaGameCharacterRef> {
        let animal = {
            let mut live = self.live.borrow_mut();
            let i = live.iter().position(|a| a.try_borrow().is_ok_and(|a| a.id == id))?;
            live.remove(i)
        };
        self.vehicles.borrow_mut().remove(&id);
        if let Ok(mut a) = animal.try_borrow_mut() {
            if let Some(f) = a.animal_fields_mut() {
                f.exists_in_world = false;
            }
        }
        Some(animal)
    }

    /// The ids there must be before the animals update.
    pub fn ids_missing(&self) -> usize {
        8usize.saturating_sub(self.ids.borrow().len())
    }
    pub fn give_id(&self, id: i32) {
        self.ids.borrow_mut().push(id);
    }
    pub(crate) fn next_id(&self) -> i32 {
        self.ids.borrow_mut().pop().unwrap_or_else(|| {
            // More births in one update than ids at hand: any number no
            // character has will do.
            -1_000_000 - pz_core::random::next(1_000_000_000)
        })
    }

    // ---- handles ----

    pub fn object_handle(&self, object: &IsoObjectRef) -> ObjectRef {
        self.handles
            .borrow_mut()
            .handle(Rc::as_ptr(object) as usize, || Thing::Object(Rc::downgrade(object)))
    }
    pub fn item_handle(&self, item: &ItemRef) -> ObjectRef {
        self.handles.borrow_mut().handle(Rc::as_ptr(item) as usize, || Thing::Item(Rc::downgrade(item)))
    }
    pub fn zone_handle(&self, zone: &DesignationZoneRef) -> ObjectRef {
        self.handles.borrow_mut().handle(Rc::as_ptr(zone) as usize, || Thing::Zone(Rc::downgrade(zone)))
    }
    pub fn object(&self, handle: ObjectRef) -> Option<IsoObjectRef> {
        match self.handles.borrow().get(handle)? {
            Thing::Object(w) => w.upgrade(),
            _ => None,
        }
    }
    pub fn item(&self, handle: ObjectRef) -> Option<ItemRef> {
        match self.handles.borrow().get(handle)? {
            Thing::Item(w) => w.upgrade(),
            _ => None,
        }
    }
    pub fn zone(&self, handle: ObjectRef) -> Option<DesignationZoneRef> {
        match self.handles.borrow().get(handle)? {
            Thing::Zone(w) => w.upgrade(),
            _ => None,
        }
    }

    fn is_eaten(&self, item: &ItemRef) -> bool {
        self.eaten.borrow().iter().any(|i| Rc::ptr_eq(i, item))
    }

    pub(crate) fn later(&self, todo: Todo) {
        self.todo.borrow_mut().push(todo);
    }

    /// The animal `id` does `order` when it next updates.
    pub fn tell(&self, id: i32, order: impl FnOnce(&mut LuaGameCharacter, &mut StateCx<'_, LuaItem>) + 'static) {
        self.told.borrow_mut().push((id, Box::new(order)));
    }
    /// What the animal `id` was told to do since it last updated.
    pub fn orders(&self, id: i32) -> Vec<Order> {
        let mut told = self.told.borrow_mut();
        if told.is_empty() {
            return Vec::new();
        }
        let (his, others) = std::mem::take(&mut *told).into_iter().partition(|(i, _)| *i == id);
        *told = others;
        Vec::into_iter(his).map(|(_, order)| order).collect()
    }

    // ---- lending ----

    /// Moves the animals to the end of `list`; [`Self::take_back`] undoes it.
    pub fn lend(&self, list: &mut CharacterList<LuaItem>) -> Vec<i32> {
        let sm = crate::bind_registry::shared_script_manager();
        let live = self.live.borrow();
        let mut stand_ins = self.stand_ins.borrow_mut();
        let mut lent = self.lent.borrow_mut();
        let mut ids = Vec::with_capacity(live.len());
        for a in live.iter() {
            let mut c = stand_ins.pop().unwrap_or_else(|| {
                Box::new(LuaGameCharacter::new(&sm, pz_characters::character::CharacterKind::Zombie))
            });
            std::mem::swap(&mut *a.borrow_mut(), &mut *c);
            ids.push(c.id);
            // How much is our own measure: a hen does nothing to a fence
            // and a bull is through it in a minute.
            let hit = c.animal_fields().and_then(|f| f.def.as_ref()).map_or(0.0, |d| d.base_dmg);
            lent.push((c.id, ((hit * 10.0) as i32).max(1)));
            list.push(c);
        }
        ids
    }

    /// After a fault in what had them: the ones still in `list` go back to
    /// their cells, and who is nowhere is no longer alive.
    pub fn call_back(&self, list: &mut CharacterList<LuaItem>) {
        let ids = self.lent_ids();
        if ids.is_empty() {
            return;
        }
        self.take_back(list, ids);
        self.live.borrow_mut().retain(|a| a.try_borrow().is_ok_and(|a| a.is_animal()));
    }

    /// Takes the animals back out of `list`; the ids of the ones that are
    /// not there any more.
    pub fn take_back(&self, list: &mut CharacterList<LuaItem>, ids: Vec<i32>) -> Vec<i32> {
        let live = self.live.borrow();
        let mut stand_ins = self.stand_ins.borrow_mut();
        let mut lost = Vec::new();
        self.lent.borrow_mut().clear();
        for (a, id) in live.iter().zip(ids).rev() {
            let Some(i) = list.iter().rposition(|c| c.id == id) else {
                lost.push(id);
                continue;
            };
            let mut c = list.remove(i);
            std::mem::swap(&mut *a.borrow_mut(), &mut *c);
            stand_ins.push(c);
        }
        lost
    }
}

/// What the world asks about the animals while they are lent to it.
impl LiveAnimals {
    pub fn lent_ids(&self) -> Vec<i32> {
        self.lent.borrow().iter().map(|(id, _)| *id).collect()
    }
    pub fn thump_strength(&self, id: i32) -> i32 {
        self.lent.borrow().iter().find(|(i, _)| *i == id).map_or(1, |(_, s)| *s)
    }
    /// The animal is where nothing is loaded: it goes back to its herd once
    /// the others have updated.
    pub fn walks_off(&self, id: i32) -> bool {
        self.walked_off.borrow_mut().push(id);
        true
    }
    pub fn in_vehicle(&self, vehicle: i16) -> Vec<i32> {
        self.vehicles.borrow().iter().filter(|(_, v)| **v == vehicle).map(|(id, _)| *id).collect()
    }
}

/// Everything about an animal that its definition gives and no save has.
pub fn define(fields: &mut AnimalFields, defs: &AnimalDefinitionTables) -> bool {
    fields.def = fields.animal.animal_type.as_deref().and_then(|t| defs.def(t)).map(AnimalDefValues::of);
    fields.initialized = fields.def.is_some();
    fields.initialized
}

#[cfg(test)]
mod tests;
