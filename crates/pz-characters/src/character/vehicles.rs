//! Characters and vehicles: being run over, being in a crash, sitting in a
//! car, and the zombie states that go with them (`AttackVehicleState`,
//! `VehicleCollisionState`, `VehicleCollisionMinorStaggerState`,
//! `VehicleCollisionOnGroundState`).
//!
//! How hard a hit is and how it is spread over a body are our own rules.

use pz_anim::AnimEventRecord;
use pz_scripts::ScriptResult;

use super::context::SimEvent;
use super::state::{State, StateCx, StateId, StateRef, VehicleAttackHit};
use super::states::ids;
use super::GameCharacter;

/// A body a vehicle ran into.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VehicleHit {
    /// Of the vehicle towards the body.
    pub kmh: f32,
    /// The way the body is thrown (a unit vector).
    pub dir: (f32, f32),
    /// Who drives.
    pub driver: Option<i32>,
}

/// Seconds before the same body can be hit again: what the zombie needs to
/// leave the way of the car, or to fall.
const HIT_PAUSE: f32 = 0.6;
/// Below this a body is only pushed aside.
const STAGGER_KMH: f32 = 4.0;
/// Above this nobody stays on their feet.
const KNOCK_DOWN_KMH: f32 = 12.0;

impl<I: 'static> GameCharacter<I> {
    /// Whether a vehicle that touches this character hits it now.
    pub fn can_be_hit_by_vehicle(&self) -> bool {
        self.path.vehicle.is_none() && !self.is_dead() && !self.vars.no_clip && self.vars.vehicle_hit_pause <= 0.0
    }

    /// The pause between two hits runs down.
    pub fn update_vehicle_hit_pause(&mut self, seconds: f32) {
        self.vars.vehicle_hit_pause = (self.vars.vehicle_hit_pause - seconds).max(0.0);
        if self.vars.vehicle_hit_pause <= 0.0 {
            self.vars.vehicle_collision = false;
        }
    }

    /// `onHitByVehicle(vehicle, speed, hitDir, ...)`: a standing body.
    pub fn on_hit_by_vehicle(&mut self, hit: &VehicleHit, cx: &mut StateCx<'_, I>) {
        self.vars.vehicle_hit_pause = HIT_PAUSE;
        self.vars.vehicle_collision = true;
        self.vars.attacked_by = hit.driver;
        self.vars.hit_dir_x = hit.dir.0;
        self.vars.hit_dir_y = hit.dir.1;
        self.vars.hit_force = (hit.kmh / 25.0).clamp(0.2, 3.0);
        self.vars.hit_from_behind =
            hit.dir.0 * self.vars.forward_x + hit.dir.1 * self.vars.forward_y > 0.0;
        if self.is_player() {
            if hit.kmh >= STAGGER_KMH {
                self.crash_injury(hit.kmh, 0.0, 0, cx);
            }
            if hit.kmh >= KNOCK_DOWN_KMH {
                self.vars.knocked_down = true;
            }
            return;
        }
        if !self.is_zombie() {
            return;
        }
        if hit.driver.is_some() {
            self.vars.target = hit.driver;
        }
        self.zombie.fake_dead = false;
        self.vars.moving = false;
        // A zombie has around two points of health: around 45 km/h kills
        // most of them at once.
        let damage = (hit.kmh / 24.0) * cx.ctx.rand_next_float(0.75, 1.25);
        if hit.kmh >= STAGGER_KMH {
            self.apply_damage_checked(cx.ctx, damage);
        }
        if hit.kmh >= KNOCK_DOWN_KMH {
            for _ in 0..(1 + (hit.kmh / 30.0) as i32) {
                cx.ctx.event(SimEvent::CharacterSplatBloodFloorBig { chr: self.id });
            }
        }
        if self.is_dead() {
            self.vars.knocked_down = true;
            self.vars.stagger_back = true;
            self.kill_by(hit.driver, cx);
            return;
        }
        if hit.kmh < STAGGER_KMH {
            return;
        }
        self.vars.stagger_back = true;
        self.vars.knocked_down = hit.kmh >= KNOCK_DOWN_KMH || self.vars.always_knocked_down;
        if hit.kmh > 20.0 && !self.vars.crawling && (cx.ctx.rand_next(100) as f32) < hit.kmh * 0.6 {
            // Its legs are broken.
            self.vars.become_crawler = true;
        }
    }

    /// The wheels go over a body on the ground.
    pub fn on_run_over(&mut self, kmh: f32, wheels: usize, driver: Option<i32>, cx: &mut StateCx<'_, I>) {
        self.vars.vehicle_hit_pause = HIT_PAUSE;
        self.vars.attacked_by = driver;
        let damage = (0.35 + kmh / 40.0) * wheels as f32;
        cx.ctx.event(SimEvent::CharacterSplatBloodFloorBig { chr: self.id });
        if self.is_player() {
            self.crash_injury((damage * 30.0).min(90.0), 0.0, 0, cx);
            return;
        }
        self.zombie.fake_dead = false;
        self.apply_damage_checked(cx.ctx, damage);
        if self.is_dead() {
            self.kill_by(driver, cx);
        }
    }

    /// `addRandomDamageFromCrash(chr, damage)`: one to three parts of the
    /// body are hurt, less with the vehicle's protection, with glass when
    /// windows are broken.
    pub fn crash_injury(&mut self, damage: f32, protection: f32, broken_windows: usize, cx: &mut StateCx<'_, I>) {
        let (sm, chars, ctx) = (cx.sm, cx.chars, cx.ctx);
        if damage < 5.0 || self.is_dead() || self.is_invulnerable(ctx) {
            return;
        }
        let Ok(env) = self.injury_env(sm, ctx) else { return };
        let count = if damage > 70.0 {
            ctx.rand_next_range(2, 4)
        } else if damage > 40.0 {
            ctx.rand_next_range(1, 3)
        } else {
            1
        };
        let types = &chars.sim.body_part_types;
        let (Ok(first), Ok(last)) = (types.index("Hand_L"), types.index("Foot_R")) else { return };
        for _ in 0..count {
            let part = ctx.rand_next_range(first as i32, last as i32 + 1);
            let Ok(slot) = self.part_slot(chars, part) else { continue };
            let mut hurt = ctx.rand_next_float((damage - 15.0).max(1.0), damage.max(2.0)).max(5.0);
            if env.fast_healer {
                hurt *= 0.8;
            } else if env.slow_healer {
                hurt *= 1.2;
            }
            hurt *= match ctx.injury_severity() {
                1 => 0.5,
                3 => 1.5,
                _ => 1.0,
            };
            hurt *= 0.9 * (1.0 - protection.clamp(0.0, 1.0));
            let part = &mut self.body_damage.parts[slot];
            part.add_damage(hurt);
            if hurt > 40.0 && ctx.rand_next(12) == 0 {
                part.generate_deep_wound(&env);
            } else if hurt > 30.0 && ctx.bone_fracture() && ctx.rand_next(12) == 0 {
                let t = ctx.rand_next_range(10, 30) as f32;
                part.generate_fracture_new(&env, t);
            } else {
                part.stiffness = part.stiffness.max(hurt.min(60.0));
            }
            if broken_windows > 0 && ctx.rand_next(12.max(1)) < broken_windows.min(4) as i32 {
                part.generate_deep_shard_wound(&env);
            }
        }
        if self.asleep {
            self.force_awake();
        }
        ctx.event(SimEvent::PlayerGetDamage { kind: "CARCRASHDAMAGE", amount: damage });
    }

    /// `updateWhileInVehicle()`: sitting still rests, and nothing of what
    /// feet do goes on.
    pub(crate) fn update_while_in_vehicle(&mut self, cx: &mut StateCx<'_, I>) -> ScriptResult {
        let (sm, chars, ctx) = (cx.sm, cx.chars, cx.ctx);
        self.vars.fall_time = 0.0;
        self.player.seen_this_frame = false;
        self.player.could_be_seen_this_frame = false;
        self.player.closest_zombie = 1_000_000.0;
        self.player_moving = false;
        self.vars.is_player_moving = false;
        self.running = false;
        self.environment.sprinting = false;
        self.environment.sneaking = false;
        self.vars.charge_time = 0.0;
        self.player.collidable = false;
        self.path.collidable = false;
        self.vars.been_moving_for = (self.vars.been_moving_for - 0.625 * ctx.multiplier()).max(0.0);
        if !self.asleep {
            let gain = ctx.zomboid_globals().imobile_endurance_reduce
                * ctx.endurance_regen_multiplier()
                * self.recovery_mod(sm, chars)? as f64
                * ctx.multiplier() as f64;
            self.stats.add(&Self::stat_ref_pub(chars, "ENDURANCE")?, gain as f32);
        }
        Ok(())
    }
}

