//! The characters keep out of one another: after everyone has decided where
//! to go and before anyone moves, the ones that would overlap are pushed
//! apart. Someone running into a zombie stumbles, and may fall.

/// Someone about to move.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Body {
    pub x: f32,
    pub y: f32,
    pub level: i32,
    pub radius: f32,
    /// How little it gives way.
    pub weight: f32,
    /// How many frames it moves in this one, or 0 if it stays where it is
    /// (`crate::zombie_turns`).
    pub turn: f32,
}

/// Two that touch, by their place in the list, and where the second is from
/// the first.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Touch {
    pub a: usize,
    pub b: usize,
}

/// How much of an overlap is left after a thirtieth of a second.
const LEFT_OVER: f32 = 0.6;
/// The most one is pushed in a frame, in squares.
const FARTHEST: f32 = 0.12;
/// The same for one that moves several frames at once.
const FARTHEST_AT_ONCE: f32 = 0.36;

/// The table of squares is this wide and tall, and starts again after that:
/// a crowd around one player has each to itself.
const WIDE: i32 = 128;

/// A square's place in the table.
fn slot((x, y, _): (i32, i32, i32)) -> usize {
    ((y & (WIDE - 1)) * WIDE + (x & (WIDE - 1))) as usize
}

/// The pushes that keep `bodies` apart, `ticks` thirtieths of a second
/// later, and who touches whom. `open` says whether nothing stands between
/// two neighbouring squares.
pub(crate) fn push_apart(
    bodies: &[Body],
    ticks: f32,
    mut open: impl FnMut((i32, i32, i32), (i32, i32, i32)) -> bool,
    mut touches: impl FnMut(Touch),
) -> Vec<(f32, f32)> {
    let mut pushes = vec![(0.0f32, 0.0f32); bodies.len()];
    let squares: Vec<(i32, i32, i32)> = bodies.iter().map(|b| (b.x.floor() as i32, b.y.floor() as i32, b.level)).collect();
    // How much of an overlap each undoes. Most have the same turn.
    let mut last_turn = (f32::NAN, 0.0);
    let shares: Vec<f32> = bodies
        .iter()
        .map(|b| {
            if b.turn != last_turn.0 {
                last_turn = (b.turn, 1.0 - LEFT_OVER.powf((ticks * b.turn).clamp(0.0, 4.0)));
            }
            last_turn.1
        })
        .collect();
    // The last one on each square of the table, and the one before it.
    let mut last = vec![u32::MAX; (WIDE * WIDE) as usize];
    let mut before = vec![u32::MAX; bodies.len()];
    for (i, at) in squares.iter().enumerate() {
        before[i] = std::mem::replace(&mut last[slot(*at)], i as u32);
    }
    // Of a horde most wait: only the ones that move look around.
    for (n, one) in bodies.iter().enumerate().filter(|(_, b)| b.turn > 0.0) {
        let at = squares[n];
        for (dx, dy) in [(0, 0), (-1, 0), (1, 0), (0, -1), (0, 1), (-1, -1), (1, -1), (-1, 1), (1, 1)] {
            let there = (at.0 + dx, at.1 + dy, at.2);
            let mut j = last[slot(there)];
            while j != u32::MAX {
                let m = j as usize;
                j = before[m];
                let other = &bodies[m];
                // Another square with the same place, or two that move,
                // which find each other.
                if squares[m] != there || m == n || other.turn > 0.0 && m > n {
                    continue;
                }
                let reach = one.radius + other.radius;
                let (vx, vy) = (one.x - other.x, one.y - other.y);
                if vx * vx + vy * vy >= reach * reach || there != at && !open(at, there) {
                    continue;
                }
                // From the first of the list to the second.
                let (k, i) = (m.min(n), m.max(n));
                let (o, b) = (&bodies[k], &bodies[i]);
                let (vx, vy) = (b.x - o.x, b.y - o.y);
                let d = (vx * vx + vy * vy).sqrt();
                // On the same spot: each to its own side.
                let (ux, uy) = if d > 1.0e-3 {
                    (vx / d, vy / d)
                } else {
                    let a = (i as f32) * 2.399_963;
                    (a.cos(), a.sin())
                };
                let mine = (reach - d) * shares[i];
                let mine = mine * o.weight / (b.weight + o.weight);
                let theirs = (reach - d) * shares[k];
                let theirs = theirs - theirs * o.weight / (b.weight + o.weight);
                pushes[i].0 += ux * mine;
                pushes[i].1 += uy * mine;
                pushes[k].0 -= ux * theirs;
                pushes[k].1 -= uy * theirs;
                touches(Touch { a: k, b: i });
            }
        }
    }
    for (p, b) in pushes.iter_mut().zip(bodies) {
        let farthest = (FARTHEST * b.turn).clamp(FARTHEST, FARTHEST_AT_ONCE);
        let len = (p.0 * p.0 + p.1 * p.1).sqrt();
        if len > farthest {
            *p = (p.0 / len * farthest, p.1 / len * farthest);
        }
    }
    pushes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: f32, y: f32) -> Body {
        Body { x, y, level: 0, radius: 0.3, weight: 1.0, turn: 1.0 }
    }

    fn settle(bodies: &mut [Body], steps: usize, open: bool) {
        for _ in 0..steps {
            let pushes = push_apart(bodies, 1.0, |_, _| open, |_| {});
            for (b, p) in bodies.iter_mut().zip(pushes) {
                b.x += p.0;
                b.y += p.1;
            }
        }
    }

    fn gap(a: &Body, b: &Body) -> f32 {
        ((a.x - b.x).powi(2) + (a.y - b.y).powi(2)).sqrt()
    }

    #[test]
    fn a_crowd_on_one_spot_spreads_out() {
        let mut crowd = vec![at(10.5, 10.5); 12];
        settle(&mut crowd, 200, true);
        for i in 0..crowd.len() {
            for j in 0..i {
                assert!(gap(&crowd[i], &crowd[j]) > 0.5, "{i} and {j}: {}", gap(&crowd[i], &crowd[j]));
            }
        }
    }

    #[test]
    fn the_heavier_gives_way_less() {
        let bodies = [at(1.5, 1.5), Body { weight: 4.0, ..at(1.7, 1.5) }];
        let mut touched = Vec::new();
        let p = push_apart(&bodies, 1.0, |_, _| true, |t| touched.push(t));
        assert!(p[0].0 < 0.0 && p[1].0 > 0.0 && -p[0].0 > 3.0 * p[1].0);
        assert_eq!(touched, [Touch { a: 0, b: 1 }]);
    }

    #[test]
    fn nobody_is_pushed_through_a_wall_or_a_floor() {
        let mut wall = [at(1.9, 1.5), at(2.1, 1.5)];
        settle(&mut wall, 5, false);
        assert_eq!(wall, [at(1.9, 1.5), at(2.1, 1.5)]);
        let floors = [at(1.5, 1.5), Body { level: 1, ..at(1.5, 1.5) }];
        assert_eq!(push_apart(&floors, 1.0, |_, _| true, |_| {}), [(0.0, 0.0); 2]);
    }

    /// One that waits stays put; the other makes room as if both moved, and
    /// more at once if it moves several frames.
    #[test]
    fn those_who_wait_are_not_pushed() {
        let wait = |b: Body| Body { turn: 0.0, ..b };
        let push = |bodies: &[Body]| push_apart(bodies, 1.0, |_, _| true, |_| {});
        let (a, b) = (at(1.5, 1.5), at(1.8, 1.5));
        let both = push(&[a, b]);
        let one = push(&[a, wait(b)]);
        assert_eq!(one[0], both[0]);
        assert_eq!(one[1], (0.0, 0.0));
        assert_eq!(push(&[wait(a), wait(b)]), [(0.0, 0.0); 2]);
        let long = push(&[Body { turn: 3.0, ..a }, wait(b)]);
        assert!(long[0].0 < one[0].0 * 1.5, "{long:?} {one:?}");
    }

    /// Far apart they can share a place in the table, and are no neighbours.
    #[test]
    fn a_crowd_wider_than_the_table() {
        let far = WIDE as f32;
        let bodies = [at(1.5, 1.5), at(1.7 + far, 1.5), at(1.7, 1.5 + far), at(1.7, 1.5)];
        let mut touched = Vec::new();
        let p = push_apart(&bodies, 1.0, |_, _| true, |t| touched.push(t));
        assert_eq!(touched, [Touch { a: 0, b: 3 }]);
        assert_eq!((p[1], p[2]), ((0.0, 0.0), (0.0, 0.0)));
    }
}
