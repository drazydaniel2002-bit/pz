//! The characters around a thing of the map, for the code that does not know
//! what items they carry: who pushes a door with whom, who stands on a
//! square, who is under a fence that falls.

use std::any::Any;

use pz_characters::{CharacterList, GameCharacter};
use pz_pathfind::mover::ObjectRef;
use pz_world::object_slot::IsoObjectRef;

use crate::character_index::CharacterIndex;
use crate::{StatesWorldAdapter, Thumper};

/// The questions to a list whose item type only [`Self::of`] knew.
#[derive(Clone, Copy)]
pub(crate) struct People {
    find: fn(&dyn Any, Option<&CharacterIndex>, i32) -> Option<Thumper>,
    near: fn(&dyn Any, Option<&CharacterIndex>, f32, f32, f32) -> Vec<Thumper>,
}

fn list_of<I: 'static>(list: &dyn Any) -> &[Box<GameCharacter<I>>] {
    list.downcast_ref::<CharacterList<I>>().map_or(&[], |l| l.as_slice())
}

fn find<I: 'static>(list: &dyn Any, index: Option<&CharacterIndex>, id: i32) -> Option<Thumper> {
    let list = list_of::<I>(list);
    let i = match index {
        Some(index) => index.find(list, id),
        None => list.iter().position(|c| c.id == id),
    };
    list.get(i?).map(|c| Thumper::of(c))
}

fn near<I: 'static>(list: &dyn Any, index: Option<&CharacterIndex>, x: f32, y: f32, radius: f32) -> Vec<Thumper> {
    let list = list_of::<I>(list);
    match index {
        Some(index) => index
            .near(list, x, y, radius)
            .into_iter()
            .filter_map(|id| list.get(index.find(list, id)?).map(|c| Thumper::of(c)))
            .collect(),
        None => list
            .iter()
            .filter(|c| (c.vars.x - x).powi(2) + (c.vars.y - y).powi(2) <= radius * radius)
            .map(|c| Thumper::of(c))
            .collect(),
    }
}

impl People {
    pub(crate) fn of<I: 'static>() -> Self {
        People { find: find::<I>, near: near::<I> }
    }
}

impl StatesWorldAdapter<'_> {
    /// A character by id as the thump code reads it: one of the list, one
    /// that is updating, or the owner's.
    pub(crate) fn thumper(&self, id: i32) -> Option<Thumper> {
        if let Some(t) = self.updating.iter().rev().find(|t| t.id == id) {
            return Some(*t);
        }
        self.people
            .zip(self.characters.as_deref())
            .and_then(|(p, list)| (p.find)(list, self.index.as_ref(), id))
            .or_else(|| self.engine.character(id))
    }

    /// The characters within `radius`, with the ones that are updating.
    fn thumpers_near(&self, x: f32, y: f32, radius: f32) -> Vec<Thumper> {
        let mut out = self
            .people
            .zip(self.characters.as_deref())
            .map_or_else(Vec::new, |(p, list)| (p.near)(list, self.index.as_ref(), x, y, radius));
        out.extend(
            self.updating
                .iter()
                .filter(|t| (t.x - x).powi(2) + (t.y - y).powi(2) <= radius * radius),
        );
        out
    }

    /// The characters whose current square is `sq` (`getMovingObjects()`).
    pub(crate) fn thumpers_on(&self, sq: (i32, i32, i32)) -> Vec<Thumper> {
        // A square's corners are 0.71 from its middle.
        let mut on = self.thumpers_near(sq.0 as f32 + 0.5, sq.1 as f32 + 0.5, 0.75);
        on.retain(|t| t.current_square == Some(sq));
        on
    }

    /// How many zombies stand on `sq`.
    pub(crate) fn zombie_count_on(&self, sq: (i32, i32, i32)) -> i32 {
        if self.people.is_none() {
            return self.engine.zombies_on_square(sq).len() as i32;
        }
        self.thumpers_on(sq).iter().filter(|t| t.zombie).count() as i32
    }

    /// The ids of `square.getMovingObjects()`.
    pub(crate) fn everyone_on(&self, sq: (i32, i32, i32)) -> Vec<i32> {
        if self.people.is_none() {
            return self.engine.moving_objects_on_square(sq);
        }
        self.thumpers_on(sq).iter().map(|t| t.id).collect()
    }

    /// `getSurroundingThumpers()`: the zombies within 1.5 of `t`, itself
    /// among them.
    pub(crate) fn surrounding_thumpers(&self, t: &Thumper) -> i32 {
        if self.people.is_none() || t.current_square.is_none() {
            return self.engine.surrounding_thumpers(t);
        }
        let near = self.thumpers_near(t.x, t.y, 1.5);
        let zombies = near.iter().filter(|o| o.zombie && o.id != t.id && o.z as i32 == t.z as i32).count();
        zombies as i32 + 1
    }

    /// `ToggleDoor(chr)` of a zombie that knows doors: it has no key.
    pub(crate) fn zombie_opens_door(&mut self, r: ObjectRef, t: &Thumper) {
        let Some(square) = t.current_square else { return };
        let actor = pz_characters::character::player::context::DoorActor { square, have_key: &|_| false };
        // A door in the middle of a change stays as it is this time.
        let _ = self.toggle_player_door(r, t.id, &actor);
    }

    /// What the containers of `obj` hold, dropped on its square.
    pub(crate) fn dump_contents(&mut self, sq: (i32, i32, i32), obj: &IsoObjectRef) {
        self.engine.dump_contents(sq, obj);
        let containers: Vec<_> = {
            let Ok(mut o) = obj.try_borrow_mut() else { return };
            if o.container_count() == 0 {
                return;
            }
            o.install_runtime_containers(|_| {}).iter().cloned().collect()
        };
        for c in containers {
            let items: Vec<_> = c.borrow().items.to_vec();
            for item in items {
                let x = self.engine.rand().next_float_range(0.0, 1.0);
                let y = self.engine.rand().next_float_range(0.0, 1.0);
                if pz_inventory::shared::try_remove_item(&c, &item).is_err() {
                    continue;
                }
                let placed = self.engine.add_world_inventory_item(self.cell, self.meta, self.sprites, sq, &item, x, y, 0.0);
                if placed.is_err() {
                    let _ = pz_inventory::shared::try_add_item(&c, &item);
                }
            }
        }
    }

    /// A new item on the square; a doorknob knows its key.
    pub(crate) fn drop_new_item(&mut self, sq: (i32, i32, i32), item: &str, x: f32, y: f32, key_id: Option<i32>) {
        self.engine.add_world_item(self.cell, self.meta, self.sprites, sq, item, x, y, key_id);
    }
}
