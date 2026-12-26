//! What moving vehicles do to the people and the things in their way, once
//! a tick after the vehicles moved, and the events of the vehicles that
//! need the world: noises for the zombies, crash injuries, damaged
//! objects.

use pz_characters::character::state::{StateCx, StateResult};
use pz_characters::character::vehicles::VehicleHit;
use pz_characters::character::SimEvent;
use pz_lua_api::bind_vehicles::seats::{noise, play_at, seated_character};
use pz_lua_api::LuaManager;
use pz_vehicles::contact::CharacterHit;
use pz_vehicles::{manager, VehicleRef};
use pz_world_states::VehicleObstacle;

use super::VehicleNews;
use crate::iso_world::IsoWorld;
use crate::sim::FrameSim;
use crate::world_update::{died_since, local_players, with_states, with_states_and_characters};

/// How far from a vehicle's middle anything can touch it.
const REACH: f32 = 6.0;
/// The size of a body next to a car.
const BODY_RADIUS: f32 = 0.3;

/// A body a vehicle touched this tick.
struct Touched {
    id: i32,
    vehicle: usize,
    how: How,
}

enum How {
    Hit(CharacterHit),
    RunOver { wheels: usize, kmh: f32 },
}

fn driver_id(v: &VehicleRef) -> Option<i32> {
    let chr = seated_character(&v.driver_regardless_of_tow()?)?;
    let id = chr.try_borrow().ok()?.id;
    Some(id)
}

/// The character that drives the vehicle with this id.
pub(crate) fn driver_of(vehicle: i16) -> Option<i32> {
    driver_id(&manager::vehicle_by_id(vehicle)?)
}

/// The two ends of a body lying at `(x, y)`, facing `forward`.
fn lying(x: f32, y: f32, forward: (f32, f32)) -> ((f32, f32), (f32, f32)) {
    let (fx, fy) = forward;
    ((x + fx * 0.65, y + fy * 0.65), (x - fx * 0.65, y - fy * 0.65))
}

impl IsoWorld {
    /// The contacts of this tick.
    pub(crate) fn vehicle_contacts(&mut self, lua: &mut LuaManager, sim: &FrameSim) -> StateResult<()> {
        let movers: Vec<VehicleRef> = manager::with_cell_vehicles(|all| {
            all.iter().filter(|v| v.should_collide_with_characters()).cloned().collect()
        });
        self.vehicle_hit_pauses(sim, !movers.is_empty());
        if !movers.is_empty() {
            self.vehicles_hit_characters(lua, sim, &movers)?;
            self.vehicles_hit_players(lua, sim, &movers)?;
        }
        self.sirens_draw_zombies();
        self.vehicles_break_objects(sim);
        self.vehicle_news(lua, sim)
    }

    /// The pause between two hits on the same body runs down.
    fn vehicle_hit_pauses(&mut self, sim: &FrameSim, moving: bool) {
        if !moving && !self.vehicle_hits_pending {
            return;
        }
        let dt = pz_characters::SimContext::time_delta(sim);
        let mut pending = false;
        for z in self.zombies.iter_mut().filter(|z| z.vars.vehicle_hit_pause > 0.0) {
            z.update_vehicle_hit_pause(dt);
            pending = true;
        }
        for p in local_players().into_iter().flatten() {
            let mut p = p.borrow_mut();
            if p.vars.vehicle_hit_pause > 0.0 {
                p.update_vehicle_hit_pause(dt);
                pending = true;
            }
        }
        self.vehicle_hits_pending = pending;
    }

