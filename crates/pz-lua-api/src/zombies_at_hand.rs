//! Zombies seen from Lua.
//!
//! The engine keeps its zombies in a plain list so that a horde can be
//! updated on several cores; the other characters live in shared cells, and
//! a Lua object needs one. While the engine runs Lua it puts its list "at
//! hand" ([`with`]). A zombie Lua asks about is swapped into a cell of its
//! own and swapped back when that call ends, so the list never changes order
//! and a horde that Lua does not look at costs nothing.
//!
//! The Lua object of a zombie stays the same for as long as the zombie is in
//! the list, and a script may keep it from one tick to the next: using it
//! brings the zombie back ([`bring`]). One that Lua kept after its zombie
//! left answers as a dead body without a square.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use pz_characters::character::CharacterKind;
use pz_characters::CharacterList;
use pz_kahlua::Value;

use crate::bind_character_sim::{character_value, forget_character, LuaGameCharacter, LuaGameCharacterRef};
use crate::bind_characters::LuaItem;

/// Cells kept for zombies nobody is looking at.
const SPARE: usize = 256;

#[derive(Default)]
struct Hand {
    list: CharacterList<LuaItem>,
    /// Zombies whose body is in their cell now: (place in the list, id).
    out: Vec<(usize, i32)>,
    /// The places in `out`.
    is_out: rustc_hash::FxHashSet<usize>,
    /// The ids in `out`, and those of kept zombies that are not in the list.
    settled: rustc_hash::FxHashSet<i32>,
}

/// The cell of a zombie Lua knows.
struct Known {
    cell: LuaGameCharacterRef,
    /// Its place in the list the last time.
    at: usize,
}

thread_local! {
    static HAND: RefCell<Option<Hand>> = const { RefCell::new(None) };
    /// Cells left by the last [`tidy`]: a big horde that Lua has looked at
    /// once is not gone through at every call.
    static ALIVE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static CELLS: RefCell<HashMap<i32, Known>> = RefCell::new(HashMap::new());
}

fn blank(id: i32) -> LuaGameCharacter {
    let sm = crate::bind_registry::shared_script_manager();
    let mut c = LuaGameCharacter::new(&sm, CharacterKind::Zombie);
    c.id = id;
    c.health = 0.0;
    c
}

/// Runs `f`, which runs Lua, with `zombies` at hand. Nested calls see an
/// empty list, as their caller already lent it.
pub fn with<R>(zombies: &mut CharacterList<LuaItem>, f: impl FnOnce() -> R) -> R {
    /// Gives the list back even if `f` unwinds.
    struct Back<'a> {
        zombies: &'a mut CharacterList<LuaItem>,
        outer: Option<Hand>,
    }
    impl Drop for Back<'_> {
        fn drop(&mut self) {
            let hand = HAND.with(|h| std::mem::replace(&mut *h.borrow_mut(), self.outer.take()));
            let Some(mut hand) = hand else { return };
            for (at, id) in hand.out.drain(..) {
                let cell = CELLS.with(|c| c.borrow().get(&id).map(|k| k.cell.clone()));
                if let Some(cell) = cell {
                    if let Ok(mut body) = cell.try_borrow_mut() {
                        std::mem::swap(&mut *body, &mut *hand.list[at]);
                    }
                }
            }
            // Zombies added while the list was away go after the others.
            hand.list.append(self.zombies);
            *self.zombies = hand.list;
            tidy(self.zombies);
        }
    }
    let hand = Hand { list: std::mem::take(zombies), ..Hand::default() };
    let outer = HAND.with(|h| h.borrow_mut().replace(hand));
    let back = Back { zombies, outer };
    let r = f();
    drop(back);
    r
}

/// Forgets the cells of zombies that are gone once there are many.
fn tidy(zombies: &CharacterList<LuaItem>) {
    let known = CELLS.with(|c| c.borrow().len());
    if known <= SPARE.max(ALIVE.get() * 2) {
        return;
    }
    let alive: std::collections::HashSet<i32> = zombies.iter().map(|z| z.id).collect();
    let gone: Vec<LuaGameCharacterRef> = CELLS.with(|c| {
        let mut cells = c.borrow_mut();
        let ids: Vec<i32> = cells.keys().copied().filter(|id| !alive.contains(id)).collect();
        ids.iter().filter_map(|id| cells.remove(id)).map(|k| k.cell).collect()
    });
    ALIVE.set(known - gone.len());
    for chr in &gone {
        forget_character(chr);
        crate::bind_body::forget_character(chr);
    }
}

