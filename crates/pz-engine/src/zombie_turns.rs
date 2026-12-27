//! `MovingObjectUpdateScheduler`: a zombie nobody can see, or a distant one,
//! does not update every frame; when its turn comes it advances all the time
//! it waited (`GameTime.PerObjectMultiplier`). The game's option "tiered
//! zombie updates" turns it off.
//!
//! The game counts frames (every 2, 4, 8 or 16); here each zombie waits a
//! time, so the steps are equally short at 60 and at 240 FPS and the horde
//! costs the same.
//!
//! A horde of thousands does not fit in a frame even so. The world gives
//! the zombies a time ([`HordeTime`]) and, when they need more, they wait
//! longer: first the ones out of sight, the most those that only stand
//! there, and if that is not enough the ones in sight. The ones at arm's
//! length never do.

use std::time::Duration;

use pz_characters::character::SimContext;
use pz_characters::character::zombie::ZombieTurn;
use pz_lua_api::bind_character_sim::LuaGameCharacter;

use crate::iso_world::IsoWorld;
use crate::sim::FrameSim;

/// Within this distance of a player a zombie updates every frame, unless
/// the horde does not fit in its time.
const CLOSE: f32 = 12.0;
/// Within this one it does whatever happens.
const TOUCHING: f32 = 6.0;
/// A zombie a player can see updates every frame up to here. Beyond it, a
/// step of [`SEEN_FAR`] is about a pixel on the screen.
const SEEN: f32 = 30.0;

/// Seconds between the turns of a distant zombie on a visible square, and
/// of an unseen one by distance.
const SEEN_FAR: f32 = 1.0 / 30.0;
const UNSEEN: [(f32, f32); 3] = [(30.0, 1.0 / 30.0), (60.0, 1.0 / 15.0), (f32::INFINITY, 1.0 / 8.0)];

/// How often the zombies of a kind update.
struct Pace {
    /// Seconds between turns; 0 is every frame.
    wait: f32,
    /// The most they are made to wait when the horde does not fit in its
    /// time: seconds or frames, whichever is longer. On a slow computer the
    /// seconds alone would be every frame, which makes it slower.
    longest: (f32, f32),
    /// They wait longer only once the others already wait their longest.
    seen: bool,
}

const fn pace(wait: f32, longest: (f32, f32), seen: bool) -> Pace {
    Pace { wait, longest, seen }
}

/// The kinds, by [`kind`].
const PACES: [Pace; 12] = [
    pace(0.0, (0.0, 0.0), true),
    // In sight, or close.
    pace(0.0, (1.0 / 20.0, 3.0), true),
    pace(SEEN_FAR, (1.0 / 12.0, 4.0), true),
    // Out of sight, on their way somewhere, by distance. A step has to be
    // well short of a square.
    pace(UNSEEN[0].1, (1.0 / 6.0, 6.0), false),
    pace(UNSEEN[1].1, (1.0 / 2.0, 10.0), false),
    pace(UNSEEN[2].1, (3.0 / 4.0, 16.0), false),
    // The same, running.
    pace(UNSEEN[0].1, (1.0 / 10.0, 4.0), false),
    pace(UNSEEN[1].1, (1.0 / 8.0, 6.0), false),
    pace(UNSEEN[2].1, (1.0 / 8.0, 8.0), false),
    // Out of sight and standing still, after nobody.
    pace(UNSEEN[0].1, (1.0 / 2.0, 12.0), false),
    pace(UNSEEN[1].1, (1.0, 16.0), false),
    pace(UNSEEN[2].1, (1.0, 16.0), false),
];
const ALWAYS: usize = 0;

/// Which of [`PACES`] is a zombie's, at `distance` of the closest player.
fn kind(distance: f32, touching: f32, seen: bool, runs: bool, still: bool) -> usize {
    if distance < touching {
        ALWAYS
    } else if distance < CLOSE || seen && distance < SEEN {
        1
    } else if seen {
        2
    } else {
        let far = UNSEEN.iter().position(|(d, _)| distance < *d).unwrap_or(UNSEEN.len() - 1);
        far + if still {
            9
        } else if runs {
            6
        } else {
            3
        }
    }
}

/// More zombies than this are a horde.
const MANY: usize = 2000;

/// How many times longer one notch makes a wait.
const NOTCH: f32 = 1.25;
/// Enough for every wait to reach its longest.
const NOTCHES: u8 = 24;

