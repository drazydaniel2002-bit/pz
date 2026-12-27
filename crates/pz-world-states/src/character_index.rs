//! Where each character is in the list the adapter lends to the states.
//!
//! With a horde every zombie asks for its target, the players and the
//! zombies around it many times a frame; walking the list for each question
//! made a frame cost the cube of the number of zombies. The index answers
//! by id in constant time, and keeps the positions side by side so that a
//! search by distance does not visit every character's memory.

use std::cell::RefCell;

use pz_characters::character::spot::Spot;
use pz_characters::GameCharacter;
use rustc_hash::FxHashMap;

/// Positions as of the last look; `stale` are the slots handed out for
/// writing since.
#[derive(Debug, Default)]
struct Positions {
    xy: Vec<(f32, f32)>,
    stale: Vec<usize>,
    is_stale: Vec<bool>,
}

/// The slot of each id. They are given in order, so nearly everybody has a
/// place among the first ones, side by side with those that take their turn
/// next to it; whoever does not goes to a map.
#[derive(Debug, Default)]
struct Slots {
    first: Vec<u32>,
    others: FxHashMap<i32, u32>,
    len: usize,
}

impl Slots {
    /// How many ids have a place among the first ones.
    const FIRST: usize = 1 << 18;
    const NOBODY: u32 = u32::MAX;

    fn get(&self, id: i32) -> Option<usize> {
        let slot = match usize::try_from(id) {
            Ok(n) if n < Self::FIRST => self.first.get(n).copied(),
            _ => self.others.get(&id).copied(),
        };
        slot.filter(|i| *i != Self::NOBODY).map(|i| i as usize)
    }

    /// What it had for `id`.
    fn insert(&mut self, id: i32, slot: usize) -> Option<usize> {
        let slot = slot as u32;
        let had = match usize::try_from(id) {
            Ok(n) if n < Self::FIRST => {
                if n >= self.first.len() {
                    self.first.resize(n + 1, Self::NOBODY);
                }
                Some(std::mem::replace(&mut self.first[n], slot)).filter(|i| *i != Self::NOBODY)
            }
            _ => self.others.insert(id, slot),
        };
        self.len += usize::from(had.is_none());
        had.map(|i| i as usize)
    }

    fn remove(&mut self, id: i32) {
        let had = match usize::try_from(id) {
            Ok(n) if n < Self::FIRST => {
                self.first.get_mut(n).map(|i| std::mem::replace(i, Self::NOBODY)).filter(|i| *i != Self::NOBODY)
            }
            _ => self.others.remove(&id),
        };
        self.len -= usize::from(had.is_some());
    }

    fn clear(&mut self) {
        self.first.clear();
        self.others.clear();
        self.len = 0;
    }
}

/// Who is where. It outlives the index: the list is nearly always the same
/// one, several times a frame, and to see that it is it is enough to look
/// at the list; reading who each one is takes a visit to all of them.
///
/// The same place in memory can have another character since (one died and
/// another was made): so whoever is found is asked, and before anyone is
/// said not to be there everybody is.
#[derive(Debug, Default)]
struct Table {
    /// Of those that are out it may still say the slot they left: `ids`
    /// tells.
    by_id: Slots,
    /// Who is in each slot, and where in memory.
    ids: Vec<i32>,
    places: Vec<usize>,
    /// Everybody was asked, for this index.
    asked: bool,
    /// Two characters share an id: only walking the list finds the first.
    ambiguous: bool,
}

/// The index of one list, kept in step with its takes and puts.
#[derive(Debug)]
pub(crate) struct CharacterIndex {
    table: RefCell<Table>,
    /// Those that were taken out and are not back.
    out: Vec<i32>,
    players: Vec<i32>,
    /// Once somebody asks who is near.
    positions: RefCell<Option<Positions>>,
}

thread_local! {
    /// What the last index leaves to the next one: its table, and the
    /// memory of the others.
    static LAST: RefCell<(Table, Positions, Vec<Spot>)> = RefCell::default();
}

/// The players come and go at the end of the list, in boxes that are used
/// again: these are read every time.
const TAIL: usize = 8;

