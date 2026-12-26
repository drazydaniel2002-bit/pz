//! Things in the way of a vehicle: `IsoObject.Collision(vehicle)`,
//! `HitByVehicle` and `GetVehicleSlowFactor`.
//!
//! A tile says what a vehicle does to it: `CarSlowFactor` (0-10, bushes
//! and the like that the vehicle goes through and that slow it down),
//! `HitByCar` (it breaks) from `MinimumCarSpeedDmg` km/h on, and
//! `DamagedSprite` (what is left of it).

use pz_pathfind::mover::ObjectRef;
use pz_world::objects::{IsoObject, ObjectKind};

use pz_characters::character::state::ThumpKind;

use crate::StatesWorldAdapter;

/// An object a vehicle can run into.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VehicleObstacle {
    pub object: ObjectRef,
    /// Its middle.
    pub at: (f32, f32),
    /// `CarSlowFactor`.
    pub slow: Option<i32>,
    /// `HitByCar`: the speed it breaks from.
    pub breaks_from_kmh: Option<f32>,
}

impl VehicleObstacle {
    /// `GetVehicleSlowFactor(vehicle)`: how many squares a second the
    /// vehicle's top speed loses while it is on the object.
    pub fn slow_factor(&self) -> f32 {
        self.slow.map_or(0.0, |f| (33 - (10 - f.clamp(0, 10))) as f32)
    }
}

impl StatesWorldAdapter<'_> {
    /// The objects on a square that a vehicle breaks or is slowed by, into
    /// `out`.
    pub fn vehicle_obstacles_on(&self, p: (i32, i32, i32), out: &mut Vec<VehicleObstacle>) {
        let Some(sq) = self.cell.get_grid_square(p.0, p.1, p.2) else { return };
        let sq = sq.borrow();
        let env = self.env();
        for o in &sq.objects {
            let o = o.borrow();
            if matches!(o.kind, ObjectKind::WorldInventory(_)) {
                continue;
            }
            let slow = env.obj_prop(&o, "CarSlowFactor").and_then(|v| v.trim().parse().ok());
            let breaks_from_kmh = env.obj_has_prop(&o, "HitByCar").then(|| {
                env.obj_prop(&o, "MinimumCarSpeedDmg").and_then(|v| v.trim().parse().ok()).unwrap_or(150.0)
            });
            if slow.is_none() && breaks_from_kmh.is_none() {
                continue;
            }
            out.push(VehicleObstacle {
                object: ObjectRef { x: p.0, y: p.1, z: p.2, id: o.id },
                at: (p.0 as f32 + 0.5, p.1 as f32 + 0.5),
                slow,
                breaks_from_kmh,
            });
        }
    }

    /// The doors, windows, barricades and built things of a square, which a
    /// crash next to them damages.
    pub fn crash_targets_on(&self, p: (i32, i32, i32)) -> Vec<ObjectRef> {
        let Some(sq) = self.cell.get_grid_square(p.0, p.1, p.2) else { return Vec::new() };
        let sq = sq.borrow();
        sq.objects
            .iter()
            .filter(|o| {
                matches!(
                    Self::kind_of(&o.borrow()),
                    ThumpKind::Door | ThumpKind::Thumpable | ThumpKind::Window | ThumpKind::Barricade
                )
            })
            .map(|o| ObjectRef { x: p.0, y: p.1, z: p.2, id: o.borrow().id })
            .collect()
    }

    /// `HitByVehicle(vehicle, amount)` of a vehicle at `from`: true when it
    /// is gone or broken.
    pub fn hit_by_vehicle(&mut self, r: ObjectRef, amount: f32, from: (f32, f32)) -> bool {
        let Some((_, owner)) = self.find(r) else { return true };
        let (kind, fence, damaged) = {
            let o = owner.borrow();
            (Self::kind_of(&o), self.breakable(&o), self.env().obj_prop(&o, "DamagedSprite").filter(|s| !s.is_empty()))
        };
        let amount = amount.max(1.0) as i32;
        match kind {
            ThumpKind::Window => {
                self.smash_window(r, true);
                return true;
            }
            ThumpKind::Barricade => {
                self.barricade_damage(r, amount as f32);
                return self.find(r).is_none();
            }
            ThumpKind::Door | ThumpKind::Thumpable => {
                let left = self
                    .with_object_mut(r, |o| {
                        let health = match &mut o.kind {
                            ObjectKind::Door(d) => &mut d.health,
                            ObjectKind::Thumpable(t) => &mut t.health,
                            _ => return 0,
                        };
                        *health -= amount;
                        *health
                    })
                    .unwrap_or(0);
                if left > 0 {
                    return false;
                }
                self.destroy_from_outside(r);
                return true;
            }
            _ => {}
        }
        let left = {
            let health = self.runtime.object_damage.entry(r).or_insert(100);
            *health -= amount;
            *health
        };
        if left > 0 {
            return false;
        }
        if fence {
            let dir = self.break_dir(r, from);
            self.destroy_fence(r, dir);
            return true;
        }
        match damaged.and_then(|name| self.sprites.named_map.get(&name).copied()) {
            Some(sprite) => {
                self.runtime.object_damage.remove(&r);
                self.replace_object_sprite_tile(&owner, Some(sprite));
                self.cell.recalc_all_with_neighbours(r.x, r.y, r.z, self.meta, self.sprites);
                self.engine.geometry_changed(self.cell, self.meta, self.sprites, (r.x, r.y, r.z));
            }
            None => {
                self.dump_contents((r.x, r.y, r.z), &owner);
                self.remove_object(r, true);
            }
        }
        true
    }

    /// The sound a thing makes when a vehicle breaks it.
    pub fn vehicle_break_sound(&self, r: ObjectRef) -> &'static str {
        let Some((_, o)) = self.find(r) else { return "BreakObject" };
        let o: &IsoObject = &o.borrow();
        match Self::kind_of(o) {
            ThumpKind::Window => "SmashWindow",
            ThumpKind::Door => "BreakDoor",
            _ if self.env().obj_prop(o, "Material").is_some_and(|m| m.starts_with("Metal")) => "BreakMetalItem",
            _ => "BreakObject",
        }
    }
}