/// The body of a zombie Lua made, for the engine's list. Its Lua object
/// goes on meaning the same zombie, `id` from now on. `None` while a call
/// still holds it.
pub fn adopt(cell: &LuaGameCharacterRef, id: i32) -> Option<Box<LuaGameCharacter>> {
    let mut body = blank(id);
    std::mem::swap(&mut *cell.try_borrow_mut().ok()?, &mut body);
    body.id = id;
    CELLS.with(|c| c.borrow_mut().insert(id, Known { cell: cell.clone(), at: usize::MAX }));
    Some(Box::new(body))
}

/// Forgets every zombie (the world closed).
pub fn clear() {
    CELLS.with(|c| c.borrow_mut().clear());
    ALIVE.set(0);
}

fn take_out(at: usize, id: i32) -> Option<LuaGameCharacterRef> {
    let known = CELLS.with(|c| {
        c.borrow_mut().get_mut(&id).map(|k| {
            k.at = at;
            k.cell.clone()
        })
    });
    let cell = known.unwrap_or_else(|| {
        let cell = Rc::new(RefCell::new(blank(id)));
        CELLS.with(|c| c.borrow_mut().insert(id, Known { cell: cell.clone(), at }));
        cell
    });
    HAND.with(|h| {
        let mut h = h.borrow_mut();
        let hand = h.as_mut()?;
        if !hand.is_out.contains(&at) {
            let mut body = cell.try_borrow_mut().ok()?;
            std::mem::swap(&mut *body, &mut *hand.list[at]);
            // What stands in for it in the list still says who it is.
            hand.list[at].id = id;
            hand.out.push((at, id));
            hand.is_out.insert(at);
            hand.settled.insert(id);
        }
        Some(())
    })?;
    Some(cell)
}

/// Where zombie `id` is in the list, if it was at `was`. Those that left
/// since moved it a little to the front.
fn find(list: &CharacterList<LuaItem>, id: i32, was: usize) -> Option<usize> {
    let end = was.saturating_add(1).min(list.len());
    let near = end.saturating_sub(64);
    (near..end).rev().find(|&at| list[at].id == id).or_else(|| list.iter().position(|z| z.id == id))
}

/// Lua uses a zombie it may have kept from an earlier tick: if its body is
/// in the list, it goes to its cell. Cheap when it is there already.
pub(crate) fn bring(cell: &LuaGameCharacterRef) {
    // Someone is using the body, so it is there.
    let Ok(id) = cell.try_borrow().map(|z| z.id) else { return };
    let missing = HAND.with(|h| h.try_borrow().is_ok_and(|h| h.as_ref().is_some_and(|h| !h.settled.contains(&id))));
    if !missing {
        return;
    }
    // One that Lua has just made is in its cell until the engine takes it.
    let was = CELLS.with(|c| c.borrow().get(&id).filter(|k| Rc::ptr_eq(&k.cell, cell)).map(|k| k.at));
    let Some(was) = was else { return };
    let at = HAND.with(|h| {
        let mut h = h.borrow_mut();
        let hand = h.as_mut()?;
        let at = find(&hand.list, id, was);
        if at.is_none() {
            hand.settled.insert(id);
        }
        at
    });
    if let Some(at) = at {
        take_out(at, id);
    }
}

/// The places of the zombies `keep` chooses. Those already in Lua's hands
/// are asked in their cell.
fn places(keep: impl Fn(&LuaGameCharacter) -> bool) -> Vec<(usize, i32)> {
    HAND.with(|h| {
        let h = h.borrow();
        let Some(hand) = h.as_ref() else { return Vec::new() };
        let out: HashMap<usize, i32> = hand.out.iter().copied().collect();
        hand.list
            .iter()
            .enumerate()
            .filter(|(at, z)| match out.get(at) {
                None => z.is_zombie() && keep(z),
                Some(id) => CELLS.with(|c| {
                    c.borrow().get(id).is_some_and(|k| k.cell.try_borrow().is_ok_and(|z| keep(&z)))
                }),
            })
            .map(|(at, z)| (at, z.id))
            .collect()
    })
}

fn values(places: Vec<(usize, i32)>) -> Vec<Value> {
    places.into_iter().filter_map(|(at, id)| take_out(at, id)).map(|cell| character_value(&cell)).collect()
}

