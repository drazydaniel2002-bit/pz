//! The sounds of the vehicles near the players (`VehicleSounds`): the
//! running engine, the horn, the reverse beeper, the siren and the alarm
//! last as long as the state they belong to, with the FMOD parameters of
//! their vehicle; the rest is played once when it happens.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use pz_lua_api::bind_audio::sound_system;
use pz_sound::emitter::ParentObject;
use pz_sound::params::FmodParameter;
use pz_sound::world_emitters::EmitterRef;
use pz_vehicles::{BaseVehicle, VehicleRef};

/// How far from every player a vehicle's emitter is given back.
const HEARD: f32 = 120.0;
/// The seconds between two noises of a horn, for the zombies.
const HORN_EVERY: f32 = 1.0;

/// The parameters of a vehicle's sounds, in order.
const PARAMETERS: [&str; 10] = [
    "VehicleBrake",
    "VehicleEngineCondition",
    "VehicleGear",
    "VehicleLoad",
    "VehicleRoadMaterial",
    "VehicleRPM",
    "VehicleSkid",
    "VehicleSpeed",
    "VehicleSteer",
    "VehicleTireMissing",
];

/// The lasting sounds, in order.
const LOOPS: usize = 5;

type Values = Rc<Cell<[f32; PARAMETERS.len()]>>;

struct Playing {
    emitter: EmitterRef,
    values: Values,
    /// The name and the handle of each lasting sound.
    loops: [(Option<String>, i64); LOOPS],
    horn: f32,
    seen: bool,
}

/// One emitter for every vehicle that sounds.
#[derive(Default)]
pub struct VehicleSounds {
    playing: HashMap<i16, Playing>,
}

/// `VehicleRPM`: idling is always at 800, however fast this engine idles.
fn rpm(engine_speed: f32, idle: f32) -> f32 {
    let speed = engine_speed.clamp(0.0, 7000.0);
    let idle = (idle * 1.1).clamp(1.0, 6999.0);
    let v = if speed < idle { speed / idle * 800.0 } else { 800.0 + (speed - idle) / (7000.0 - idle) * 6200.0 };
    (v / 50.0).ceil() * 50.0
}

fn values(v: &BaseVehicle) -> [f32; PARAMETERS.len()] {
    let st = v.st();
    let ctrl = st.ctrl.clone();
    let gas = ctrl.as_ref().is_some_and(|c| c.is_gas || c.is_gas_r);
    let brake = ctrl.as_ref().is_some_and(|c| c.is_break);
    let steer = ctrl.as_ref().map_or(0.0, |c| c.vehicle_steering.abs());
    let gear = st.transmission_number.index() as f32 + 1.0;
    drop(st);
    let script = v.script();
    let wheels = script.as_ref().map_or(0, |s| s.borrow().wheel_count()).min(4);
    let idle = script.as_ref().map_or(750.0, |s| s.borrow().engine_idle_speed());
    let tires: Vec<bool> = ["TireFrontLeft", "TireFrontRight", "TireRearLeft", "TireRearRight"]
        .iter()
        .filter_map(|id| v.part_by_id(id))
        .map(|p| p.has_item())
        .collect();
    let missing = tires.iter().any(|&on| !on);
    let speed = v.current_absolute_speed_kmh();
    let grip = v.st().wheel_info[..wheels].iter().map(|w| w.skid_info).fold(1.0f32, f32::min);
    let skid = if speed > 5.0 { (100.0 - (grip * 100.0).clamp(0.0, 100.0)).floor() } else { 0.0 };
    let condition = v.engine_part().map_or(100, |p| p.condition()) as f32;
    [
        f32::from(brake),
        (100.0 - condition).clamp(0.0, 100.0),
        gear,
        f32::from(gas),
        // Asphalt, or anything softer.
        f32::from(speed > 1.0 && v.is_doing_offroad()),
        rpm(v.engine_speed() as f32, idle),
        skid,
        speed.floor(),
        (steer * 100.0).floor() / 100.0,
        f32::from(missing),
    ]
}

/// What each lasting sound of the vehicle plays now.
fn loops(v: &BaseVehicle) -> [Option<String>; LOOPS] {
    let script = v.script();
    let Some(script) = script.as_ref() else { return Default::default() };
    let s = script.borrow();
    let sounds = s.sounds();
    let st = v.st();
    let (horn, back, siren, alarm) =
        (st.sound_horn_on, st.sound_back_move_on, st.lightbar_siren_mode, st.alarm.sound_on);
    drop(st);
    let powered = v.battery_charge() > 0.0;
    let siren = (siren > 0 && powered && !v.siren_shutoff_time_expired())
        .then(|| match siren {
            1 => s.lightbar().sound_siren0.clone(),
            2 => s.lightbar().sound_siren1.clone(),
            _ => s.lightbar().sound_siren2.clone(),
        });
    // A script without one of them says "".
    [
        v.is_engine_running().then(|| sounds.engine.clone().unwrap_or_else(|| "VehicleEngineDefault".into())),
        horn.then(|| sounds.horn.clone()).flatten(),
        back.then(|| sounds.back_signal.clone()).flatten(),
        siren,
        (alarm && powered).then(|| v.chosen_alarm_sound()).flatten(),
    ]
    .map(|name| name.filter(|n| !n.is_empty()))
}

