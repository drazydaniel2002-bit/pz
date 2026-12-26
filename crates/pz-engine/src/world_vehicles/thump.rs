//! Vehicles as something to hit and as somewhere to shoot from.

use pz_characters::character::firearm::VehicleAim;
use pz_characters::character::state::{ThumpInfo, ThumpKind, ThumpTarget};
use pz_lua_api::bind_character_sim::LuaGameCharacter;
use pz_lua_api::bind_vehicles::seats::seated_character;
use pz_vehicles::{manager, VehicleRef};
use pz_world::java::GameRand;

use crate::iso_world::IsoWorld;

/// The part the zombies go for.
const LIGHTBAR: &str = "lightbar";
/// How near its body a zombie hits a vehicle.
const ARM: f32 = 0.6;

/// What the thump code reads about a vehicle: it can be hit while its
/// lightbar holds.
pub(crate) fn thump_info(vehicle: i16) -> Option<ThumpInfo> {
    let v = manager::vehicle_by_id(vehicle)?;
    let holds = v.part_by_id(LIGHTBAR).is_some_and(|p| p.st().condition > 0);
    Some(ThumpInfo {
        kind: ThumpKind::Vehicle,
        thumpable_for_kind: ThumpKind::Vehicle,
        thumpable_for: holds.then_some(ThumpTarget::Vehicle(vehicle)),
        destroyed: !holds,
        in_world: true,
        thump_sound: "ZombieThumpVehicle".into(),
        facing_position: (v.x(), v.y()),
        ..Default::default()
    })
}

/// `BaseVehicle.Thump(chr)`: the lightbar gives a little with every blow,
/// and so does the part next to the zombie.
pub(crate) fn thump(vehicle: i16, (x, y): (f32, f32), rand: &mut dyn GameRand) {
    let Some(v) = manager::vehicle_by_id(vehicle) else { return };
    let Some(bar) = v.part_by_id(LIGHTBAR).filter(|p| p.st().condition > 0) else { return };
    let near = v
        .parts()
        .into_iter()
        .filter(|p| p.st().window.is_none() && p.st().condition > 0)
        .filter_map(|p| {
            let area = p.area()?;
            let at = v.area_center(&area)?;
            Some(((at.x - x).powi(2) + (at.y - y).powi(2), p))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0));
    if let Some((d, part)) = near {
        if d < 4.0 {
            let left = part.st().condition - rand.next(4) - 1;
            part.set_condition(left.max(0));
        }
    }
    let left = bar.st().condition - rand.next(4) - 1;
    bar.set_condition(left.max(0));
}

/// The vehicles whose siren is heard, with what is needed to stand by one.
fn sirens() -> Vec<VehicleRef> {
    manager::with_cell_vehicles(|all| {
        all.iter()
            .filter(|v| v.lightbar_siren_mode() != 0 && v.battery_charge() > 0.0 && v.part_by_id(LIGHTBAR).is_some_and(|p| p.st().condition > 0))
            .cloned()
            .collect()
    })
}

/// Whether `(x, y)` is within an arm of the vehicle's body.
fn at_arm(v: &VehicleRef, x: f32, y: f32) -> bool {
    let Some(script) = v.script() else { return false };
    let (half_x, half_z, com_x, com_z) = {
        let s = script.borrow();
        let (e, c) = (s.extents(), s.center_of_mass_offset());
        (e.x / 2.0, e.z / 2.0, c.x, c.z)
    };
    let p = v.local_pos(x, y, v.z());
    (p.x - com_x).abs() <= half_x + ARM && (p.z - com_z).abs() <= half_z + ARM
}

impl IsoWorld {
    /// The zombies beside a wailing siren go for it when they have nobody
    /// in sight.
    pub(crate) fn sirens_draw_zombies(&mut self) {
        let sirens = sirens();
        if sirens.is_empty() && !std::mem::take(&mut self.siren_heard) {
            return;
        }
        self.siren_heard = !sirens.is_empty();
        for z in &mut self.zombies {
            let near = sirens
                .iter()
                .find(|v| v.z() as i32 == z.vars.z as i32 && at_arm(v, z.vars.x, z.vars.y));
            z.environment.near_siren_vehicle = near.is_some();
            let free = z.vars.target.is_none() && z.zombie.thump_target.is_none() && !z.vars.on_floor && !z.vars.crawling;
            if let Some(v) = near.filter(|_| free) {
                z.zombie.thump_target = Some(ThumpTarget::Vehicle(v.id()));
            }
        }
    }
}

/// The seat `c` shoots from; `None` on foot.
pub(crate) fn aim_of(c: &LuaGameCharacter, ctx: &dyn pz_characters::SimContext) -> Option<VehicleAim> {
    let v = manager::vehicle_by_id(c.path.vehicle?)?;
    let me = |chr: &pz_vehicles::vehicle::CharRef| {
        seated_character(chr).is_some_and(|r| std::ptr::eq(r.as_ptr().cast_const(), c))
    };
    let seat = (0..v.max_passengers()).find(|&s| v.character(s).as_ref().is_some_and(me))?;
    let forward = v.forward_vector();
    let sm = pz_lua_api::bind_registry::shared_script_manager();
    Some(VehicleAim {
        forward_x: forward.x,
        forward_z: forward.z,
        point_left_of_center: v.is_point_left_of_center(c.vars.x, c.vars.y),
        driver: seat == 0,
        seat_container_weight: v
            .part_for_seat_container(seat)
            .and_then(|p| p.st().container.as_ref().map(|c| c.borrow().get_contents_weight())),
        inventory_weight: c.capacity_weight(&sm, ctx),
        speed_kmh: v.current_speed_kmh(),
    })
}
