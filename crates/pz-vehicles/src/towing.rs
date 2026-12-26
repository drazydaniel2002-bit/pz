//! Hooking one vehicle behind another: `canAttachTrailer`,
//! `addPointConstraint`, `positionTrailer` and hooking up again after
//! loading.

use std::rc::Rc;

use crate::env;
use crate::physics::Bullet;
use crate::vehicle::{BaseVehicle, VehicleRef};

/// How close the two hitches have to be, and how close when a saved pair
/// is put together again.
const HITCH_REACH: f32 = 1.5;
const RECONNECT_REACH: f32 = 3.5;
/// The rope between two cars, neither of them a trailer.
const ROPE_LENGTH: f32 = 1.5;
/// How far a trailer turns against the vehicle that pulls it.
const TURN: f32 = 1.4;
const TILT: f32 = 0.6;

fn is_trailer(v: &BaseVehicle) -> bool {
    v.script_name().contains("Trailer")
}

/// What the hitch `name` of `v` takes (`attachment.getCanAttach()`), and
/// what kind of hitch it is.
fn hitch(v: &BaseVehicle, name: &str) -> Option<Vec<String>> {
    let script = v.script()?;
    let s = script.borrow();
    let a = s.attachment_by_id(Some(name))?;
    Some(a.can_attach().map(<[String]>::to_vec).unwrap_or_default())
}

impl BaseVehicle {
    /// `canAttachTrailer(vehicleB, attachmentA, attachmentB, reconnect)`:
    /// `other` can be hooked behind this one by these hitches.
    pub fn can_attach_trailer(&self, other: &VehicleRef, mine: &str, theirs: &str, reconnect: bool) -> bool {
        if std::ptr::eq(self, other.as_ref()) {
            return false;
        }
        let taken = |v: &BaseVehicle| {
            v.st().constraint_towing != -1 || v.vehicle_towing().is_some() || v.vehicle_towed_by().is_some()
        };
        if taken(self) || taken(other) || self.st().removed_from_world || other.st().removed_from_world {
            return false;
        }
        let (Some(takes), Some(taken_by)) = (hitch(self, mine), hitch(other, theirs)) else { return false };
        if !(takes.iter().any(|t| t == theirs) || taken_by.iter().any(|t| t == mine)) {
            return false;
        }
        let (Some(a), Some(b)) = (self.attachment_world_pos(mine), other.attachment_world_pos(theirs)) else {
            return false;
        };
        let reach = if reconnect { RECONNECT_REACH } else { HITCH_REACH };
        (a.x - b.x).powi(2) + (a.y - b.y).powi(2) < reach * reach && (self.z() - other.z()).abs() < 1.0
    }

    /// `addPointConstraint(player, vehicleB, attachmentA, attachmentB)`:
    /// `other` is pulled by this one from now on. A trailer hangs from the
    /// hitch, another car from a rope.
    pub fn attach_trailer(&self, other: &VehicleRef, mine: &str, theirs: &str) -> bool {
        self.break_constraint(true, false);
        other.break_constraint(true, false);
        let (Some(a), Some(b)) = (self.attachment_local_pos(mine), other.attachment_local_pos(theirs)) else {
            return false;
        };
        let (ia, ib) = (self.id() as i32, other.id() as i32);
        let mut id = -1;
        Bullet::call(|p| {
            id = if is_trailer(self) || is_trailer(other) {
                p.add_6dof_constraint(
                    ia,
                    ib,
                    &[
                        a.x, a.y, a.z, b.x, b.y, b.z, // the two hitches
                        0.0, 0.0, 0.0, 0.0, 0.0, 0.0, // do not part
                        -TILT, -TURN, -TILT, TILT, TURN, TILT,
                    ],
                )?
            } else {
                p.add_rope_constraint(ia, ib, a.x, a.y, a.z, b.x, b.y, b.z, ROPE_LENGTH)?
            };
            Ok(())
        });
        let me = self.rc();
        {
            let mut st = self.st_mut();
            st.constraint_towing = id;
            st.vehicle_towing = Some(Rc::downgrade(other));
            st.vehicle_towing_id = other.st().sql_id;
            st.tow_attachment_self = Some(mine.to_string());
            st.tow_attachment_other = Some(theirs.to_string());
            st.previously_moved = true;
            st.begin_attach_trailer_ms = env::now_ms();
        }
        {
            let sql_id = me.st().sql_id;
            let mut st = other.st_mut();
            st.constraint_towing = id;
            st.vehicle_towed_by = Some(Rc::downgrade(&me));
            st.vehicle_towed_by_id = sql_id;
            st.tow_attachment_self = Some(theirs.to_string());
            st.tow_attachment_other = Some(mine.to_string());
        }
        self.constraint_changed();
        other.constraint_changed();
        true
    }

    /// `positionTrailer(trailer)`: puts it behind this one, hitch to hitch.
    pub fn position_trailer(&self, trailer: &VehicleRef) {
        let pick = |v: &BaseVehicle, names: [&'static str; 2]| {
            names.into_iter().find(|n| v.attachment_local_pos(n).is_some())
        };
        let (Some(mine), Some(theirs)) =
            (pick(self, ["trailer", "trailerfront"]), pick(trailer, ["trailerfront", "trailer"]))
        else {
            return;
        };
        let mut t = trailer.world_transform();
        t.set_rotation(&self.world_transform().rotation());
        trailer.set_world_transform(t);
        let (Some(a), Some(b)) = (self.attachment_world_pos(mine), trailer.attachment_world_pos(theirs)) else {
            return;
        };
        let (dx, dy) = (a.x - b.x, a.y - b.y);
        let mut t = trailer.world_transform();
        // The simulation's axes: x east, y up, z south.
        t.origin.x += dx;
        t.origin.z += dy;
        trailer.set_world_transform(t);
        trailer.set_position(trailer.x() + dx, trailer.y() + dy, self.z());
        trailer.st_mut().poly_dirty = true;
        self.attach_trailer(trailer, mine, theirs);
    }

    /// `tryReconnectToTowedVehicle()`: a saved pair, once both are loaded.
    pub(crate) fn reconnect_to(&self, other: &VehicleRef) {
        let (mine, theirs) = {
            let st = self.st();
            (st.tow_attachment_self.clone(), st.tow_attachment_other.clone())
        };
        let (Some(mine), Some(theirs)) = (mine, theirs) else { return };
        if self.can_attach_trailer(other, &mine, &theirs, true) {
            self.attach_trailer(other, &mine, &theirs);
        }
    }

    /// `getTowingPartner()`.
    pub fn towing_partner(&self) -> Option<VehicleRef> {
        self.vehicle_towing().or_else(|| self.vehicle_towed_by())
    }
}
