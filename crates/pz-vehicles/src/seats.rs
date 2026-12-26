//! Getting in, out and around a vehicle (`enter`, `switchSeat`,
//! `isExitBlocked`, `getClosestWindow`, ...), the passengers' animations,
//! the car keys and the driver's controls.

use crate::items::ItemRef;
use crate::jmath::{fastfloor, Vector2, Vector3f};
use crate::part::PartRef;
use crate::vehicle::{same_char, BaseVehicle, CharRef};
use crate::{controller::ClientControls, env};

/// The driver's keys or stick this frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DriverKeys {
    /// -1 (left) to 1 (right).
    pub steering: f32,
    pub forward: bool,
    pub backward: bool,
    pub brake: bool,
    /// The cruise control key: the car coasts while it is held.
    pub shift: bool,
}

/// `VehicleScript.Anim` of a passenger, as the character plays it.
#[derive(Clone, Debug, PartialEq)]
pub struct PassengerAnim {
    pub anim: Option<String>,
    pub rate: f32,
    pub sound: Option<String>,
    /// Where the character looks while it plays.
    pub facing: (f32, f32),
}

/// `VehicleScript.Passenger.SwitchSeat`.
#[derive(Clone, Debug, PartialEq)]
pub struct SwitchSeat {
    pub seat: i32,
    pub anim: Option<String>,
    pub rate: f32,
    pub sound: Option<String>,
}

impl BaseVehicle {
    // ---- seats ----------------------------------------------------------------

    /// `enter(seat, chr[, offset])`: out of its seat here first; without an
    /// offset the seat's "inside" position is used.
    pub fn enter(&self, seat: i32, chr: CharRef, offset: Option<Vector3f>) -> bool {
        let old = self.seat_of(&chr);
        if old != -1 {
            self.clear_passenger(old);
        }
        let offset = offset
            .or_else(|| self.passenger_position(seat, "inside").map(|p| p.offset))
            .unwrap_or_default();
        if !self.set_passenger(seat, Some(chr.clone()), offset) {
            return false;
        }
        chr.entered_vehicle(self.id(), seat);
        if let Some(p) = self.passenger_world_pos(seat) {
            chr.set_position(p.x, p.y, p.z);
        }
        true
    }

    /// `switchSeat(chr, seatTo)`.
    pub fn switch_seat(&self, chr: &CharRef, to: i32) -> bool {
        let from = self.seat_of(chr);
        if from == -1 || !self.clear_passenger(from) {
            return false;
        }
        let offset = self.passenger_position(to, "inside").map(|p| p.offset).unwrap_or_default();
        if !self.set_passenger(to, Some(chr.clone()), offset) {
            // Nobody is left without a seat.
            self.set_passenger(from, Some(chr.clone()), offset);
            return false;
        }
        chr.entered_vehicle(self.id(), to);
        true
    }

    /// `isDriver(chr)`.
    pub fn is_driver(&self, chr: &CharRef) -> bool {
        self.driver().is_some_and(|d| same_char(&d, chr))
    }

    /// `isSeatInstalled(seat)`.
    pub fn is_seat_installed(&self, seat: i32) -> bool {
        self.part_for_seat_container(seat).is_some_and(|p| p.has_item())
    }

    /// `isSeatHoldingItems(seat)`.
    pub fn is_seat_holding_items(&self, seat: i32) -> bool {
        self.part_for_seat_container(seat)
            .and_then(|p| p.st().container.clone())
            .is_some_and(|c| !c.borrow().is_empty())
    }

    /// `isSeatOccupied(seat)`: items lie on it, or someone sits there.
    pub fn is_seat_occupied(&self, seat: i32) -> bool {
        self.is_seat_holding_items(seat) || self.character(seat).is_some()
    }

    /// `hasRoof(seat)`.
    pub fn has_roof(&self, seat: i32) -> bool {
        self.script_passenger(seat, |p| p.has_roof).unwrap_or(false)
    }