// ---- the zombie's states --------------------------------------------------

macro_rules! state {
    ($name:ident, $get:ident, $id:expr) => {
        pub struct $name;
        impl $name {
            const ID: StateId = $id;
        }
        pub fn $get<I: 'static>() -> StateRef<I> {
            static INSTANCE: $name = $name;
            &INSTANCE
        }
    };
}

state!(AttackVehicleState, attack_vehicle, ids::ATTACK_VEHICLE);
state!(VehicleCollisionState, vehicle_collision, ids::VEHICLE_COLLISION);
state!(VehicleCollisionMinorStaggerState, vehicle_minor_stagger, ids::VEHICLE_COLLISION_MINOR_STAGGER);
state!(VehicleCollisionOnGroundState, vehicle_on_ground, ids::VEHICLE_COLLISION_ON_GROUND);

pub fn all<I: 'static>() -> Vec<StateRef<I>> {
    vec![attack_vehicle(), vehicle_collision(), vehicle_minor_stagger(), vehicle_on_ground()]
}

fn is(e: &AnimEventRecord, name: &str) -> bool {
    e.event.event_name.eq_ignore_ascii_case(name)
}

/// The occupant a zombie wants: its vehicle and seat.
fn prey<I: 'static>(owner: &GameCharacter<I>, cx: &mut StateCx<'_, I>) -> Option<(i32, i16, i32, bool, (f32, f32))> {
    let t = owner.vars.target?;
    let c = cx.world.character_mut(t)?;
    let vehicle = c.path.vehicle?;
    Some((t, vehicle, c.path.vehicle_seat, c.is_dead(), (c.vars.x, c.vars.y)))
}

