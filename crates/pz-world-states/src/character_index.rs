//! Where each character is in the list the adapter lends to the states.
//!
//! With a horde every zombie asks for its target, the players and the
//! zombies around it many times a frame; walking the list for each question
//! made a frame cost the cube of the number of zombies. The index answers
//! by id in constant time, and keeps the positions side by side so that a
//! search by distance does not visit every character's memory.

use std::cell::RefCell;

use pz_characters::GameCharacter;
use rustc_hash::FxHashMap;

/// Positions as of the last look; `stale` are the slots handed out for
/// writing since.
#[derive(Default)]
struct Positions {
    xy: Vec<(f32, f32)>,
    stale: Vec<usize>,
    is_stale: Vec<bool>,
}

/// The index of one list, kept in step with its takes and puts.
pub(crate) struct CharacterIndex {
    by_id: FxHashMap<i32, usize>,
    /// Two characters share an id: only walking the list finds the first.
    ambiguous: bool,
    players: Vec<i32>,
    positions: RefCell<Positions>,
}

impl CharacterIndex {
    pub(crate) fn new<I: 'static>(list: &[Box<GameCharacter<I>>]) -> Self {
        let mut by_id = FxHashMap::with_capacity_and_hasher(list.len(), Default::default());
        let mut ambiguous = false;
        let mut players = Vec::new();
        let mut xy = Vec::with_capacity(list.len());
        for (i, c) in list.iter().enumerate() {
            xy.push((c.vars.x, c.vars.y));
            ambiguous |= by_id.insert(c.id, i).is_some();
            if c.is_player() {
                players.push(c.id);
            }
        }
        CharacterIndex {
            by_id,
            ambiguous,
            players,
            positions: RefCell::new(Positions {
                xy,
                stale: Vec::new(),
                is_stale: vec![false; list.len()],
            }),
        }
    }

    /// `list.iter().position(|c| c.id == id)`.
    pub(crate) fn find<I: 'static>(&self, list: &[Box<GameCharacter<I>>], id: i32) -> Option<usize> {
        if self.ambiguous {
            return list.iter().position(|c| c.id == id);
        }
        self.by_id.get(&id).copied()
    }

    /// The players in the list when the index was made.
    pub(crate) fn players(&self) -> &[i32] {
        &self.players
    }

    /// Slot `i` was handed out for writing: it may move.
    pub(crate) fn lent(&mut self, i: usize) {
        let p = self.positions.get_mut();
        if !p.is_stale[i] {
            p.is_stale[i] = true;
            p.stale.push(i);
        }
    }

    /// After `list.swap_remove(i)` took `id`.
    pub(crate) fn taken<I: 'static>(&mut self, list: &[Box<GameCharacter<I>>], id: i32, i: usize) {
        self.refresh(list, Some(i));
        self.by_id.remove(&id);
        let p = self.positions.get_mut();
        p.xy.swap_remove(i);
        p.is_stale.pop();
        if let Some(moved) = list.get(i) {
            self.by_id.insert(moved.id, i);
        }
    }

    /// After a character came back at slot `i`, and the one that was there
    /// (if any) went to the end.
    pub(crate) fn put<I: 'static>(&mut self, list: &[Box<GameCharacter<I>>], i: usize) {
        let last = list.len() - 1;
        let p = self.positions.get_mut();
        p.xy.push((0.0, 0.0));
        p.is_stale.push(false);
        self.by_id.insert(list[i].id, i);
        self.by_id.insert(list[last].id, last);
        self.lent(i);
        self.lent(last);
    }

    /// Reads the stale positions again. With `gone`, the list has already
    /// lost that slot to its last character.
    fn refresh<I: 'static>(&self, list: &[Box<GameCharacter<I>>], gone: Option<usize>) {
        let mut p = self.positions.borrow_mut();
        let p = &mut *p;
        for i in p.stale.drain(..) {
            p.is_stale[i] = false;
            let now = match gone {
                Some(g) if i == g => continue,
                Some(g) if i == list.len() => list.get(g),
                _ => list.get(i),
            };
            if let Some(c) = now {
                p.xy[i] = (c.vars.x, c.vars.y);
            }
        }
    }

    /// The ids within `radius` of `(x, y)`, in list order.
    pub(crate) fn near<I: 'static>(&self, list: &[Box<GameCharacter<I>>], x: f32, y: f32, radius: f32) -> Vec<i32> {
        self.refresh(list, None);
        let r2 = radius * radius;
        self.positions
            .borrow()
            .xy
            .iter()
            .zip(list)
            .filter(|((cx, cy), _)| {
                let (dx, dy) = (cx - x, cy - y);
                dx * dx + dy * dy <= r2
            })
            .map(|(_, c)| c.id)
            .collect()
    }
}