    /// `showPassenger(seat)`: the vehicle lets its passenger be seen.
    pub fn show_passenger(&self, seat: i32) -> bool {
        self.script_passenger(seat, |p| p.show_passenger).unwrap_or(false)
    }

    /// `getSwitchSeat(from, to)`: the way from one seat to another, when
    /// the other one has a seat.
    pub fn switch_seat_between(&self, from: i32, to: i32) -> Option<SwitchSeat> {
        if !self.is_seat_installed(to) {
            return None;
        }
        self.passenger_switch_seats(from).into_iter().find(|s| s.seat == to)
    }

    /// The seats a passenger can move to.
    pub fn passenger_switch_seats(&self, from: i32) -> Vec<SwitchSeat> {
        self.script_passenger(from, |p| {
            p.switch_seats
                .iter()
                .map(|s| SwitchSeat { seat: s.seat, anim: s.anim.clone(), rate: s.rate, sound: s.sound.clone() })
                .collect()
        })
        .unwrap_or_default()
    }

    /// `isExitBlocked(seat)` for the "outside" or "outside2" position:
    /// something between the seat and it, or no room to stand there.
    pub fn is_exit_blocked(&self, seat: i32, outside: &str) -> bool {
        let (Some(inside), Some(outside)) =
            (self.passenger_position(seat, "inside"), self.passenger_position(seat, outside))
        else {
            return true;
        };
        let from = self.passenger_position_world_pos(&inside);
        let to = self.outside_world_pos(&outside);
        let z = fastfloor(self.z());
        let w = env::world();
        if w.line_clear_collide_with(to.x, to.y, from.x, from.y, z, self, false, false) == Some(true) {
            return true;
        }
        !w.can_stand_at(to.x, to.y, z, self)
    }

    /// A position outside: where a player stands to use its area when it
    /// names one.
    pub fn outside_world_pos(&self, p: &crate::geometry::PassengerPosition) -> Vector3f {
        if let Some(area) = p.area.as_deref().and_then(|a| self.area(a)) {
            let at = self.area_position_world_4_player_interact(&area);
            return Vector3f::new(at.x, at.y, self.z());
        }
        self.passenger_position_world_pos(p)
    }

    /// `isPassengerUseDoor2(chr, seat)`: the character stands by the seat's
    /// second door.
    pub fn is_passenger_use_door2(&self, seat: i32, x: f32, y: f32, z: f32) -> bool {
        self.passenger_position(seat, "outside2").is_some_and(|p| {
            let w = self.passenger_position_world_pos(&p);
            let (dx, dy, dz) = (w.x - x, w.y - y, w.z - z);
            dx * dx + dy * dy + dz * dz < 4.0
        })
    }

    /// `getClosestWindow(chr)`: the window whose area holds the character,
    /// when it looks at it.
    pub fn closest_window(&self, x: f32, y: f32, forward: (f32, f32)) -> Option<PartRef> {
        let (min_y, max_y) = {
            let script = self.script()?;
            let s = script.borrow();
            let (e, c) = (s.extents(), s.center_of_mass_offset());
            (c.z - e.z / 2.0, c.z + e.z / 2.0)
        };
        for part in self.parts() {
            if part.st().window.is_none() {
                continue;
            }
            let Some(area_id) = part.area() else { continue };
            if !self.is_in_area(&area_id, x, y) {
                continue;
            }
            let area = self.area(&area_id)?;
            let (lx, lz) = if area.y >= max_y || area.y <= min_y { (area.x, 0.0) } else { (0.0, area.y) };
            let w = self.world_pos(lx, 0.0, lz);
            let mut to = Vector2::new(w.x - x, w.y - y);
            to.normalize();
            return (to.dot(forward.0, forward.1) > 0.5).then_some(part);
        }
        None
    }

