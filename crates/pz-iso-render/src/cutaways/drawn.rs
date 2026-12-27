//! Which chunk textures a new cutaway state leaves out of date. The
//! original invalidates them where it finds each change
//! (`FBORenderLevels.invalidateLevel(..., CUTAWAYS / OCCLUSION)`).

use std::collections::HashSet;

use super::{key, BuildingId, ChunkCutaways, CutawayState, LevelCutaways, CUTAWAY_N, CUTAWAY_W};
use crate::grid::ChunkTable;
use crate::world::RoomId;

/// What the chunk textures of one player were drawn with.
#[derive(Clone, Debug, Default)]
pub struct Drawn {
    levels: ChunkTable<ChunkCutaways>,
    /// Of the last frame.
    player: Player,
}

/// What of the player shows in a texture.
#[derive(Clone, Debug, Default, PartialEq)]
struct Player {
    z: i32,
    room: Option<Option<RoomId>>,
    collapsed: Vec<BuildingId>,
}

impl Drawn {
    /// Whether the floor of a square was drawn: that of any up to the
    /// player's level, and above it those of buildings that are whole.
    pub fn shows(&self, x: i32, y: i32, z: i32) -> bool {
        let (c, i) = key(x, y);
        z <= self.player.z || self.levels.get(&c).and_then(|c| c.level(z)).is_some_and(|l| l.drawn && l.visible & (1 << i) != 0)
    }

    /// The chunk levels, `(wx, wy, z)`, drawn otherwise than they would be
    /// now:
    ///
    /// - one with a square to add (no longer hidden, or behind something) or
    ///   to take away; not one with a square that something hides now, for
    ///   it is hidden all the same;
    /// - one with a wall cut otherwise, and the level beside it if it is a
    ///   north wall on its west or east edge, or a west wall on its north
    ///   or south edge;
    /// - what the player's room, level and buildings change.
    pub fn outdated(&mut self, now: &CutawayState) -> Vec<(i32, i32, i32)> {
        let mut player = Player {
            z: now.player_z,
            room: now.player_square.then_some(now.player_room),
            collapsed: now.buildings_to_collapse.clone(),
        };
        player.collapsed.sort_unstable();
        let last = std::mem::replace(&mut self.player, player);
        let new_room = last.room != self.player.room;
        let new_view = last.z != self.player.z || last.collapsed != self.player.collapsed;
        let gone: Vec<_> = self.levels.iter().map(|(&c, _)| c).filter(|c| !now.levels.contains_key(c)).collect();
        for c in &gone {
            self.levels.remove(c);
        }
        let mut out = HashSet::new();
        let none = LevelCutaways::default();
        for (&(wx, wy), old) in self.levels.iter() {
            let new = &now.levels[&(wx, wy)];
            for (i, old) in old.levels.iter().enumerate() {
                let z = self.levels[&(wx, wy)].min + i as i32;
                let Some(old) = old.drawn.then_some(old) else { continue };
                let new = new.level(z).unwrap_or(&none);
                let seen_otherwise = (new.visible & !old.visible) | (old.visible & !new.render) | (old.visible & (old.forced ^ new.forced));
                let follows = new_view && new.follows_player && (z == last.z || z == self.player.z);
                let cut_otherwise = new_room && new.flags.as_ref().is_some_and(|f| f.iter().any(|&f| f != 0));
                if seen_otherwise != 0 || follows || cut_otherwise {
                    out.insert((wx, wy, z));
                }
                if old.flags == new.flags {
                    continue;
                }
                let (a, b) = (new.flags.as_deref().unwrap_or(&[0; 64]), old.flags.as_deref().unwrap_or(&[0; 64]));
                for i in 0..64 {
                    let changed = a[i] ^ b[i];
                    if changed == 0 {
                        continue;
                    }
                    out.insert((wx, wy, z));
                    let (lx, ly) = (i % 8, i / 8);
                    if changed & CUTAWAY_N != 0 && (lx == 0 || lx == 7) {
                        out.insert((if lx == 0 { wx - 1 } else { wx + 1 }, wy, z));
                    }
                    if changed & CUTAWAY_W != 0 && (ly == 0 || ly == 7) {
                        out.insert((wx, if ly == 0 { wy - 1 } else { wy + 1 }, z));
                    }
                }
            }
        }
        let mut out: Vec<_> = out.into_iter().collect();
        out.sort_unstable();
        out
    }

    /// Level `z` of the chunk `(wx, wy)` is drawn with `now`.
    pub fn record(&mut self, now: &CutawayState, (wx, wy, z): (i32, i32, i32)) {
        let level = now.levels.get(&(wx, wy)).and_then(|c| c.level(z)).cloned().unwrap_or_default();
        let c = self.levels.or_insert_with((wx, wy), || ChunkCutaways { min: z, levels: Vec::new() });
        *c.level_mut(z) = LevelCutaways { drawn: true, ..level };
    }

    /// Everything in `now` drawn with it.
    pub fn all(now: &CutawayState) -> Drawn {
        let mut drawn = Drawn::default();
        drawn.outdated(now);
        for (&(wx, wy), c) in now.levels.iter() {
            for i in 0..c.levels.len() as i32 {
                drawn.record(now, (wx, wy, c.min + i));
            }
        }
        drawn
    }
}