impl<I: 'static> State<I> for AttackVehicleState {
    fn id(&self) -> StateId {
        Self::ID
    }
    fn is_attacking(&self, _owner: &GameCharacter<I>) -> bool {
        true
    }
    fn enter(&self, owner: &mut GameCharacter<I>, _cx: &mut StateCx<'_, I>) {
        owner.clear_var("AttackDidDamage");
        owner.vars.moving = false;
    }
    fn execute(&self, owner: &mut GameCharacter<I>, cx: &mut StateCx<'_, I>) {
        let Some((t, vehicle, seat, dead, target)) = prey(owner, cx) else { return };
        if dead {
            owner.set_zombie_target(None);
            return;
        }
        owner.vars.time_since_seen_flesh = 0.0;
        let me = owner.id;
        if let Some(c) = cx.world.character_mut(t) {
            c.seen.last_targetted_by = Some(me);
        }
        let at = cx.world.vehicle_attack_position(vehicle, seat, target, owner);
        let away = match at {
            Some((x, y)) => (x - owner.vars.x).abs() > 0.15 || (y - owner.vars.y).abs() > 0.15,
            None => true,
        };
        if away && owner.zombie.allow_repath_delay <= 0.0 {
            // Its place next to the car is another one, or the car moved.
            owner.zombie_path_to_character(t, cx);
            owner.zombie.allow_repath_delay = 30.0;
            return;
        }
        let (dx, dy) = (target.0 - owner.vars.x, target.1 - owner.vars.y);
        if dx != 0.0 || dy != 0.0 {
            owner.set_forward_direction(dx, dy);
        }
    }
    fn exit(&self, owner: &mut GameCharacter<I>, _cx: &mut StateCx<'_, I>) {
        owner.clear_var("AttackDidDamage");
        owner.zombie.allow_repath_delay = 0.0;
    }
    fn anim_event(&self, owner: &mut GameCharacter<I>, cx: &mut StateCx<'_, I>, e: &AnimEventRecord) {
        let blow = is(e, "AttackCollisionCheck");
        if !blow && !is(e, "ThumpFrame") {
            return;
        }
        let Some((t, vehicle, seat, dead, _)) = prey(owner, cx) else { return };
        if dead {
            return;
        }
        let at = (owner.vars.x, owner.vars.y, owner.vars.z);
        let view = cx.world.vehicle_attack_view(vehicle, seat, at);
        if !view.adjacent {
            return;
        }
        if let Some(c) = cx.world.character_mut(t) {
            c.seen.time_since_zombie_attack = 0;
            if c.asleep {
                c.force_awake();
            }
        }
        owner.zombie.time_thumping += 1;
        match cx.world.vehicle_attack(vehicle, seat, (at.0, at.1), owner.zombie.strength) {
            VehicleAttackHit::Passenger if blow && !owner.zombie.no_teeth => {
                let _ = super::states::zombie::damage_target(owner, t, "", cx);
            }
            VehicleAttackHit::Passenger | VehicleAttackHit::Nothing => {}
            VehicleAttackHit::Window => owner.zombie.thump_flag = 3,
            VehicleAttackHit::Bodywork => owner.zombie.thump_flag = 4,
        }
    }
}

