//! What each part of a frame costs the processor. The log of a session says
//! it at the end, so a slow computer tells where its time goes.
use std::cell::{Cell, RefCell};
use std::time::Instant;

struct Spent {
    name: &'static str,
    ms: f64,
    /// The dearest single time.
    worst: f64,
    /// Since the last [`end_of_frame`].
    now: f64,
}

/// A frame that takes this long is seen: the log says what it was.
const LONG: f64 = 200.0;
/// How many of them are told.
const TOLD: u32 = 200;
/// Frames that show as a jerk at 30 and at 20 pictures a second.
const JERKS: [f64; 2] = [33.4, 50.0];

thread_local! {
    static ON: Cell<bool> = const { Cell::new(false) };
    /// What the parts inside the running one have taken.
    static INSIDE: Cell<f64> = const { Cell::new(0.0) };
    static LONG_ONES: Cell<u32> = const { Cell::new(0) };
    /// How many took longer than each of [`JERKS`], and the longest.
    static JERKY: Cell<([u32; 2], f64)> = const { Cell::new(([0; 2], 0.0)) };
    static BEGUN: Cell<Option<Instant>> = const { Cell::new(None) };
    static SPENT: RefCell<(u32, Vec<Spent>)> = const { RefCell::new((0, Vec::new())) };
    /// How many of each thing there were, over all the frames.
    static COUNTED: RefCell<Vec<(&'static str, u64)>> = const { RefCell::new(Vec::new()) };
}

/// Starts counting, from nothing.
pub fn start() {
    ON.set(true);
    INSIDE.set(0.0);
    LONG_ONES.set(0);
    JERKY.set(([0; 2], 0.0));
    BEGUN.set(Some(Instant::now()));
    SPENT.with(|s| *s.borrow_mut() = (0, Vec::new()));
    COUNTED.with(|c| c.borrow_mut().clear());
}

/// This frame had `n` of the things called `name`.
pub fn count(name: &'static str, n: usize) {
    if !ON.get() || n == 0 {
        return;
    }
    COUNTED.with(|c| {
        let c = &mut *c.borrow_mut();
        match c.iter_mut().find(|(k, _)| *k == name) {
            Some((_, sum)) => *sum += n as u64,
            None => c.push((name, n as u64)),
        }
    });
}

/// The frame ended. One that kept the player waiting is told, with the parts
/// that took the time.
pub fn end_of_frame() {
    if !ON.get() { return; }
    let line = SPENT.with(|s| {
        let parts = &mut s.borrow_mut().1;
        let total: f64 = parts.iter().map(|p| p.now).sum();
        let (mut jerky, worst) = JERKY.get();
        jerky.iter_mut().zip(JERKS).for_each(|(n, at)| *n += u32::from(total > at));
        JERKY.set((jerky, worst.max(total)));
        let mut line = None;
        if total >= LONG && LONG_ONES.get() < TOLD {
            LONG_ONES.set(LONG_ONES.get() + 1);
            let mut dear: Vec<(&str, f64)> = parts.iter().filter(|p| p.now >= 10.0).map(|p| (p.name, p.now)).collect();
            dear.sort_by(|a, b| b.1.total_cmp(&a.1));
            let list: Vec<String> = dear.iter().map(|(name, ms)| format!("{name} {ms:.0}")).collect();
            let at = BEGUN.get().map_or(0.0, |b| b.elapsed().as_secs_f64());
            line = Some(format!("a frame took {total:.0} ms, {at:.1} s into the game: {}", list.join(", ")));
        }
        parts.iter_mut().for_each(|p| p.now = 0.0);
        line
    });
    if let Some(line) = line { println!("{line}"); }
}

/// A frame of play went by.
pub fn frame() {
    if ON.get() {
        SPENT.with(|s| s.borrow_mut().0 += 1);
    }
}

/// Runs `f`; its time counts for `name`, without that of the parts in it.
pub fn of<R>(name: &'static str, f: impl FnOnce() -> R) -> R {
    if !ON.get() {
        return f();
    }
    let outer = INSIDE.replace(0.0);
    let start = Instant::now();
    let result = f();
    let ms = start.elapsed().as_secs_f64() * 1000.0;
    let own = (ms - INSIDE.get()).max(0.0);
    INSIDE.set(outer + ms);
    SPENT.with(|s| {
        let parts = &mut s.borrow_mut().1;
        match parts.iter_mut().find(|p| p.name == name) {
            Some(p) => {
                p.ms += own;
                p.now += own;
                p.worst = p.worst.max(own);
            }
            None => parts.push(Spent { name, ms: own, worst: own, now: own }),
        }
    });
    result
}

/// `name mean (worst)` in milliseconds per frame, the dearest first.
pub fn summary() -> Option<String> {
    SPENT.with(|s| {
        let (frames, parts) = &mut *s.borrow_mut();
        if *frames == 0 {
            return None;
        }
        parts.sort_by(|a, b| b.ms.total_cmp(&a.ms));
        let each = f64::from(*frames);
        let total: f64 = parts.iter().map(|p| p.ms).sum::<f64>() / each;
        let list: Vec<String> = parts
            .iter()
            .filter(|p| p.ms / each >= 0.005 || p.worst >= 5.0)
            .map(|p| format!("{} {:.2} ({:.1})", p.name, p.ms / each, p.worst))
            .collect();
        let counted: Vec<String> =
            COUNTED.with(|c| c.borrow().iter().map(|(name, n)| format!("{name} {:.0}", *n as f64 / each)).collect());
        let counted = if counted.is_empty() { String::new() } else { format!("; {}", counted.join(", ")) };
        let ([slow, slower], worst) = JERKY.get();
        Some(format!("{total:.2} ms per frame in {frames} frames ({slow} over 33 ms, {slower} over 50, the longest {worst:.0}): {}{counted}", list.join(", ")))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_part_does_not_count_what_is_inside_it() {
        start();
        let wait = |ms| std::thread::sleep(std::time::Duration::from_millis(ms));
        of("fuera", || {
            wait(4);
            of("dentro", || wait(30));
        });
        count("zombis", 30);
        frame();
        let told = summary().expect("one frame went by");
        assert!(told.find("dentro") < told.find("fuera"), "{told}");
        assert!(told.ends_with("; zombis 30"), "{told}");
        ON.set(false);
        of("nada", || ());
        assert!(!summary().unwrap_or_default().contains("nada"));
    }
}
