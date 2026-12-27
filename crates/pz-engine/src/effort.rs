//! Whether the processor keeps up with the frames. What nobody would miss
//! (how often the menus are drawn again, the steps of the zombies out of
//! sight) takes less while it does not.
use std::cell::Cell;
use std::time::Duration;

/// Of the time a frame has, more than this is being late and less than that
/// is having some left. The rest of it is for the graphics card's commands
/// and for the frames that take longer.
const LATE: f32 = 0.8;
const EASY: f32 = 0.55;

#[derive(Clone, Copy, Default)]
struct Effort {
    /// What a frame takes lately, of the time it has.
    taken: f32,
    short: f32,
}

impl Effort {
    fn frame(mut self, taken: f32) -> Self {
        // One long frame says little.
        self.taken += (taken.min(2.0) - self.taken) * 0.05;
        if self.taken > LATE {
            self.short = (self.short + 1.0 / 60.0).min(1.0);
        } else if self.taken < EASY {
            self.short = (self.short - 1.0 / 240.0).max(0.0);
        }
        self
    }
}

thread_local! {
    static NOW: Cell<Effort> = const { Cell::new(Effort { taken: 0.0, short: 0.0 }) };
}

/// A frame of the game took `work` of the `budget` it had.
pub fn frame(work: Duration, budget: Duration) {
    NOW.set(NOW.get().frame(work.as_secs_f32() / budget.as_secs_f32().max(0.001)));
}

/// From 0, frames have time to spare, to 1: for a good while they have not.
pub fn short_of_time() -> f32 {
    NOW.get().short
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_gives_way_soon_and_comes_back_slowly() {
        let run = |mut e: Effort, taken: f32, frames: usize| {
            (0..frames).for_each(|_| e = e.frame(taken));
            e
        };
        let calm = run(Effort::default(), 0.4, 600);
        assert_eq!(calm.short, 0.0);
        // A hitch is not being late.
        assert_eq!(run(calm, 9.0, 3).short, 0.0);
        let late = run(calm, 1.3, 120);
        assert_eq!(late.short, 1.0);
        // Neither one nor the other: it stays, or it would come and go.
        assert_eq!(run(late, 0.7, 600).short, 1.0);
        let after = run(late, 0.4, 120).short;
        assert!((0.5..1.0).contains(&after), "{after}");
        assert_eq!(run(late, 0.4, 600).short, 0.0);
    }
}