    /// Who of the zombies is under or in front of a moving vehicle.
    fn vehicles_hit_characters(
        &mut self,
        lua: &mut LuaManager,
        sim: &FrameSim,
        movers: &[VehicleRef],
    ) -> StateResult<()> {
        let mut touched = Vec::new();
        for (index, v) in movers.iter().enumerate() {
            let (vx, vy, vz) = (v.x(), v.y(), v.z());
            for z in self.zombies.iter() {
                let c = &z.vars;
                if (c.x - vx).abs() > REACH || (c.y - vy).abs() > REACH || (c.z - vz).abs() > 0.8 {
                    continue;
                }
                if !z.can_be_hit_by_vehicle() {
                    continue;
                }
                let how = if c.on_floor || c.crawling {
                    let (head, feet) = lying(c.x, c.y, (c.forward_x, c.forward_y));
                    match v.wheels_over(head, feet) {
                        0 => continue,
                        wheels => {
                            v.bump_over_body(c.x, c.y, wheels);
                            How::RunOver { wheels, kmh: v.speed_2d() * 3.6 }
                        }
                    }
                } else {
                    let dist = ((c.x - vx).powi(2) + (c.y - vy).powi(2)).sqrt();
                    if v.test_collision_with_character(c.next_x, c.next_y, dist, BODY_RADIUS).is_none() {
                        continue;
                    }
                    match v.hit_character(c.x, c.y) {
                        Some(hit) => How::Hit(hit),
                        None => continue,
                    }
                };
                touched.push(Touched { id: z.id, vehicle: index, how });
            }
        }
        if touched.is_empty() {
            return Ok(());
        }
        self.vehicle_hits_pending = true;
        let sm = pz_lua_api::bind_registry::shared_script_manager();
        let chars = pz_lua_api::bind_characters::shared_characters();
        let mut dying = Vec::new();
        let mut killed = Vec::new();
        let IsoWorld { sprites, states_runtime, zombies, models, floor_world, .. } = self;
        let Some(sprites) = sprites.as_mut() else { return Ok(()) };
        let result = with_states_and_characters(
            sprites,
            states_runtime,
            models.as_mut(),
            sim,
            floor_world.as_ref(),
            Some(zombies),
            |w| {
                let chars = chars.borrow();
                for t in &touched {
                    let Some(mut z) =
                        pz_characters::character::state::StateWorld::<pz_lua_api::bind_characters::LuaItem>::take_character(w, t.id)
                    else {
                        continue;
                    };
                    let v = &movers[t.vehicle];
                    let driver = driver_id(v);
                    let from = sim.events.borrow().len();
                    let alive = !z.is_dead();
                    let mut cx = StateCx::new(&sm, &chars, sim, &mut *w);
                    match &t.how {
                        How::Hit(hit) => {
                            z.on_hit_by_vehicle(&VehicleHit { kmh: hit.kmh(), dir: hit.dir, driver }, &mut cx)
                        }
                        How::RunOver { wheels, kmh } => z.on_run_over(*kmh, *wheels, driver, &mut cx),
                    }
                    let state = cx.state_result();
                    if alive && z.is_dead() {
                        killed.push(t.id);
                    }
                    pz_characters::character::state::StateWorld::<pz_lua_api::bind_characters::LuaItem>::put_character(w, z);
                    state?;
                    if died_since(sim, from) {
                        dying.push(t.id);
                    }
                }
                Ok::<_, pz_characters::character::state::StateFailure>(())
            },
        );
        if let Some(Err(error)) = result {
            return self.finish_state_host_fault(lua, None, sim, Vec::new(), error);
        }
        for t in &touched {
            let v = &movers[t.vehicle];
            play_at(v, if matches!(t.how, How::Hit(_)) { "VehicleHitCharacter" } else { "VehicleRunOverBody" });
            if killed.contains(&t.id) {
                if let Some(chr) = v.driver_regardless_of_tow().as_ref().and_then(seated_character) {
                    chr.borrow_mut().zombie_kills += 1;
                }
            }
        }
        self.fire_sim_events(lua, None, sim);
        self.zombies_become_corpses(lua, sim, dying)
    }

    /// A player on foot in the way of a vehicle.
    fn vehicles_hit_players(
        &mut self,
        lua: &mut LuaManager,
        sim: &FrameSim,
        movers: &[VehicleRef],
    ) -> StateResult<()> {
        for p in local_players().into_iter().flatten() {
            let hit = {
                let c = p.borrow();
                if !c.can_be_hit_by_vehicle() {
                    continue;
                }
                let (x, y, z) = (c.vars.x, c.vars.y, c.vars.z);
                movers.iter().find_map(|v| {
                    if (v.x() - x).abs() > REACH || (v.y() - y).abs() > REACH || (v.z() - z).abs() > 0.8 {
                        return None;
                    }
                    let dist = ((x - v.x()).powi(2) + (y - v.y()).powi(2)).sqrt();
                    v.test_collision_with_character(c.vars.next_x, c.vars.next_y, dist, BODY_RADIUS)?;
                    let hit = v.hit_character(x, y)?;
                    Some(VehicleHit { kmh: hit.kmh(), dir: hit.dir, driver: driver_id(v) })
                })
            };
            let Some(hit) = hit else { continue };
            self.vehicle_hits_pending = true;
            self.with_player_in_world(lua, sim, &p, |c, cx| c.on_hit_by_vehicle(&hit, cx))?;
        }
        Ok(())
    }

