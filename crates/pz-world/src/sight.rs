//! What a player sees and could see, square by square, small enough to ask
//! for every zombie of a horde and from any thread.

/// The squares of a chunk level, bit `x + y * 8`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    /// `isCanSee(player)`.
    pub can: u64,
    /// `isCouldSee(player)`.
    pub could: u64,
}

/// [`Seen`] of all the chunk levels a player has light for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sight {
    /// The first chunk and level, and how many there are each way.
    from: (i32, i32, i32),
    size: (i32, i32, i32),
    levels: Vec<Seen>,
}

impl Sight {
    /// Of these chunk levels, `(wx, wy, z)`; the others are out of sight.
    pub fn new(levels: impl Iterator<Item = ((i32, i32, i32), Seen)> + Clone) -> Sight {
        let there = levels.filter(|(_, s)| *s != Seen::default());
        let mut from = (i32::MAX, i32::MAX, i32::MAX);
        let mut to = (i32::MIN, i32::MIN, i32::MIN);
        for ((x, y, z), _) in there.clone() {
            from = (from.0.min(x), from.1.min(y), from.2.min(z));
            to = (to.0.max(x), to.1.max(y), to.2.max(z));
        }
        if from.0 > to.0 {
            return Sight::default();
        }
        let size = (to.0 - from.0 + 1, to.1 - from.1 + 1, to.2 - from.2 + 1);
        let mut sight = Sight { from, size, levels: vec![Seen::default(); (size.0 * size.1 * size.2) as usize] };
        for ((x, y, z), seen) in there {
            let i = sight.index(x, y, z).expect("within what was measured");
            sight.levels[i] = seen;
        }
        sight
    }

    fn index(&self, wx: i32, wy: i32, z: i32) -> Option<usize> {
        let (x, y, z) = (wx.wrapping_sub(self.from.0), wy.wrapping_sub(self.from.1), z.wrapping_sub(self.from.2));
        let (w, h, d) = self.size;
        ((0..w).contains(&x) && (0..h).contains(&y) && (0..d).contains(&z)).then_some(((z * h + y) * w + x) as usize)
    }

    /// `(isCanSee, isCouldSee)` of a square.
    pub fn sees(&self, (x, y, z): (i32, i32, i32)) -> (bool, bool) {
        let Some(i) = self.index(x >> 3, y >> 3, z) else { return (false, false) };
        let (seen, bit) = (self.levels[i], (x & 7) + (y & 7) * 8);
        (seen.can >> bit & 1 != 0, seen.could >> bit & 1 != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_square_as_it_was_given() {
        // Some levels here and there, before and after 0.
        let levels: Vec<((i32, i32, i32), Seen)> = (0..40u64)
            .map(|n| {
                let at = (n as i32 * 5 % 13 - 6, n as i32 * 7 % 11 - 9, n as i32 % 4 - 2);
                (at, Seen { can: n.wrapping_mul(0x9e37_79b9_7f4a_7c15), could: (n + 3).wrapping_mul(0xbf58_476d_1ce4_e5b9) })
            })
            .collect();
        let sight = Sight::new(levels.iter().copied());
        for x in -60i32..60 {
            for y in -90i32..30 {
                for z in -4..4 {
                    let chunk = (x.div_euclid(8), y.div_euclid(8), z);
                    let bit = x.rem_euclid(8) + y.rem_euclid(8) * 8;
                    // The last one given for a chunk level is what counts.
                    let seen = levels.iter().rev().find(|(at, _)| *at == chunk).map_or(Seen::default(), |l| l.1);
                    assert_eq!(sight.sees((x, y, z)), (seen.can >> bit & 1 != 0, seen.could >> bit & 1 != 0));
                }
            }
        }
        assert_eq!(Sight::new(std::iter::empty()).sees((0, 0, 0)), (false, false));
        assert_eq!(sight.sees((i32::MIN, i32::MAX, 5)), (false, false));
    }
}
