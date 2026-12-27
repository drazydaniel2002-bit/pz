//! A fault of the engine in one part of a frame ends that part, not the
//! game.
//!
//! The original wraps much of its frame in `catch (Throwable)`: a broken
//! zombie or a wrong tile is a line in the log. Here the same fault is a
//! panic, which would close the window with the last minutes unsaved. In the
//! windowed game each part of the frame ([`part`]) stops where it is, says so
//! once and lets the rest go on; whoever was lent to another list goes home
//! (`IsoWorld::call_back_lent`). The tests and the headless runs still stop
//! at the first fault.

pub mod times;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe, PanicHookInfo};
use std::sync::Mutex;

/// How many times the same fault is written down.
const SAID: u32 = 3;

thread_local! {
    /// The frame runs on one thread.
    static CONTAINED: Cell<bool> = const { Cell::new(false) };
    static FAULTS: RefCell<HashMap<String, u32>> = RefCell::new(HashMap::new());
}

/// Whether a fault ends only its part of the frame.
pub fn contained() -> bool {
    CONTAINED.get()
}

/// From here on the faults of a part stay in it, and the same one is not
/// written sixty times a second.
pub fn contain_faults() {
    if CONTAINED.replace(true) {
        return;
    }
    let before = std::panic::take_hook();
    let seen: Mutex<HashMap<String, u32>> = Mutex::new(HashMap::new());
    std::panic::set_hook(Box::new(move |info: &PanicHookInfo<'_>| {
        let at = info.location().map(|l| l.to_string()).unwrap_or_default();
        let times = {
            let mut seen = seen.lock().unwrap_or_else(|p| p.into_inner());
            let n = seen.entry(at.clone()).or_default();
            *n = n.saturating_add(1);
            *n
        };
        if times <= SAID {
            before(info);
        }
        if times == SAID {
            eprintln!("Cuarentena: el fallo de {at} se repite; no se apunta mas");
        }
    }));
}

/// Writes down a fault of `name`, the first times.
pub fn note(name: &str, why: &dyn std::fmt::Display) {
    let times = FAULTS.with(|f| {
        let mut f = f.borrow_mut();
        let n = f.entry(format!("{name}: {why}")).or_default();
        *n = n.saturating_add(1);
        *n
    });
    if times <= SAID {
        eprintln!("ERROR: Cuarentena: fallo del motor en {name}; el juego sigue: {why}");
    }
}

/// Runs one part of a frame, and counts what it takes. `None` when a fault
/// ended it.
pub fn part<R>(name: &'static str, f: impl FnOnce() -> R) -> Option<R> {
    times::of(name, || one_of_many(name, f))
}

/// The same for what a frame does hundreds of times, which is not timed.
pub fn one_of_many<R>(name: &str, f: impl FnOnce() -> R) -> Option<R> {
    if !contained() {
        return Some(f());
    }
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(r) => Some(r),
        Err(panic) => {
            let why = panic.downcast_ref::<String>().map(String::as_str);
            note(name, &why.or_else(|| panic.downcast_ref::<&str>().copied()).unwrap_or("?"));
            None
        }
    }
}

#[cfg(test)]
pub(crate) fn contain_in_this_test() {
    CONTAINED.set(true);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fault_ends_its_part_and_the_rest_goes_on() {
        contain_in_this_test();
        let mut done = Vec::new();
        for i in 0..5 {
            let r = part("prueba", || {
                if i % 2 == 1 {
                    let nothing: Option<i32> = None;
                    nothing.expect("nada");
                }
                i
            });
            done.push(r);
        }
        assert_eq!(done, [Some(0), None, Some(2), None, Some(4)]);
        assert_eq!(FAULTS.with(|f| f.borrow().values().sum::<u32>()), 2);
    }
}