impl<I: 'static> State<I> for VehicleCollisionState {
    fn id(&self) -> StateId {
        Self::ID
    }
    fn enter(&self, owner: &mut GameCharacter<I>, _cx: &mut StateCx<'_, I>) {
        owner.vars.moving = false;
        owner.set_var_bool("bPathfind", false);
    }
    fn exit(&self, owner: &mut GameCharacter<I>, _cx: &mut StateCx<'_, I>) {
        owner.vars.vehicle_collision = false;
        owner.vars.shootable = true;
    }
    fn anim_event(&self, owner: &mut GameCharacter<I>, _cx: &mut StateCx<'_, I>, e: &AnimEventRecord) {
        if is(e, "FallOnFront") {
            owner.environment.fall_on_front =
                super::states::stagger_back::parse_boolean(e.event.parameter_value.as_deref());
        }
    }
}

impl<I: 'static> State<I> for VehicleCollisionMinorStaggerState {
    fn id(&self) -> StateId {
        Self::ID
    }
    fn exit(&self, owner: &mut GameCharacter<I>, _cx: &mut StateCx<'_, I>) {
        owner.vars.vehicle_collision = false;
        owner.vars.stagger_back = false;
    }
}

impl<I: 'static> State<I> for VehicleCollisionOnGroundState {
    fn id(&self) -> StateId {
        Self::ID
    }
    fn enter(&self, owner: &mut GameCharacter<I>, _cx: &mut StateCx<'_, I>) {
        owner.vars.on_floor = true;
        owner.vars.moving = false;
    }
    fn exit(&self, owner: &mut GameCharacter<I>, _cx: &mut StateCx<'_, I>) {
        owner.vars.vehicle_collision = false;
        owner.vars.stagger_back = false;
        owner.vars.knocked_down = false;
    }
}