fn place<I: 'static>(c: &GameCharacter<I>) -> usize {
    std::ptr::from_ref(c) as usize
}

impl Table {
    /// Brings it in step with `list`.
    fn follow<I: 'static>(&mut self, list: &[Box<GameCharacter<I>>]) {
        self.asked = false;
        let sure = list.len().saturating_sub(TAIL);
        let same = self.places.iter().zip(&list[..sure]).take_while(|(p, c)| **p == place(c)).count();
        if self.ambiguous || same < list.len() / 2 || same < self.places.len() / 2 {
            return self.ask(list);
        }
        let (ids, places) = (self.ids.split_off(same), self.places.split_off(same));
        for (id, i) in ids.iter().zip(same..) {
            if self.by_id.get(*id) == Some(i) {
                self.by_id.remove(*id);
            }
        }
        // Most of the rest only moved, by as many as left before them.
        let mut old = 0;
        for (i, c) in list.iter().enumerate().skip(same) {
            let at = place(c);
            let known = places[old.min(places.len())..].iter().take(TAIL).position(|p| *p == at).filter(|_| i < sure);
            let id = match known {
                Some(k) => {
                    old += k + 1;
                    ids[old - 1]
                }
                None => c.id,
            };
            self.ids.push(id);
            self.places.push(at);
            if self.by_id.insert(id, i).is_some() {
                return self.ask(list);
            }
        }
        if self.by_id.len != list.len() {
            self.ask(list);
        }
    }

    /// Asks everybody.
    fn ask<I: 'static>(&mut self, list: &[Box<GameCharacter<I>>]) {
        let mut spots = LAST.with(|l| std::mem::take(&mut l.borrow_mut().2));
        Spot::all(list, &mut spots);
        self.asked = true;
        self.places.clear();
        self.places.extend(list.iter().map(|c| place(c)));
        let right = !self.ambiguous
            && self.ids.len() == list.len()
            && self.by_id.len == list.len()
            && self.ids.iter().zip(&spots).enumerate().all(|(i, (id, s))| *id == s.id && self.by_id.get(*id) == Some(i));
        if !right {
            self.ambiguous = false;
            self.by_id.clear();
            self.ids.clear();
            for (i, s) in spots.iter().enumerate() {
                self.ambiguous |= self.by_id.insert(s.id, i).is_some();
                self.ids.push(s.id);
            }
        }
        LAST.with(|l| l.borrow_mut().2 = spots);
    }

    /// The slot it has for `id`.
    fn slot(&self, id: i32) -> Option<usize> {
        self.by_id.get(id).filter(|i| self.ids.get(*i) == Some(&id))
    }
}

impl Drop for CharacterIndex {
    fn drop(&mut self) {
        let table = std::mem::take(self.table.get_mut());
        let positions = self.positions.get_mut().take();
        let _ = LAST.try_with(|l| {
            let mut l = l.borrow_mut();
            l.0 = table;
            if let Some(p) = positions {
                l.1 = p;
            }
        });
    }
}