    /// `getPassengerAnim(seat, id)` with where it makes the character look.
    pub fn passenger_anim(&self, seat: i32, id: &str) -> Option<PassengerAnim> {
        let (anim, rate, sound, angle) = self.script_passenger(seat, |p| {
            p.anims
                .iter()
                .find(|a| a.id.as_deref() == Some(id))
                .map(|a| (a.anim.clone(), a.rate, a.sound.clone(), a.angle.y))
        })??;
        Some(PassengerAnim { anim, rate, sound, facing: self.facing_with_yaw(angle) })
    }

    /// The vehicle's forward direction turned by `degrees` around its
    /// height, on the map.
    fn facing_with_yaw(&self, degrees: f32) -> (f32, f32) {
        let r = degrees.to_radians();
        let mut v = Vector3f::new(r.sin(), 0.0, r.cos());
        let mut t = self.world_transform();
        t.origin = Vector3f::default();
        t.transform(&mut v);
        let len = (v.x * v.x + v.z * v.z).sqrt();
        if len > 0.0 {
            (v.x / len, v.z / len)
        } else {
            (0.0, 1.0)
        }
    }

    /// Where a character at a passenger position looks.
    pub fn passenger_position_facing(&self, seat: i32, id: &str) -> Option<(f32, f32)> {
        let yaw = self.script_passenger(seat, |p| p.position_by_id(id).map(|q| q.rotate.y))??;
        Some(self.facing_with_yaw(yaw))
    }

    // ---- keys -------------------------------------------------------------------

    /// `putKeyInIgnition(key, containerId)`: the key leaves `chr`'s hands.
    pub fn put_key_in_ignition(&self, key: ItemRef, container_id: i32) {
        let mut st = self.st_mut();
        if st.keys_in_ignition {
            return;
        }
        st.keys_in_ignition = true;
        st.current_key = Some(key.clone());
        st.ignition_switch.clear();
        st.ignition_switch.push(key);
        st.keys_container_id = container_id;
    }

    /// `removeKeyFromIgnition()`: the key that was in it.
    pub fn remove_key_from_ignition(&self) -> Option<ItemRef> {
        let mut st = self.st_mut();
        if !st.keys_in_ignition {
            return None;
        }
        st.keys_in_ignition = false;
        st.current_key = None;
        st.keys_container_id = -1;
        let mut keys = std::mem::take(&mut st.ignition_switch);
        (!keys.is_empty()).then(|| keys.remove(0))
    }

    /// `putKeyOnDoor(key)`.
    pub fn put_key_on_door(&self, key: ItemRef) {
        let mut st = self.st_mut();
        st.key_is_on_door = true;
        st.current_key = Some(key);
    }

    /// `removeKeyFromDoor()`.
    pub fn remove_key_from_door(&self) -> Option<ItemRef> {
        let mut st = self.st_mut();
        if !st.key_is_on_door {
            return None;
        }
        st.key_is_on_door = false;
        st.current_key.take()
    }

    // ---- the driver -----------------------------------------------------------------

    /// `updateControls()`: what the driver holds down, for an operational
    /// vehicle whose driver can move.
    pub fn update_controls(&self) {
        if !self.has_controller() || !self.is_operational() {
            return;
        }
        let Some(driver) = self.driver() else { return };
        let old = self.client_controls().unwrap_or_default();
        let Some(keys) = driver.driver_keys() else {
            // `clientControls.reset()` keeps a forced brake.
            self.set_client_controls(ClientControls { force_brake: old.force_brake, ..Default::default() });
            return;
        };
        let mut c = ClientControls {
            steering: keys.steering,
            forward: keys.forward,
            backward: keys.backward,
            brake: keys.brake,
            shift: keys.shift,
            was_using_parking_brakes: old.was_using_parking_brakes || keys.brake,
            force_brake: old.force_brake,
        };
        if c.force_brake != 0 {
            let since = env::now_ms() - c.force_brake;
            if since > 0 && since < 1000 {
                c.brake = true;
                c.shift = false;
            } else {
                c.force_brake = 0;
            }
        }
        self.set_client_controls(c);
    }
}
