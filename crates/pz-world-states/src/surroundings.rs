//! What a character asks about the ground around it: whether something is in
//! the way of a straight line, whether it can stand there, the trees it is
//! in, the floor under its feet.

use pz_pathfind::host::PathHost;
use pz_pathfind::main_thread::MainThreadMap;
use pz_pathfind::square_bits::{BitsTables, DefaultBitsHooks, SquareBits};
use pz_characters::character::state::{FootFloor, GroundInfo};
use pz_world::objects::ObjectKind;
use pz_world::{IsoCell, IsoGridSquare, IsoObject};

use crate::population::CellVehicles;
use crate::StatesWorldAdapter;

type Square = (i32, i32, i32);

/// How much of its speed someone keeps in a tree, by the tree's size (a
/// sapling, a young tree, a grown one).
fn kept_in_tree(size: i32) -> f32 {
    match size {
        ..=2 => 0.8,
        3 | 4 => 0.5,
        _ => 0.3,
    }
}

impl StatesWorldAdapter<'_> {
    /// The sprite constants of the path finder's queries, looked up once.
    pub(crate) fn bits(&self) -> Option<BitsTables> {
        *self.bits_tables.get_or_init(|| BitsTables::resolve(&self.sprites.tables).ok())
    }

    /// `f` with the squares and the vehicles as the straight line and
    /// standing questions read them.
    fn with_map<R>(&self, f: impl FnOnce(&MainThreadMap<'_, '_, IsoCell>) -> R) -> Option<R> {
        let tables = self.bits()?;
        let bits = SquareBits::with_tables(&*self.sprites, self.meta, &*self.cell, &DefaultBitsHooks, tables);
        let vehicles = CellVehicles(&*self.cell);
        let mut map = MainThreadMap::new(&bits, &vehicles);
        map.is_server = self.settings.server;
        Some(f(&map))
    }

    /// Something is in the way from one point to the other. The vehicle
    /// `ignore` sits in does not count.
    pub(crate) fn line_blocked(&self, from: (f32, f32), to: (f32, f32), z: i32, ignore: Option<i32>, flags: i32) -> bool {
        let vehicle = ignore.and_then(|id| self.thumper(id)).and_then(|t| t.vehicle);
        self.with_map(|map| PathHost::line_clear_collide(map, from.0, from.1, to.0, to.1, z, vehicle, flags))
            .unwrap_or(false)
    }

    /// Nothing solid stands between two neighbouring squares.
    pub fn clear_step(&self, a: Square, b: Square) -> bool {
        let (Some(from), Some(to)) = (self.cell.get_grid_square(a.0, a.1, a.2), self.cell.get_grid_square(b.0, b.1, b.2)) else {
            return false;
        };
        let (Ok(from), Ok(to)) = (from.try_borrow(), to.try_borrow()) else { return false };
        !self.collide_env().is_blocked_to(&from, Some(&to))
    }

    pub(crate) fn room_to_stand(&self, x: f32, y: f32, z: i32) -> bool {
        self.with_map(|map| PathHost::can_stand_at(map, x, y, z)).unwrap_or(true)
    }

    fn on_square<R>(&self, sq: Square, f: impl FnOnce(&IsoGridSquare) -> R) -> Option<R> {
        let square = self.cell.get_grid_square(sq.0, sq.1, sq.2)?;
        let square = square.try_borrow().ok()?;
        Some(f(&square))
    }

    fn any_object(&self, sq: Square, is: impl Fn(&IsoObject) -> bool) -> bool {
        self.on_square(sq, |s| s.objects.iter().any(|o| o.try_borrow().is_ok_and(|o| is(&o)))).unwrap_or(false)
    }

    fn tree_size(&self, sq: Square) -> Option<i32> {
        self.on_square(sq, |s| {
            if !s.has_tree {
                return None;
            }
            s.objects.iter().find_map(|o| match &o.try_borrow().ok()?.kind {
                ObjectKind::Tree(t) => Some(t.size),
                _ => None,
            })
        })
        .flatten()
    }

    /// In something that grows, and in something that grows other than a
    /// bush: a tree past the sapling or a hedge.
    pub(crate) fn trees_at(&self, sq: Square) -> (bool, bool) {
        if let Some(size) = self.tree_size(sq) {
            return (true, size > 2);
        }
        let env = self.env();
        let hedge = |o: &IsoObject| {
            matches!(env.try_obj_prop(o, "Movement"), Ok(Some(m)) if m.eq_ignore_ascii_case("HedgeLow") || m.eq_ignore_ascii_case("HedgeHigh"))
        };
        if self.any_object(sq, hedge) {
            return (true, true);
        }
        (self.any_object(sq, |o| matches!(env.try_obj_has_prop(o, "Bush"), Ok(true))), false)
    }

    pub(crate) fn kept_in_tree_at(&self, sq: Square) -> Option<f32> {
        self.tree_size(sq).map(kept_in_tree)
    }

    fn floor_name(&self, sq: Square) -> Option<String> {
        let env = self.env();
        self.on_square(sq, |s| s.objects.iter().next().and_then(|o| env.try_sprite_name(&*o.try_borrow().ok()?).ok().flatten()))
            .flatten()
    }

    pub(crate) fn ground_at(&self, sq: Square) -> GroundInfo {
        let Some(name) = self.floor_name(sq) else { return GroundInfo::default() };
        GroundInfo {
            natural_floor: is_natural(&name),
            sand: is_sand(&name),
            puddles_in_ground: 0.0,
        }
    }

    pub(crate) fn floor_for_bare_feet(&self, sq: Square) -> FootFloor {
        let broken_glass = self.any_object(sq, |o| matches!(o.kind, ObjectKind::BrokenGlass));
        let natural = self.floor_name(sq).is_some_and(|n| is_natural(&n));
        let in_forest = || {
            self.meta
                .get_zone_at(sq.0, sq.1, sq.2)
                .is_some_and(|id| matches!(&*self.meta.zone(id).zone_type, "Forest" | "DeepForest"))
        };
        let outside = || self.on_square(sq, |s| self.square_building_idx(s).is_none()).unwrap_or(false);
        let modifier = match natural {
            true if in_forest() => 2,
            false if outside() => 1,
            _ => 0,
        };
        FootFloor { broken_glass, modifier }
    }
}

/// Grass, dirt, sand: the ground tiles no one laid.
fn is_natural(floor: &str) -> bool {
    floor.starts_with("blends_natural_01") || floor.starts_with("floors_exterior_natural")
}

/// The first rows of the natural blends are the beach's.
fn is_sand(floor: &str) -> bool {
    floor
        .strip_prefix("blends_natural_01_")
        .and_then(|n| n.parse::<i32>().ok())
        .is_some_and(|n| n < 8)
        || floor == "floors_exterior_natural_01_24"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_beach_is_sand_and_the_street_is_not_natural() {
        assert!(is_sand("blends_natural_01_5") && is_natural("blends_natural_01_5"));
        assert!(!is_sand("blends_natural_01_21") && is_natural("blends_natural_01_21"));
        assert!(!is_natural("blends_street_01_21"));
    }

    #[test]
    fn a_big_tree_holds_more_than_a_sapling() {
        assert!(kept_in_tree(5) < kept_in_tree(3) && kept_in_tree(3) < kept_in_tree(1));
    }
}