/// Seconds between the turns of a [`PACES`] kind in frames of `step`
/// seconds, made longer by `notch`.
fn wait(kind: usize, step: f32, notch: u8) -> f32 {
    let p = &PACES[kind];
    if kind == ALWAYS || notch == 0 {
        return p.wait;
    }
    let wait = p.wait.max(step);
    let longest = p.longest.0.max(p.longest.1 * step).max(wait);
    (wait * NOTCH.powi(i32::from(notch))).min(longest)
}

/// How much longer than usual the zombies wait: the ones out of sight and
/// the ones in sight, in notches.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Stretch {
    unseen: u8,
    seen: u8,
}

impl Stretch {
    fn of(self, kind: usize) -> u8 {
        if PACES[kind].seen {
            self.seen
        } else {
            self.unseen
        }
    }

    /// The least that leaves `counts` zombies of each kind in `most` turns a
    /// frame, or the longest waits there are.
    fn to_fit(counts: &[u32; PACES.len()], step: f32, most: f32) -> Stretch {
        let turns = |s: Stretch| -> f32 {
            counts
                .iter()
                .enumerate()
                .map(|(k, n)| {
                    let wait = wait(k, step, s.of(k));
                    // As [`advance`] does.
                    *n as f32 * if wait <= step * 1.5 { 1.0 } else { step / wait }
                })
                .sum()
        };
        for unseen in 0..=NOTCHES {
            let s = Stretch { unseen, seen: 0 };
            if turns(s) <= most {
                return s;
            }
        }
        (0..=NOTCHES)
            .map(|seen| Stretch { unseen: NOTCHES, seen })
            .find(|s| turns(*s) <= most)
            .unwrap_or(Stretch { unseen: NOTCHES, seen: NOTCHES })
    }

    /// Longer at once, shorter a notch at a time and only when there is room
    /// to spare: shortening every wait brings many turns to the same frame.
    fn towards(self, to: Stretch) -> Stretch {
        let one = |from: u8, to: u8| {
            if to >= from {
                to
            } else if from - to > 1 || to == 0 {
                from - 1
            } else {
                from
            }
        };
        Stretch { unseen: one(self.unseen, to.unseen), seen: one(self.seen, to.seen) }
    }
}

/// The part of a frame the zombies get, and what a turn has been costing.
#[derive(Debug)]
pub struct HordeTime {
    /// Milliseconds a frame; `None` is all they ask for.
    pub allowed: Option<f32>,
    /// What a turn costs lately, in milliseconds.
    turn: f32,
    /// This frame's: what the turns have taken and how many there are.
    spent: f32,
    turns: u32,
    stretch: Stretch,
    /// The kind of each zombie this frame, in list order.
    kinds: Vec<u8>,
    frame: usize,
}

/// A quarter of a frame at 60 a second.
const ALLOWED: f32 = 4.0;
/// However dear they are, this many turns a frame.
const AT_LEAST: f32 = 60.0;

impl Default for HordeTime {
    fn default() -> Self {
        HordeTime { allowed: None, turn: 0.01, spent: 0.0, turns: 0, stretch: Stretch::default(), kinds: Vec::new(), frame: 0 }
    }
}

impl HordeTime {
    /// What a game gives them. `PZ_HORDE_MS` says another, to measure; 0 is
    /// all they ask for.
    pub fn of_a_game() -> Self {
        let asked = std::env::var("PZ_HORDE_MS").ok().and_then(|v| v.parse::<f32>().ok());
        let allowed = Some(asked.unwrap_or(ALLOWED)).filter(|ms| *ms > 0.0);
        HordeTime { allowed, ..Default::default() }
    }

    /// Part of this frame's turns took `time`.
    pub(crate) fn took(&mut self, time: Duration) {
        self.spent += time.as_secs_f32() * 1000.0;
    }

    /// The last frame is over: what its turns cost.
    fn learn(&mut self) {
        if self.turns > 0 {
            // One slow frame (the computer busy with something else) says
            // little.
            let now = (self.spent / self.turns as f32).min(self.turn * 3.0);
            self.turn = (self.turn + (now - self.turn) * 0.1).max(0.0001);
        }
        (self.spent, self.turns) = (0.0, 0);
    }

    /// The turns that fit in a frame.
    fn room(&self) -> Option<f32> {
        self.allowed.map(|ms| (ms / self.turn).max(AT_LEAST))
    }
}