impl VehicleSounds {
    /// Starts, moves and stops the lasting sounds. `ears`: where the
    /// players are. Answers which vehicles make a noise with the horn now.
    pub fn update(&mut self, vehicles: &[VehicleRef], ears: &[(f32, f32)], seconds: f32) -> Vec<VehicleRef> {
        let mut noises = Vec::new();
        for p in self.playing.values_mut() {
            p.seen = false;
        }
        let sound = sound_system();
        let Ok(mut sound) = sound.try_borrow_mut() else { return noises };
        for v in vehicles {
            let known = self.playing.contains_key(&v.id());
            let near = ears.iter().any(|e| (v.x() - e.0).abs() < HEARD && (v.y() - e.1).abs() < HEARD);
            let st = v.st();
            let quiet = !st.sound_horn_on && !st.sound_back_move_on && st.lightbar_siren_mode == 0 && !st.alarm.sound_on;
            drop(st);
            // A parked car costs nothing.
            if !near || (!known && quiet && !v.is_engine_running()) {
                continue;
            }
            let wanted = loops(v);
            if wanted.iter().all(Option::is_none) {
                continue;
            }
            let p = self.playing.entry(v.id()).or_insert_with(|| {
                let shared: Values = Default::default();
                let emitter = sound.with_world_emitters(|pool, ctx| {
                    let e = pool.get_free();
                    pool.take_ownership(&e);
                    let mut em = e.borrow_mut();
                    for (i, name) in PARAMETERS.iter().enumerate() {
                        let description = ctx.backend.parameter_description(name);
                        let shared = shared.clone();
                        em.add_parameter(FmodParameter::local(name, description, Box::new(move || shared.get()[i])));
                    }
                    drop(em);
                    e
                });
                Playing { emitter, values: shared, loops: Default::default(), horn: 0.0, seen: true }
            });
            p.seen = true;
            p.values.set(values(v));
            if wanted[1].is_some() {
                p.horn -= seconds;
                if p.horn <= 0.0 {
                    p.horn = HORN_EVERY;
                    noises.push(v.clone());
                }
            } else {
                p.horn = 0.0;
            }
            sound.with_world_emitters(|_, ctx| {
                let mut e = p.emitter.borrow_mut();
                e.set_pos(v.x(), v.y(), v.z());
                for (slot, want) in p.loops.iter_mut().zip(wanted) {
                    if slot.0 != want {
                        if slot.1 != 0 {
                            e.stop_or_trigger_sound(slot.1, ctx);
                            slot.1 = 0;
                        }
                        slot.0 = want;
                    }
                    if let Some(name) = &slot.0 {
                        if slot.1 == 0 || !e.is_playing(slot.1) {
                            slot.1 = e.play_sound_looped_impl(name, ctx);
                        }
                    }
                }
                e.tick(ctx);
            });
        }
        // Silent, gone or far away.
        self.playing.retain(|_, p| {
            if !p.seen {
                sound.with_world_emitters(|pool, ctx| {
                    p.emitter.borrow_mut().stop_all(ctx);
                    pool.return_ownership(p.emitter.clone());
                });
            }
            p.seen
        });
        noises
    }

    /// Stops everything (`IngameState.exit`).
    pub fn stop(&mut self) {
        self.update(&[], &[], 0.0);
    }

    #[cfg(test)]
    pub fn playing_on(&self, vehicle: i16) -> Vec<String> {
        self.playing.get(&vehicle).map_or(Vec::new(), |p| p.loops.iter().filter_map(|l| l.0.clone()).collect())
    }
}

/// The name a one-time sound of the vehicle has in its script, or the
/// usual one.
pub fn once(v: &BaseVehicle, what: &str) -> Option<String> {
    let script = v.script();
    let script = script.as_ref().map(|s| s.borrow());
    let of = |f: fn(&pz_scripts::objects::vehicles::Sounds) -> &Option<String>, usual: &str| {
        Some(script.as_ref().and_then(|s| f(s.sounds()).clone()).unwrap_or_else(|| usual.to_string()))
    };
    match what {
        "engineSound start" => of(|s| &s.engine_start, "VehicleStarted"),
        "engineSound turnOff" => of(|s| &s.engine_turn_off, "VehicleTurnedOff"),
        "engineSound outOfGas" => Some("VehicleRunningOutOfGas".into()),
        "engineSound fail" if v.battery_charge() <= 0.0 => {
            of(|s| &s.ignition_fail_no_power, "VehicleFailingToStartNoPower")
        }
        "engineSound fail" => of(|s| &s.ignition_fail, "VehicleFailingToStart"),
        "VehicleWindowSmash" => Some("SmashWindow".into()),
        _ => what.strip_prefix("playSound ").map(str::to_string),
    }
}

#[cfg(test)]
mod tests {
    use super::rpm;

    #[test]
    fn every_engine_idles_at_the_same_parameter() {
        assert_eq!(rpm(0.0, 750.0), 0.0);
        assert_eq!(rpm(825.0, 750.0), 800.0);
        assert_eq!(rpm(1100.0, 1000.0), 800.0);
        assert_eq!(rpm(7000.0, 750.0), 7000.0);
        assert!(rpm(3000.0, 750.0) > rpm(2000.0, 750.0));
    }
}
