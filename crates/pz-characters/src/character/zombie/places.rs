//! Where the zombies are when the map leaves some of them behind.
//!
//! A row of chunks goes at once, and with a horde each may hold hundreds.
//! Looking for the zombies of every chunk, and then for each of them by its
//! id, walked the whole list each time; this is one walk for the row.

use std::collections::HashMap;

use crate::character::GameCharacter;

/// The square a zombie counts on when its chunk goes: `getCurrentSquare()`,
/// or the one it is over.
pub(super) fn square_of<I: 'static>(z: &GameCharacter<I>) -> (i32, i32, i32) {
    let floor = pz_world::java::fastfloor;
    z.path.current_square.unwrap_or_else(|| (floor(z.vars.x), floor(z.vars.y), floor(z.vars.z)))
}

pub(super) fn chunk_of((x, y, _): (i32, i32, i32)) -> (i32, i32) {
    (x.div_euclid(8), y.div_euclid(8))
}

/// The list as of [`Self::note`], in step with the removals through
/// [`super::population::RealZombies`] since. Whoever else changes the list
/// calls [`Self::forget`].
#[derive(Default)]
pub struct Places {
    noted: bool,
    /// Whether the list held a reanimated player.
    pub reanimated_player: bool,
    /// The slots on each chunk, in list order.
    on_chunk: HashMap<(i32, i32), Vec<usize>>,
    slots: HashMap<i32, usize>,
    /// The slots that have been emptied since, in order.
    gone: Vec<usize>,
}

impl Places {
    pub fn is_noted(&self) -> bool {
        self.noted
    }

    pub fn note<I: 'static>(&mut self, zombies: &[Box<GameCharacter<I>>]) {
        self.forget();
        self.noted = true;
        self.slots.reserve(zombies.len());
        for (i, z) in zombies.iter().enumerate() {
            self.reanimated_player |= z.zombie.reanimated_player;
            self.on_chunk.entry(chunk_of(square_of(z))).or_default().push(i);
            self.slots.insert(z.id, i);
        }
    }

    pub fn forget(&mut self) {
        if self.noted {
            *self = Self::default();
        }
    }

    /// Where a slot of then is now.
    fn now(&self, then: usize) -> usize {
        then - self.gone.partition_point(|g| *g < then)
    }

    /// The slot of the zombie `id`, for the caller to check.
    pub(super) fn slot(&self, id: i32) -> Option<usize> {
        self.slots.get(&id).map(|then| self.now(*then))
    }

    /// The slots on a chunk.
    pub(super) fn on_chunk(&self, chunk: (i32, i32)) -> Vec<usize> {
        let here = self.on_chunk.get(&chunk).map_or(&[][..], |v| v);
        here.iter().filter(|then| self.gone.binary_search(then).is_err()).map(|then| self.now(*then)).collect()
    }

    /// The zombie `id` left the list, and those after it moved up a slot.
    pub(super) fn left(&mut self, id: i32) {
        if !self.noted {
            return;
        }
        match self.slots.remove(&id) {
            Some(then) => {
                let at = self.gone.partition_point(|g| *g < then);
                self.gone.insert(at, then);
            }
            // One that came later: it was after all of these.
            None => {}
        }
    }
}
