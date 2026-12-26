//! `MovingObjectUpdateScheduler`: a zombie nobody can see, or a distant one,
//! does not update every frame; when its turn comes it advances all the time
//! it waited (`GameTime.PerObjectMultiplier`). The game's option "tiered
//! zombie updates" turns it off.
//!
//! The game counts frames (every 2, 4, 8 or 16); here each zombie waits a
//! time, so the steps are equally short at 60 and at 240 FPS and the horde
//! costs the same.

use pz_characters::character::SimContext;
use pz_characters::character::zombie::ZombieTurn;

use crate::iso_world::IsoWorld;
use crate::sim::FrameSim;

/// Within this distance of a player a zombie updates every frame.
const CLOSE: f32 = 12.0;
/// A zombie a player can see updates every frame up to here. Beyond it, a
/// step of [`SEEN_FAR`] is about a pixel on the screen.
const SEEN: f32 = 30.0;

/// Seconds between the turns of a distant zombie on a visible square, and
/// of an unseen one by distance.
const SEEN_FAR: f32 = 1.0 / 30.0;
const UNSEEN: [(f32, f32); 3] = [(30.0, 1.0 / 30.0), (60.0, 1.0 / 15.0), (f32::INFINITY, 1.0 / 8.0)];

/// Seconds between the turns of a zombie at `distance` of the closest
/// player; 0 is every frame.
fn wait(distance: f32, seen: bool) -> f32 {
    if distance < CLOSE || seen && distance < SEEN {
        0.0
    } else if seen {
        SEEN_FAR
    } else {
        UNSEEN.iter().find(|(d, _)| distance < *d).map_or(0.0, |(_, w)| *w)
    }
}

/// Advances the wait of a zombie by a frame of `step` seconds.
fn advance(turn: &mut ZombieTurn, id: i32, step: f32, wait: f32) {
    turn.owed += step;
    // A frame as long as the wait (a slow computer, fast forward) leaves
    // nothing to share out.
    if wait <= step * 1.5 {
        turn.left = 0.0;
    } else if turn.left <= 0.0 {
        // The first wait depends on the zombie: a horde that goes out of
        // sight at once does not take its turns in the same frame.
        turn.left = wait * (id as f32 * 0.618_034).rem_euclid(1.0).max(f32::EPSILON);
    } else {
        turn.left = turn.left.min(wait);
    }
    turn.left -= step;
    // The nearest frame to the moment, not the first one after it.
    if turn.left <= step * 0.5 {
        turn.share = if step > 0.0 { turn.owed / step } else { 1.0 };
        turn.owed = 0.0;
        turn.left = if wait <= step * 1.5 { 0.0 } else { (turn.left + wait).max(f32::EPSILON) };
    } else {
        turn.share = 0.0;
    }
}

impl IsoWorld {
    /// `MovingObjectUpdateScheduler.startFrame`: who updates this frame, and
    /// how much time.
    pub(crate) fn share_out_turns(&mut self, sim: &FrameSim) {
        let tiered = pz_lua_api::bind_core::shared_core().borrow().moving_object_update_scheduler_enabled;
        let players: Vec<(i32, f32, f32)> = crate::world_update::local_players()
            .into_iter()
            .enumerate()
            .filter_map(|(n, p)| p.map(|p| (n as i32, p.borrow().vars.x, p.borrow().vars.y)))
            .collect();
        let step = sim.time_delta();
        for z in &mut self.zombies {
            let mut every = 0.0;
            // One that burns or falls as a ragdoll is never left waiting.
            if tiered && !players.is_empty() && !z.vars.on_fire && !z.vars.ragdoll_fall {
                let (x, y) = (z.vars.x, z.vars.y);
                let distance = players.iter().map(|(_, px, py)| (x - px).hypot(y - py)).fold(f32::INFINITY, f32::min);
                if distance >= CLOSE {
                    let at = (x.floor() as i32, y.floor() as i32, z.vars.z.floor() as i32);
                    let seen = players
                        .iter()
                        .any(|(n, ..)| pz_lua_api::bind_world::square_queries::square_vis(*n, at.0, at.1, at.2) & 6 != 0);
                    every = wait(distance, seen);
                }
            }
            let id = z.id;
            advance(&mut z.zombie.turn, id, step, every);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whatever the frame rate and however it wanders, a zombie lives the
    /// same time as the world and takes steps no longer than its wait.
    #[test]
    fn no_time_is_lost_or_made_up() {
        for fps in [30.0f32, 60.0, 144.0, 240.0] {
            for every in [0.0, SEEN_FAR, UNSEEN[1].1, UNSEEN[2].1] {
                let mut turn = ZombieTurn::default();
                let (mut world, mut lived, mut longest, mut turns) = (0.0f64, 0.0f64, 0.0f32, 0);
                for frame in 0..4000 {
                    // Frames of uneven length.
                    let step = (1.0 + 0.4 * (frame as f32 * 1.7).sin()) / fps;
                    world += f64::from(step);
                    advance(&mut turn, 7, step, every);
                    if turn.share > 0.0 {
                        lived += f64::from(turn.share * step);
                        longest = longest.max(turn.share * step);
                        turns += 1;
                    }
                }
                assert!((world - lived - f64::from(turn.owed)).abs() < 1e-3, "{fps} {every}: {lived} of {world}");
                assert!(longest <= every.max(1.4 / fps) + 1.5 / fps, "{fps} {every}: a step of {longest}");
                let expected = world as f32 / every.max(1.0 / fps);
                assert!((turns as f32) < expected * 1.25 + 2.0, "{fps} {every}: {turns} turns, not {expected}");
            }
        }
    }

    #[test]
    fn a_crowd_does_not_take_its_turn_at_once() {
        let mut crowd = vec![ZombieTurn::default(); 1000];
        let mut busiest = 0;
        for _ in 0..120 {
            for (id, turn) in crowd.iter_mut().enumerate() {
                advance(turn, id as i32, 1.0 / 60.0, 1.0 / 15.0);
            }
            busiest = busiest.max(crowd.iter().filter(|t| t.share > 0.0).count());
        }
        assert!((240..320).contains(&busiest), "{busiest} of 1000 in one frame");
    }

    #[test]
    fn back_in_sight_it_updates_in_that_very_frame() {
        let mut turn = ZombieTurn::default();
        let step = 1.0 / 60.0;
        for _ in 0..50 {
            advance(&mut turn, 3, step, 1.0 / 8.0);
        }
        while turn.share > 0.0 {
            advance(&mut turn, 3, step, 1.0 / 8.0);
        }
        advance(&mut turn, 3, step, 0.0);
        assert!(turn.share >= 2.0, "{turn:?}");
        advance(&mut turn, 3, step, 0.0);
        assert_eq!(turn.share, 1.0);
    }

    #[test]
    fn close_or_visible_zombies_always_update() {
        assert_eq!(wait(3.0, false), 0.0);
        assert_eq!(wait(29.0, true), 0.0);
        assert!(wait(31.0, true) > 0.0);
        assert!(wait(20.0, false) < wait(50.0, false) && wait(50.0, false) < wait(500.0, false));
    }
}
