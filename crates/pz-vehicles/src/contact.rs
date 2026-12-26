//! What a moving vehicle does to people and things in its way, what that
//! does to the vehicle, and what a zombie standing next to it reaches.
//!
//! The original's rules for this are not in this repository's sources; the
//! numbers here are our own, chosen so that momentum adds up (a person of
//! 80 kg against the mass of the script) and written down next to where
//! they are used.

use crate::jmath::Vector3f;
use crate::part::PartRef;
use crate::rand;
use crate::vehicle::{BaseVehicle, VehicleImpulse};

/// The mass of a walking body, for the momentum a car loses on it.
const BODY_MASS: f32 = 80.0;
/// Speeds above this (squares a second) hit like this one.
const MAX_HIT_SPEED: f32 = 30.0;

/// A body the vehicle ran into.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CharacterHit {
    /// Squares a second along the way to the body.
    pub speed: f32,
    /// The way the body is thrown (a unit vector).
    pub dir: (f32, f32),
    /// The front of the vehicle hit it (the rear otherwise).
    pub front: bool,
}

impl CharacterHit {
    pub fn kmh(&self) -> f32 {
        self.speed * 3.6
    }
}

/// How a zombie next to a vehicle can get at who sits in `seat`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AttackView {
    /// `isCharacterAdjacentTo(zombie)`.
    pub adjacent: bool,
    /// `getScript().isSmallVehicle()`.
    pub small: bool,
    /// Nothing between the zombie and the passenger: the door or its
    /// window is open, broken or missing.
    pub exposed: bool,
}

/// What a zombie's blow at an occupied vehicle landed on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttackHit {
    /// The passenger is within reach.
    Passenger,
    Window { smashed: bool },
    Bodywork,
    Nothing,
}

impl BaseVehicle {
    /// `shouldCollideWithCharacters()`: it moves (one without its engine on
    /// only once it rolls).
    pub fn should_collide_with_characters(&self) -> bool {
        if let Some(front) = self.vehicle_towed_by() {
            return front.should_collide_with_characters();
        }
        if !self.has_controller() {
            return false;
        }
        self.speed_2d() > if self.is_engine_running() { 0.05 } else { 1.0 }
    }

    /// `shouldCollideWithObjects()`.
    pub fn should_collide_with_objects(&self) -> bool {
        match self.vehicle_towed_by() {
            Some(front) => front.should_collide_with_objects(),
            None => self.has_controller() && (self.is_engine_running() || self.speed_2d() > 1.0),
        }
    }

    /// The impulse of something in the way, pushing the vehicle back along
    /// the line between them (`ApplyImpulse(obj, mul)`).
    pub fn apply_impulse_from(&self, x: f32, y: f32, mul: f32) {
        if self.st().ctrl.is_none() || mul <= 0.0 {
            return;
        }
        let mut impulse = Vector3f::new(self.x() - x, 0.0, self.y() - y);
        let len = impulse.length();
        if len < 1.0e-4 {
            return;
        }
        impulse.mul(mul / len);
        let rel_pos = Vector3f::new(x - self.x(), 0.0, y - self.y());
        self.st_mut().impulses_from_hit_objects.push(VehicleImpulse {
            impulse,
            rel_pos,
            enable: true,
            applied: false,
        });
    }

    /// The vehicle runs into a standing body at `(x, y)`: the vehicle
    /// brakes on it and its front or rear suffers. `None` when the vehicle
    /// is not moving towards the body.
    pub fn hit_character(&self, x: f32, y: f32) -> Option<CharacterHit> {
        let v = self.st().jni_linear_velocity;
        let speed = (v.x * v.x + v.z * v.z).sqrt();
        if speed < 0.05 {
            return None;
        }
        let (dx, dy) = (x - self.x(), y - self.y());
        let dist = (dx * dx + dy * dy).sqrt();
        if dist < 0.01 {
            return None;
        }
        let to = (dx / dist, dy / dist);
        let dot = (v.x * to.0 + v.z * to.1) / speed;
        // A body beside the car is only brushed.
        if dot < 0.2 {
            return None;
        }
        let along = (speed * dot).min(MAX_HIT_SPEED);
        // The impulses are applied as forces of 30 times their size for a
        // 60th of a second: twice the momentum.
        self.apply_impulse_from(x, y, 2.0 * BODY_MASS * along * self.fudged_mass() / self.mass().max(1.0));
        // Thrown mostly the way the vehicle goes, a little to the side.
        let (mut hx, mut hy) = (v.x / speed + to.0 * 0.4, v.z / speed + to.1 * 0.4);
        let len = (hx * hx + hy * hy).sqrt().max(1.0e-4);
        hx /= len;
        hy /= len;
        let f = self.forward_vector();
        let front = f.x * to.0 + f.z * to.1 > 0.0;
        let hit = CharacterHit { speed: along, dir: (hx, hy), front };
        self.damage_from_character(&hit);
        Some(hit)
    }

