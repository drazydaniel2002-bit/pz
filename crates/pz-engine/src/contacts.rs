//! The characters keep out of one another: after everyone has decided where
//! to go and before anyone moves, the ones that would overlap are pushed
//! apart. Someone running into a zombie stumbles, and may fall.

use rustc_hash::FxHashMap;

/// Someone about to move.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Body {
    pub x: f32,
    pub y: f32,
    pub level: i32,
    pub radius: f32,
    /// How little it gives way.
    pub weight: f32,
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
    let square = |b: &Body| (b.x.floor() as i32, b.y.floor() as i32, b.level);
    // The last one on each square, and the one before it on the same.
    let mut last: FxHashMap<(i32, i32, i32), u32> = FxHashMap::default();
    last.reserve(bodies.len());
    let mut before = vec![u32::MAX; bodies.len()];
    let share = 1.0 - LEFT_OVER.powf(ticks.clamp(0.0, 4.0));
    for (i, b) in bodies.iter().enumerate() {
        let at = square(b);
        for (dx, dy) in [(0, 0), (-1, 0), (1, 0), (0, -1), (0, 1), (-1, -1), (1, -1), (-1, 1), (1, 1)] {
            let there = (at.0 + dx, at.1 + dy, at.2);
            let mut j = last.get(&there).copied().unwrap_or(u32::MAX);
            while j != u32::MAX {
                let o = &bodies[j as usize];
                let (vx, vy) = (b.x - o.x, b.y - o.y);
                let reach = b.radius + o.radius;
                let d2 = vx * vx + vy * vy;
                if d2 < reach * reach && (there == at || open(at, there)) {
                    let d = d2.sqrt();
                    // On the same spot: each to its own side.
                    let (ux, uy) = if d > 1.0e-3 {
                        (vx / d, vy / d)
                    } else {
                        let a = (i as f32) * 2.399_963;
                        (a.cos(), a.sin())
                    };
                    let push = (reach - d) * share;
                    let mine = push * o.weight / (b.weight + o.weight);
                    let theirs = push - mine;
                    pushes[i].0 += ux * mine;
                    pushes[i].1 += uy * mine;
                    pushes[j as usize].0 -= ux * theirs;
                    pushes[j as usize].1 -= uy * theirs;
                    touches(Touch { a: j as usize, b: i });
                }
                j = before[j as usize];
            }
        }
        before[i] = last.insert(at, i as u32).unwrap_or(u32::MAX);
    }
    for p in &mut pushes {
        let len = (p.0 * p.0 + p.1 * p.1).sqrt();
        if len > FARTHEST {
            *p = (p.0 / len * FARTHEST, p.1 / len * FARTHEST);
        }
    }
    pushes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: f32, y: f32) -> Body {
        Body { x, y, level: 0, radius: 0.3, weight: 1.0 }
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
}