impl CharacterIndex {
    pub(crate) fn new<I: 'static>(list: &[Box<GameCharacter<I>>]) -> Self {
        let mut table = LAST.with(|l| std::mem::take(&mut l.borrow_mut().0));
        table.follow(list);
        // Only the lent ones are players: the last of the list.
        let from = if table.asked { 0 } else { list.len().saturating_sub(TAIL) };
        let players = pz_jobs::boxes(&list[from..], GameCharacter::<I>::WHERE).filter(|c| c.is_player()).map(|c| c.id).collect();
        CharacterIndex { table: RefCell::new(table), out: Vec::new(), players, positions: RefCell::new(None) }
    }

    /// `list.iter().position(|c| c.id == id)`.
    pub(crate) fn find<I: 'static>(&self, list: &[Box<GameCharacter<I>>], id: i32) -> Option<usize> {
        let is = |i: &usize| list.get(*i).is_some_and(|c| c.id == id);
        {
            let table = self.table.borrow();
            if table.ambiguous {
                return list.iter().position(|c| c.id == id);
            }
            let slot = table.slot(id);
            if slot.as_ref().is_some_and(is) {
                return slot;
            }
            if slot.is_none() && (table.asked || self.out.contains(&id)) {
                return None;
            }
        }
        let mut table = self.table.borrow_mut();
        table.ask(list);
        if table.ambiguous {
            return list.iter().position(|c| c.id == id);
        }
        table.slot(id)
    }

    /// The same without asking anybody: where to look, for what can do
    /// without the answer.
    pub(crate) fn guess(&self, id: i32) -> Option<usize> {
        self.table.borrow().slot(id)
    }

    /// The players in the list when the index was made.
    pub(crate) fn players(&self) -> &[i32] {
        &self.players
    }

    /// Slot `i` was handed out for writing: it may move.
    pub(crate) fn lent(&mut self, i: usize) {
        let Some(p) = self.positions.get_mut() else { return };
        if !p.is_stale[i] {
            p.is_stale[i] = true;
            p.stale.push(i);
        }
    }

    /// After `list.swap_remove(i)` took `id`.
    pub(crate) fn taken<I: 'static>(&mut self, list: &[Box<GameCharacter<I>>], i: usize, id: i32) {
        self.refresh(list, Some(i));
        self.out.push(id);
        let table = self.table.get_mut();
        table.ids.swap_remove(i);
        table.places.swap_remove(i);
        if let Some(moved) = table.ids.get(i) {
            table.by_id.insert(*moved, i);
        }
        if let Some(p) = self.positions.get_mut() {
            p.xy.swap_remove(i);
            p.is_stale.pop();
        }
    }

    /// After a character came back at slot `i`, and the one that was there
    /// (if any) went to the end.
    pub(crate) fn put<I: 'static>(&mut self, list: &[Box<GameCharacter<I>>], i: usize) {
        let last = list.len() - 1;
        // Who filled the place goes back to the end; `by_id` still has the
        // place of the one that comes back, unless it is new or was out
        // when the others moved.
        let back = list[i].id;
        if let Some(k) = self.out.iter().rposition(|id| *id == back) {
            self.out.swap_remove(k);
        }
        let table = self.table.get_mut();
        table.ids.push(back);
        table.ids.swap(i, last);
        table.places.push(place(&list[i]));
        table.places.swap(i, last);
        table.by_id.insert(table.ids[last], last);
        table.by_id.insert(back, i);
        if let Some(p) = self.positions.get_mut() {
            p.xy.push((0.0, 0.0));
            p.is_stale.push(false);
        }
        self.lent(i);
        self.lent(last);
    }

    /// Reads the stale positions again. With `gone`, the list has already
    /// lost that slot to its last character.
    fn refresh<I: 'static>(&self, list: &[Box<GameCharacter<I>>], gone: Option<usize>) {
        let mut p = self.positions.borrow_mut();
        let Some(p) = &mut *p else { return };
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
        if self.positions.borrow().is_none() {
            let (mut p, mut spots) = LAST.with(|l| {
                let mut l = l.borrow_mut();
                (std::mem::take(&mut l.1), std::mem::take(&mut l.2))
            });
            Spot::all(list, &mut spots);
            p.xy.clear();
            p.xy.extend(spots.iter().map(|s| (s.x, s.y)));
            p.stale.clear();
            p.is_stale.clear();
            p.is_stale.resize(spots.len(), false);
            LAST.with(|l| l.borrow_mut().2 = spots);
            *self.positions.borrow_mut() = Some(p);
        }
        self.refresh(list, None);
        let r2 = radius * radius;
        self.positions
            .borrow()
            .iter()
            .flat_map(|p| p.xy.iter().zip(list))
            .filter(|((cx, cy), _)| {
                let (dx, dy) = (cx - x, cy - y);
                dx * dx + dy * dy <= r2
            })
            .map(|(_, c)| c.id)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pz_characters::CharacterKind;

    type Chr = GameCharacter<()>;

    /// Whatever the ids are, the slots say what a map would.
    #[test]
    fn the_slots_are_those_of_a_map() {
        let (mut slots, mut map) = (Slots::default(), FxHashMap::default());
        let mut n = 7u32;
        for step in 0..20_000usize {
            n = n.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let id = match n >> 29 {
                0 => -((n >> 8) as i32 % 50),
                1 => Slots::FIRST as i32 - 20 + (n >> 8) as i32 % 40,
                2 => i32::MAX - (n >> 8) as i32 % 9,
                _ => (n >> 8) as i32 % 300,
            };
            if n >> 7 & 3 == 0 {
                slots.remove(id);
                map.remove(&id);
            } else {
                assert_eq!(slots.insert(id, step), map.insert(id, step), "{id}");
            }
            assert_eq!((slots.get(id), slots.len), (map.get(&id).copied(), map.len()), "{id}");
            if step == 11_000 {
                slots.clear();
                map.clear();
            }
        }
        for id in -60..400 {
            assert_eq!(slots.get(id), map.get(&id).copied(), "{id}");
        }
    }

    fn check(index: &CharacterIndex, list: &[Box<Chr>], wanted: &[i32]) {
        for id in wanted {
            assert_eq!(index.find(list, *id), list.iter().position(|c| c.id == *id), "{id}");
        }
        let near: Vec<i32> = list.iter().filter(|c| c.vars.x.hypot(c.vars.y) <= 9.0).map(|c| c.id).collect();
        assert_eq!(index.near(list, 0.0, 0.0, 9.0), near);
    }

    /// The table left by the last index serves the next one whatever became
    /// of the list in between.
    #[test]
    fn the_next_index_begins_where_the_last_one_ended() {
        let sm = pz_scripts::ScriptManager::default();
        let person = |id: i32, kind| {
            let mut c = Box::new(Chr::new(&sm, kind));
            (c.id, c.vars.x, c.vars.y) = (id, (id % 13) as f32, (id % 7) as f32);
            c
        };
        let everyone: Vec<i32> = (0..60).chain([900]).collect();
        let mut list: Vec<Box<Chr>> = (0..40).map(|id| person(id, CharacterKind::Zombie)).collect();
        for step in 0..12 {
            match step {
                // A player comes and goes, some die, others appear.
                1 | 4 => list.push(person(900, CharacterKind::Player)),
                2 | 6 => drop(list.pop()),
                3 => drop(list.drain(5..9)),
                5 => list.insert(2, person(50, CharacterKind::Zombie)),
                7 => list.reverse(),
                8 => list.truncate(3),
                9 => list.extend((51..60).map(|id| person(id, CharacterKind::Zombie))),
                10 => list.clear(),
                11 => list.push(person(7, CharacterKind::Zombie)),
                _ => {}
            }
            let mut index = CharacterIndex::new(&list);
            check(&index, &list, &everyone);
            let players: Vec<i32> = list.iter().filter(|c| c.is_player()).map(|c| c.id).collect();
            assert_eq!(index.players(), players);
            // One out and back, and one that moves meanwhile.
            if list.len() > 4 {
                let id = list[1].id;
                let out = list.swap_remove(1);
                index.taken(&list, 1, id);
                assert_eq!(index.find(&list, id), None);
                check(&index, &list, &everyone);
                index.lent(2);
                list[2].vars.x += 20.0;
                list.push(out);
                let last = list.len() - 1;
                list.swap(1, last);
                index.put(&list, 1);
                check(&index, &list, &everyone);
            }
        }
        // Another one in the very same place of the memory and of the list.
        list = (0..40).map(|id| person(id, CharacterKind::Zombie)).collect();
        check(&CharacterIndex::new(&list), &list, &everyone);
        *list[7] = *person(55, CharacterKind::Zombie);
        for wanted in [[55, 7], [7, 55]] {
            check(&CharacterIndex::new(&list), &list, &wanted);
            check(&CharacterIndex::new(&list), &list, &everyone);
            *list[7] = *person(7, CharacterKind::Zombie);
        }
        // Two of the same id: the first one, and nothing left for the next.
        list = vec![person(3, CharacterKind::Zombie), person(3, CharacterKind::Zombie), person(4, CharacterKind::Zombie)];
        check(&CharacterIndex::new(&list), &list, &everyone);
        list.remove(1);
        check(&CharacterIndex::new(&list), &list, &everyone);
    }
}