/// Advances the wait of a zombie by a frame of `step` seconds.
fn advance(turn: &mut ZombieTurn, id: i32, step: f32, wait: f32) {
    turn.owed += step;
    // A frame as long as the wait (a slow computer, fast forward) leaves
    // nothing to share out.
    if wait <= step * 1.5 {
        turn.left = 0.0;
    } else {
        // The first wait depends on the zombie: a horde that goes out of
        // sight at once does not take its turns in the same frame.
        let first = wait * (id as f32 * 0.618_034).rem_euclid(1.0) + step * 0.5;
        // When the waits get shorter the ones with more left start again
        // like that too, or they would all come out together from then on.
        turn.left = if turn.left <= 0.0 || turn.left > wait + step { first } else { turn.left.min(wait) } - step;
    }
    // The nearest frame to the moment, not the first one after it.
    if turn.left <= step * 0.5 {
        turn.share = if step > 0.0 { turn.owed / step } else { 1.0 };
        turn.owed = 0.0;
        turn.left = if wait > 0.0 { (turn.left + wait).max(f32::EPSILON) } else { 0.0 };
    } else {
        turn.share = 0.0;
    }
}

impl IsoWorld {
    /// `MovingObjectUpdateScheduler.startFrame`: who updates this frame, and
    /// how much time.
    pub(crate) fn share_out_turns(&mut self, sim: &FrameSim) {
        let tiered = pz_lua_api::bind_core::shared_core().borrow().moving_object_update_scheduler_enabled;
        // Someone driving meets them sooner.
        let players: Vec<(i32, f32, f32, f32)> = crate::world_update::local_players()
            .into_iter()
            .enumerate()
            .filter_map(|(n, p)| {
                p.map(|p| {
                    let p = p.borrow();
                    let touching = if p.path.vehicle.is_some() { CLOSE } else { TOUCHING };
                    (n as i32, p.vars.x, p.vars.y, touching)
                })
            })
            .collect();
        let touching = players.iter().map(|p| p.3).fold(TOUCHING, f32::max);
        let step = sim.time_delta();
        self.horde.learn();
        let mut counts = [0u32; PACES.len()];
        self.horde.kinds.clear();
        // Whether each is in sight is most of what this costs: with
        // thousands, a third of them each frame.
        let looks = if self.zombies.len() > MANY { 3 } else { 1 };
        self.horde.frame = self.horde.frame.wrapping_add(1);
        let frame = self.horde.frame;
        for (i, z) in pz_jobs::boxes_mut(&mut self.zombies, LuaGameCharacter::WAITS).enumerate() {
            let mut k = ALWAYS;
            // One that burns or falls as a ragdoll is never left waiting.
            if tiered && !players.is_empty() && !z.vars.on_fire && !z.vars.ragdoll_fall {
                let (x, y) = (z.vars.x, z.vars.y);
                let distance = players.iter().map(|(_, px, py, _)| (x - px).hypot(y - py)).fold(f32::INFINITY, f32::min);
                if distance >= touching {
                    if distance >= CLOSE && i.wrapping_add(frame) % looks == 0 {
                        let at = (x.floor() as i32, y.floor() as i32, z.vars.z.floor() as i32);
                        z.turn.seen = players
                            .iter()
                            .any(|(n, ..)| pz_lua_api::bind_world::square_queries::square_vis(*n, at.0, at.1, at.2) & 6 != 0);
                    }
                    let seen = distance >= CLOSE && z.turn.seen;
                    k = kind(distance, touching, seen, z.turn.runs, z.turn.still);
                }
            }
            counts[k] += 1;
            self.horde.kinds.push(k as u8);
        }
        // Stopped, nobody takes more than an instant.
        let stretch = match self.horde.room() {
            Some(most) if step > 0.0 => self.horde.stretch.towards(Stretch::to_fit(&counts, step, most)),
            _ => Stretch::default(),
        };
        self.horde.stretch = stretch;
        let waits: [f32; PACES.len()] = std::array::from_fn(|k| wait(k, step, stretch.of(k)));
        for (z, k) in pz_jobs::boxes_mut(&mut self.zombies, LuaGameCharacter::TURN).zip(&self.horde.kinds) {
            let id = z.id;
            advance(&mut z.turn, id, step, waits[usize::from(*k)]);
            self.horde.turns += u32::from(z.turn.share > 0.0);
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
        let usual = |distance, seen| wait(kind(distance, TOUCHING, seen, false, false), 1.0 / 60.0, 0);
        assert_eq!(usual(3.0, false), 0.0);
        assert_eq!(usual(11.0, false), 0.0);
        assert_eq!(usual(29.0, true), 0.0);
        assert!(usual(31.0, true) > 0.0);
        assert!(usual(20.0, false) < usual(50.0, false) && usual(50.0, false) < usual(500.0, false));
        // Standing still or running, no different while there is time.
        for d in [20.0, 50.0, 500.0] {
            for (runs, still) in [(true, false), (false, true)] {
                assert_eq!(wait(kind(d, TOUCHING, false, runs, still), 1.0 / 60.0, 0), usual(d, false));
            }
        }
    }

    /// A horde: how many of each kind, most of them where nobody looks.
    const CROWD: [u32; PACES.len()] = [120, 600, 300, 900, 2500, 1500, 0, 100, 100, 2000, 6000, 5880];

    #[test]
    fn a_horde_that_fits_waits_as_usual() {
        assert_eq!(Stretch::to_fit(&[10, 50, 20, 60, 100, 0, 0, 0, 0, 40, 0, 0], 1.0 / 60.0, 400.0), Stretch::default());
    }

    #[test]
    fn those_out_of_sight_wait_first() {
        let step = 1.0 / 60.0;
        let some = Stretch::to_fit(&CROWD, step, 2500.0);
        assert!(some.unseen > 0 && some.seen == 0, "{some:?}");
        let all = Stretch::to_fit(&CROWD, step, 100.0);
        assert_eq!(all, Stretch { unseen: NOTCHES, seen: NOTCHES });
        // However many there are, those at arm's length never do.
        assert_eq!(wait(ALWAYS, step, NOTCHES), 0.0);
        for (k, p) in PACES.iter().enumerate().skip(1) {
            let longest = wait(k, step, NOTCHES);
            assert!(longest <= p.longest.0.max(p.longest.1 * step) + 1e-6, "{k}: {longest}");
            assert!(longest > p.wait, "{k}: {longest}");
        }
    }

    /// Twenty thousand in a game that begins at 5 frames a second: they end
    /// up in the time they have, whatever it was at first, and none loses or
    /// gains any of its own.
    #[test]
    fn twenty_thousand_fit_in_their_time() {
        const EACH: f32 = 0.006;
        let kinds: Vec<usize> = CROWD.iter().enumerate().flat_map(|(k, n)| vec![k; *n as usize]).collect();
        let mut crowd = vec![ZombieTurn::default(); kinds.len()];
        let mut time = HordeTime { allowed: Some(6.0), ..Default::default() };
        let (mut step, mut world) = (0.2f32, 0.0f64);
        let mut lived = vec![0.0f64; crowd.len()];
        let mut last = Vec::new();
        for frame in 0..900 {
            time.learn();
            let most = time.room().unwrap();
            time.stretch = time.stretch.towards(Stretch::to_fit(&CROWD, step, most));
            for (i, turn) in crowd.iter_mut().enumerate() {
                advance(turn, i as i32, step, wait(kinds[i], step, time.stretch.of(kinds[i])));
                lived[i] += f64::from(turn.share * step);
                time.turns += u32::from(turn.share > 0.0);
            }
            world += f64::from(step);
            let spent = time.turns as f32 * EACH;
            time.took(Duration::from_secs_f32(spent / 1000.0));
            if frame >= 600 {
                last.push(spent);
            }
            // The rest of the frame takes 10 ms; never above 60 a second.
            step = ((spent + 10.0) / 1000.0).max(1.0 / 60.0);
        }
        let mean = last.iter().sum::<f32>() / last.len() as f32;
        let worst = last.iter().copied().fold(0.0, f32::max);
        assert!(mean < 9.0 && worst < mean * 1.6, "{mean} ms, {worst} at worst, {:?}", time.stretch);
        for (turn, lived) in crowd.iter().zip(&lived) {
            assert!((world - lived - f64::from(turn.owed)).abs() < 0.01, "{lived} of {world}");
        }
    }

    #[test]
    fn waits_grow_at_once_and_shrink_slowly() {
        let s = |unseen, seen| Stretch { unseen, seen };
        assert_eq!(s(2, 0).towards(s(9, 3)), s(9, 3));
        assert_eq!(s(9, 3).towards(s(4, 0)), s(8, 2));
        // One notch less is not worth it, except to go back to the usual.
        assert_eq!(s(9, 0).towards(s(8, 0)), s(9, 0));
        assert_eq!(s(1, 0).towards(s(0, 0)), s(0, 0));
    }
}