    /// `addDamageFrontHitAChr(dmg)` / `addDamageRearHitAChr(dmg)`.
    fn damage_from_character(&self, hit: &CharacterHit) {
        let dmg = (hit.kmh() / 5.0) as i32;
        let side = if hit.front { "Front" } else { "Rear" };
        self.set_blood_intensity(side, self.blood_intensity(side) + 0.01);
        if self.driver_regardless_of_tow().is_some_and(|d| d.is_god_mod()) {
            return;
        }
        if dmg < 4 && rand::next(7) != 0 {
            return;
        }
        let hurt = |id: &str| {
            if let Some(p) = self.part_by_id(id).filter(|p| p.has_item()) {
                p.damage(rand::next_range(1.max(dmg - 10), 2.max(dmg - 3)));
            }
        };
        let (lid, glass, lights) = if hit.front {
            ("EngineDoor", "Windshield", ["HeadlightLeft", "HeadlightRight"])
        } else {
            ("TrunkDoor", "WindshieldRear", ["HeadlightRearLeft", "HeadlightRearRight"])
        };
        hurt(lid);
        if hit.front && rand::next(4) == 0 {
            let lid_gone = self.part_by_id(lid).is_none_or(|p| !p.has_item() || p.condition() <= 0);
            if let Some(engine) = self.part_by_id("Engine").filter(|_| lid_gone) {
                engine.damage(rand::next_range(1, 3));
            }
        }
        if dmg > 12 {
            hurt(glass);
        }
        for light in lights {
            if rand::next(5) == 0 {
                hurt(light);
            }
        }
        self.st_mut().do_damage_overlay = true;
    }

    /// How many wheels are on a body lying from `head` to `feet`
    /// (`testCollisionWithProneCharacter`).
    pub fn wheels_over(&self, head: (f32, f32), feet: (f32, f32)) -> usize {
        let Some(script) = self.script() else { return 0 };
        let (wheels, offset): (Vec<(f32, f32, f32, f32)>, _) = {
            let s = script.borrow();
            let mo = s.model_offset().unwrap_or_default();
            (
                (0..s.wheel_count())
                    .map(|i| {
                        let w = s.wheel(i);
                        (w.offset.x, w.offset.z, w.radius, w.width)
                    })
                    .collect(),
                (mo.x, mo.z),
            )
        };
        wheels
            .iter()
            .filter(|&&(wx, wz, radius, width)| {
                let at = self.world_pos(wx + offset.0, 0.0, wz + offset.1);
                let reach = radius.max(width / 2.0) + 0.1;
                dist_to_segment_sq((at.x, at.y), head, feet) <= reach * reach
            })
            .count()
    }

    /// The jolt of the wheels going over a body.
    pub fn bump_over_body(&self, x: f32, y: f32, wheels: usize) {
        self.apply_impulse_from(x, y, self.fudged_mass() * 0.15 * wheels as f32 * self.speed_2d().min(5.0) / 5.0);
    }

    /// The window of a door part, or the part itself if it is a window.
    fn window_of(&self, part: &PartRef) -> Option<PartRef> {
        if part.st().window.is_some() {
            return Some(part.clone());
        }
        part.child_window()
    }

    /// The door and the window between the outside and `seat`; `Err` when
    /// nothing is.
    fn seat_barrier(&self, seat: i32) -> Result<PartRef, ()> {
        let door = self.passenger_door(seat).ok_or(())?;
        let closed = door.has_item() && door.st().door.is_some_and(|d| !d.open);
        if !closed {
            return Err(());
        }
        match self.window_of(&door) {
            // A door without a window (a van's side) is itself the wall.
            None => Ok(door),
            Some(w) if w.window_is_hittable() => Ok(w),
            Some(_) => Err(()),
        }
    }

