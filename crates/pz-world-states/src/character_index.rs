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
    /// Who is in each slot.
    ids: Vec<i32>,
    /// Two characters share an id: only walking the list finds the first.
    ambiguous: bool,
    players: Vec<i32>,
    positions: RefCell<Positions>,
}

/// The last index that was used: the list is nearly always the same one,
/// several times a frame, and filling `by_id` is most of the work.
type Last = (FxHashMap<i32, usize>, Vec<i32>);
thread_local! {
    static LAST: RefCell<Option<Last>> = const { RefCell::new(None) };
}

impl Drop for CharacterIndex {
    fn drop(&mut self) {
        if !self.ambiguous {
            let last = (std::mem::take(&mut self.by_id), std::mem::take(&mut self.ids));
            let _ = LAST.try_with(|l| *l.borrow_mut() = Some(last));
        }
    }
}

impl CharacterIndex {
    pub(crate) fn new<I: 'static>(list: &[Box<GameCharacter<I>>]) -> Self {
        let mut players = Vec::new();
        let mut xy = Vec::with_capacity(list.len());
        let mut ids = Vec::with_capacity(list.len());
        for c in pz_jobs::boxes(list, GameCharacter::<I>::WHERE) {
            xy.push((c.vars.x, c.vars.y));
            ids.push(c.id);
            if c.is_player() {
                players.push(c.id);
            }
        }
        let (mut by_id, before) = LAST.take().unwrap_or_default();
        let mut ambiguous = false;
        // The players come and go at the end of it.
        let same = before.iter().zip(&ids).take_while(|(a, b)| a == b).count();
        if same < before.len() / 2 {
            by_id.clear();
        } else {
            for id in &before[same..] {
                by_id.remove(id);
            }
        }
        let same = if by_id.len() == same { same } else { by_id.clear(); 0 };
        by_id.reserve(ids.len() - same);
        for (i, id) in ids.iter().enumerate().skip(same) {
            ambiguous |= by_id.insert(*id, i).is_some();
        }
        CharacterIndex {
            by_id,
            ids,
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
        self.ids.swap_remove(i);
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
        self.ids.push(list[last].id);
        self.ids[i] = list[i].id;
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

#[cfg(test)]
mod tests {
    use super::*;
    use pz_characters::CharacterKind;

    type Chr = GameCharacter<()>;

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
                index.taken(&list, id, 1);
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
        // Two of the same id: the first one, and nothing left for the next.
        list = vec![person(3, CharacterKind::Zombie), person(3, CharacterKind::Zombie), person(4, CharacterKind::Zombie)];
        check(&CharacterIndex::new(&list), &list, &everyone);
        list.remove(1);
        check(&CharacterIndex::new(&list), &list, &everyone);
    }
}