    /// Runs `f` on a local player with the world at hand, and what follows
    /// from it: its events, and its body if it died.
    fn with_player_in_world(
        &mut self,
        lua: &mut LuaManager,
        sim: &FrameSim,
        p: &pz_lua_api::bind_character_sim::LuaGameCharacterRef,
        f: impl FnOnce(&mut pz_lua_api::bind_character_sim::LuaGameCharacter, &mut StateCx<'_, pz_lua_api::bind_characters::LuaItem>),
    ) -> StateResult<()> {
        let sm = pz_lua_api::bind_registry::shared_script_manager();
        let chars = pz_lua_api::bind_characters::shared_characters();
        let from = sim.events.borrow().len();
        let IsoWorld { sprites, states_runtime, models, floor_world, .. } = self;
        let Some(sprites) = sprites.as_mut() else { return Ok(()) };
        let result = with_states(sprites, states_runtime, models.as_mut(), sim, floor_world.as_ref(), |w| {
            let chars = chars.borrow();
            let mut cx = StateCx::new(&sm, &chars, sim, &mut *w);
            f(&mut p.borrow_mut(), &mut cx);
            cx.state_result()
        });
        let died = died_since(sim, from);
        if let Some(Err(error)) = result {
            return self.finish_state_host_fault(lua, Some(p), sim, Vec::new(), error);
        }
        self.fire_sim_events(lua, Some(p), sim);
        if died {
            self.player_becomes_corpse(lua, sim, p);
        }
        Ok(())
    }

    /// `breakingObjects()`: bushes slow the vehicles down, and what a
    /// vehicle breaks at its speed breaks.
    fn vehicles_break_objects(&mut self, sim: &FrameSim) {
        let movers: Vec<VehicleRef> = manager::with_cell_vehicles(|all| {
            all.iter()
                .filter(|v| v.should_collide_with_objects() && v.speed_2d() > 0.05)
                .cloned()
                .collect()
        });
        // One that stopped is free of what slowed it.
        manager::with_cell_vehicles(|all| {
            for v in all.iter().filter(|v| v.st().breaking_slow_factor != 0.0) {
                if !movers.iter().any(|m| std::rc::Rc::ptr_eq(m, v)) {
                    v.st_mut().breaking_slow_factor = 0.0;
                }
            }
        });
        if movers.is_empty() {
            return;
        }
        let IsoWorld { sprites, states_runtime, zombies, models, floor_world, .. } = self;
        let Some(sprites) = sprites.as_mut() else { return };
        let mut sounds: Vec<(VehicleRef, &'static str)> = Vec::new();
        with_states_and_characters(
            sprites,
            states_runtime,
            models.as_mut(),
            sim,
            floor_world.as_ref(),
            Some(zombies),
            |w| {
                let mut near: Vec<VehicleObstacle> = Vec::new();
                for v in &movers {
                    near.clear();
                    let (ext, _) = (v.script_extents_xyz(), ());
                    let r = (ext.0.max(ext.2) / 2.0 + 1.3).ceil() as i32;
                    let (x, y, z) = (v.xi(), v.yi(), v.zi());
                    for dy in -r..=r {
                        for dx in -r..=r {
                            w.vehicle_obstacles_on((x + dx, y + dy, z), &mut near);
                        }
                    }
                    let kmh = v.current_absolute_speed_kmh();
                    let mass = v.fudged_mass();
                    let mut slow = 0.0f32;
                    let mut entered = v.st().objects_touched.clone();
                    let mut touching = Vec::new();
                    for o in &near {
                        if v.test_collision_with_point(o.at.0, o.at.1, BODY_RADIUS).is_none() {
                            continue;
                        }
                        let key = (o.object.x, o.object.y, o.object.id);
                        touching.push(key);
                        slow = slow.max(o.slow_factor());
                        // The bump of touching it is felt once.
                        let first = !entered.contains(&key);
                        if first {
                            entered.push(key);
                            if let Some(s) = o.slow {
                                v.apply_impulse_from(o.at.0, o.at.1, mass * kmh * s as f32 / 100.0);
                            }
                        }
                        let Some(from) = o.breaks_from_kmh else { continue };
                        if kmh > from {
                            let sound = w.vehicle_break_sound(o.object);
                            if w.hit_by_vehicle(o.object, mass * kmh / 300.0, (v.x(), v.y())) {
                                sounds.push((v.clone(), sound));
                            }
                        } else if first && kmh > 3.0 {
                            sounds.push((v.clone(), "VehicleHitObject"));
                        }
                    }
                    let mut st = v.st_mut();
                    st.breaking_slow_factor = slow.clamp(0.0, 34.0);
                    st.objects_touched = touching;
                }
            },
        );
        for (v, name) in sounds {
            play_at(&v, name);
        }
    }

    /// `damageObjects(damage)`: a crash into doors, windows and built
    /// things.
    fn crash_into_objects(&mut self, sim: &FrameSim, v: &VehicleRef, damage: f32) {
        let IsoWorld { sprites, states_runtime, zombies, models, floor_world, .. } = self;
        let Some(sprites) = sprites.as_mut() else { return };
        let ext = v.script_extents_xyz();
        let r = (ext.0.max(ext.2) / 2.0 + 1.3).ceil() as i32;
        let (x, y, z) = (v.xi(), v.yi(), v.zi());
        with_states_and_characters(
            sprites,
            states_runtime,
            models.as_mut(),
            sim,
            floor_world.as_ref(),
            Some(zombies),
            |w| {
                let mut hit = Vec::new();
                for dy in -r..=r {
                    for dx in -r..=r {
                        let p = (x + dx, y + dy, z);
                        for object in w.crash_targets_on(p) {
                            if v.test_collision_with_point(p.0 as f32 + 0.5, p.1 as f32 + 0.5, 1.0).is_some() {
                                hit.push(object);
                            }
                        }
                    }
                }
                for object in hit {
                    w.hit_by_vehicle(object, damage, (v.x(), v.y()));
                }
            },
        );
    }

    /// What the vehicles reported while they moved.
    fn vehicle_news(&mut self, lua: &mut LuaManager, sim: &FrameSim) -> StateResult<()> {
        let news = match self.vehicles_runtime.as_ref() {
            Some(wv) => wv.take_news(),
            None => return Ok(()),
        };
        for n in news {
            match n {
                VehicleNews::Noise { vehicle, radius } => {
                    if let Some(v) = manager::vehicle_by_id(vehicle) {
                        noise(&v, radius);
                    }
                }
                VehicleNews::DamageObjects { vehicle, damage } => {
                    if let Some(v) = manager::vehicle_by_id(vehicle) {
                        self.crash_into_objects(sim, &v, damage);
                    }
                }
                VehicleNews::Injury { vehicle, seat, damage } => {
                    let Some(v) = manager::vehicle_by_id(vehicle) else { continue };
                    let Some(chr) = v.character(seat).as_ref().and_then(seated_character) else { continue };
                    let protection = v.script().map_or(0.0, |s| s.borrow().player_damage_protection());
                    let glass = v.broken_windows();
                    self.with_player_in_world(lua, sim, &chr, |c, cx| {
                        c.crash_injury(damage, protection, glass, cx)
                    })?;
                }
                VehicleNews::PartAnim { vehicle, part, anim } => {
                    if let (Some(v), Some(wv)) = (manager::vehicle_by_id(vehicle), self.vehicles_runtime.as_ref()) {
                        wv.play_part_anim(&v, &part, &anim);
                    }
                }
                VehicleNews::NormalSpeed => sim.events.borrow_mut().push(SimEvent::SetGameSpeed(1)),
                VehicleNews::ContainersChanged => {
                    lua.trigger_event("OnContainerUpdate", &[]);
                }
                VehicleNews::FillContainers { vehicle } => {
                    if let Some(wv) = self.vehicles_runtime.as_ref() {
                        wv.fill_later(vehicle);
                    }
                }
            }
        }
        self.fill_vehicles(lua);
        Ok(())
    }

    /// Puts their things in the cars that have just appeared: a street of
    /// them comes at once, so only for a moment in each frame.
    fn fill_vehicles(&mut self, lua: &mut LuaManager) {
        const FOR: std::time::Duration = std::time::Duration::from_millis(1);
        let start = std::time::Instant::now();
        while let Some(id) = self.vehicles_runtime.as_ref().and_then(|wv| wv.next_to_fill()) {
            if let Some(v) = manager::vehicle_by_id(id) {
                if let Err(e) = pz_lua_api::bind_item_picker::fill_vehicle(&mut lua.thread, &v) {
                    eprintln!("the loot of {}: {e}", v.script_name());
                }
            }
            if start.elapsed() >= FOR {
                break;
            }
        }
    }
}