    /// Whether the zombie at `(x, y)` is where it reaches who is in `seat`.
    fn at_seat(&self, seat: i32, x: f32, y: f32) -> bool {
        self.passenger_area(seat).is_some_and(|a| self.is_in_area(&a, x, y))
    }

    /// `AttackVehicleState.isPassengerExposed(zombie)` and what goes with
    /// it.
    pub fn attack_view(&self, seat: i32, x: f32, y: f32, z: f32) -> AttackView {
        let adjacent = self.is_character_adjacent_to(x, y, z);
        AttackView {
            adjacent,
            small: self.script().is_some_and(|s| s.borrow().is_small_vehicle),
            exposed: adjacent && self.at_seat(seat, x, y) && self.seat_barrier(seat).is_err(),
        }
    }

    /// A zombie at `(x, y)` strikes at who is in `seat`
    /// (`AttackVehicleState`'s `AttackCollisionCheck`).
    pub fn attack_from(&self, seat: i32, x: f32, y: f32, strength: i32) -> AttackHit {
        let target = if self.at_seat(seat, x, y) {
            match self.seat_barrier(seat) {
                Err(()) => return AttackHit::Passenger,
                Ok(p) => p,
            }
        } else {
            let Some(p) = self.nearest_bodywork_part(x, y) else { return AttackHit::Nothing };
            match self.window_of(&p).filter(|w| w.window_is_hittable()) {
                Some(w) => w,
                None => p,
            }
        };
        self.set_add_thump_world_sound(true);
        let strength = strength.max(1);
        if target.st().window.is_some() {
            target.window_damage(strength);
            return AttackHit::Window { smashed: target.condition() <= 0 };
        }
        target.set_condition((target.condition() - strength).max(0));
        AttackHit::Bodywork
    }

    /// The sum of what broke in a crash, for the glass in the wounds of who
    /// sits inside.
    pub fn broken_windows(&self) -> usize {
        self.parts().iter().filter(|p| p.st().window.is_some() && p.condition() <= 0).count()
    }
}

fn dist_to_segment_sq(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len = dx * dx + dy * dy;
    let t = if len <= 1.0e-6 { 0.0 } else { (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len).clamp(0.0, 1.0) };
    let (x, y) = (p.0 - (a.0 + dx * t), p.1 - (a.1 + dy * t));
    x * x + y * y
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wheel_is_over_a_body_when_it_touches_the_line_from_head_to_feet() {
        let (head, feet) = ((10.0, 10.0), (11.0, 10.0));
        assert!(dist_to_segment_sq((10.5, 10.2), head, feet) < 0.05);
        assert!((dist_to_segment_sq((12.0, 10.0), head, feet) - 1.0).abs() < 1e-5);
        assert!((dist_to_segment_sq((9.0, 9.0), head, feet) - 2.0).abs() < 1e-5);
    }

    #[test]
    fn a_parked_car_hits_nobody() {
        let v = BaseVehicle::new();
        v.set_position(10.0, 10.0, 0.0);
        assert!(!v.should_collide_with_characters());
        assert_eq!(v.hit_character(11.0, 10.0), None);
        assert!(v.st().impulses_from_hit_objects.is_empty());
    }

    #[test]
    fn a_moving_car_throws_who_is_in_front_and_not_who_is_behind() {
        let v = BaseVehicle::new();
        v.set_position(10.0, 10.0, 0.0);
        v.st_mut().jni_linear_velocity = Vector3f::new(10.0, 0.0, 0.0);
        let hit = v.hit_character(12.0, 10.0).expect("straight ahead");
        assert!((hit.speed - 10.0).abs() < 1e-4);
        assert!(hit.dir.0 > 0.99);
        assert_eq!(v.hit_character(8.0, 10.0), None);
        assert_eq!(v.hit_character(10.0, 12.0), None, "beside the car");
        assert!(v.blood_intensity("Front") > 0.0 || v.blood_intensity("Rear") > 0.0);
    }

    #[test]
    fn without_a_door_the_passenger_is_exposed() {
        let v = BaseVehicle::new();
        assert_eq!(v.seat_barrier(0).err(), Some(()));
    }
}