/// `IsoCell.getZombieList()`: every zombie of the cell.
pub fn all() -> Vec<Value> {
    values(places(|_| true))
}

/// The zombies whose square is `(x, y, z)`.
pub fn on_square(x: i32, y: i32, z: i32) -> Vec<Value> {
    values(places(|c| c.path.current_square == Some((x, y, z))))
}

/// The Lua object of zombie `id`, if it is at hand.
pub fn by_id(id: i32) -> Option<Value> {
    values(places(|c| c.id == id)).into_iter().next()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn horde(ids: &[i32]) -> CharacterList<LuaItem> {
        ids.iter()
            .map(|&id| {
                let mut z = blank(id);
                z.health = 1.0;
                z.path.current_square = Some((id, 0, 0));
                Box::new(z)
            })
            .collect()
    }

    #[test]
    fn a_zombie_goes_to_lua_and_comes_back_changed() {
        let mut zombies = horde(&[7, 8, 9]);
        let first = with(&mut zombies, || {
            assert_eq!(all().len(), 3);
            let v = by_id(8).unwrap();
            assert!(on_square(8, 0, 0)[0].raw_equals(&v));
            crate::bind_character_sim::chr_from_value(&v).unwrap().borrow_mut().health = 0.25;
            v
        });
        assert_eq!(zombies.iter().map(|z| z.id).collect::<Vec<_>>(), [7, 8, 9]);
        assert_eq!(zombies[1].health, 0.25);
        let second = with(&mut zombies, || by_id(8).unwrap());
        assert!(first.raw_equals(&second), "the same zombie is the same object");
        // Nothing is at hand outside.
        assert!(by_id(8).is_none());
    }

    #[test]
    fn a_zombie_that_left_reads_as_dead() {
        let mut zombies = horde(&[7]);
        let kept = with(&mut zombies, || by_id(7).unwrap());
        zombies.clear();
        let cell = crate::bind_character_sim::chr_from_value(&kept).unwrap();
        assert_eq!(cell.borrow().health, 0.0);
        assert_eq!(cell.borrow().path.current_square, None);
    }

    #[test]
    fn a_zombie_kept_from_an_earlier_tick_is_still_that_zombie() {
        let mut zombies = horde(&(0..200).collect::<Vec<_>>());
        let kept = with(&mut zombies, || by_id(150).unwrap());
        let health = |v: &Value| crate::bind_character_sim::chr_from_value(v).unwrap().borrow().health;
        // Some leave before it, and it is hurt meanwhile.
        for gone in [0, 3, 90] {
            zombies.remove(gone);
        }
        zombies.iter_mut().find(|z| z.id == 150).unwrap().health = 0.5;
        with(&mut zombies, || {
            assert_eq!(health(&kept), 0.5);
            crate::bind_character_sim::chr_from_value(&kept).unwrap().borrow_mut().health = 0.25;
            assert_eq!(health(&kept), 0.25);
            assert_eq!(all().len(), 197);
        });
        assert_eq!(zombies.iter().find(|z| z.id == 150).unwrap().health, 0.25);
        assert_eq!(zombies.iter().filter(|z| z.health == 0.0).count(), 0);
        // Many leave: it is looked for everywhere.
        zombies.drain(..100);
        with(&mut zombies, || assert_eq!(health(&kept), 0.25));
        zombies.retain(|z| z.id != 150);
        with(&mut zombies, || assert_eq!(health(&kept), 0.0));
    }

    #[test]
    fn a_zombie_lua_made_joins_the_list_and_stays_the_same_object() {
        let made = Rc::new(RefCell::new(blank(0)));
        made.borrow_mut().health = 0.75;
        let value = character_value(&made);
        let mut zombies = horde(&[7]);
        zombies.push(adopt(&made, 8).unwrap());
        assert_eq!((zombies[1].id, zombies[1].health), (8, 0.75));
        with(&mut zombies, || {
            assert!(by_id(8).unwrap().raw_equals(&value));
            assert_eq!(made.borrow().health, 0.75);
            made.borrow_mut().health = 0.5;
        });
        assert_eq!(zombies[1].health, 0.5);
    }

    #[test]
    fn the_list_comes_back_when_lua_fails() {
        let mut zombies = horde(&[1, 2]);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with(&mut zombies, || {
                by_id(2).unwrap();
                panic!("x")
            })
        }));
        assert!(r.is_err());
        assert_eq!(zombies[1].health, 1.0);
    }
}
