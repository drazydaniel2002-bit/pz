//! A frame of the live animals: `MovingObjectUpdateScheduler` for them,
//! what they did to the players and to the world, and `HutchManager`.

use std::rc::Rc;

use pz_characters::character::animal::hurt::AnimalAttack;
use pz_characters::character::player::PlayerUpdate;
use pz_characters::character::state::{StateCx, StateFailure, StateResult, StateWorld};
use pz_lua_api::bind_character_sim::LuaGameCharacterRef;
use pz_lua_api::bind_characters::{shared_characters, LuaItem};
use pz_lua_api::bind_world::look_at_world;
use pz_lua_api::live_animals::{settle, trailer, voice, LiveAnimals};
use pz_lua_api::LuaManager;

use crate::iso_world::IsoWorld;
use crate::sim::FrameSim;
use crate::world_update::{
    died_since, fill_square_environment, local_players, with_states_and_characters, with_states_characters_and_path,
    LentModels,
};

/// The players, their ids in the character list and those of the animals.
type Lent = (Vec<LuaGameCharacterRef>, Vec<i32>, Vec<i32>);

/// The animals lent to what a player does, and their ids.
pub(crate) type Prey = (Rc<LiveAnimals>, Vec<i32>);

impl IsoWorld {
    pub(crate) fn live_animals(&self) -> Option<Rc<LiveAnimals>> {
        self.animals.as_ref().map(|a| a.live().clone())
    }

    /// The live animals and then the players at the end of the character
    /// list; [`Self::return_animals`] undoes it.
    fn lend_animals(&mut self, live: &LiveAnimals) -> Lent {
        let animals = live.lend(&mut self.zombies);
        let players: Vec<LuaGameCharacterRef> = local_players().into_iter().flatten().collect();
        let lent = self.lend_players(&players);
        (players, lent, animals)
    }

    fn return_animals(&mut self, live: &LiveAnimals, (players, lent, animals): Lent) {
        self.return_players(&players, lent);
        for id in live.take_back(&mut self.zombies, animals) {
            self.log_update_error(format!("IsoAnimal {id} left the character list while it was lent"));
        }
    }

    /// The live animals at the end of the character list, for a player to
    /// see and to hit them; [`Self::return_prey`] undoes it.
    pub(crate) fn lend_prey(&mut self) -> Option<Prey> {
        let live = self.live_animals().filter(|l| !l.is_empty())?;
        let ids = live.lend(&mut self.zombies);
        Some((live, ids))
    }

    pub(crate) fn return_prey(&mut self, prey: Option<Prey>) {
        let Some((live, ids)) = prey else { return };
        for id in live.take_back(&mut self.zombies, ids) {
            self.log_update_error(format!("IsoAnimal {id} left the character list while a player had it"));
        }
    }

    /// `AnimalPopulationManager.update()`, then each live animal's
    /// `preupdate` and `update`.
    pub(crate) fn update_animals(&mut self, lua: &mut LuaManager, sim: &FrameSim) -> StateResult<()> {
        let Some(live) = self.live_animals() else { return Ok(()) };
        if let Some(Err(e)) = self.with_herds(sim, |pop, cx| pop.update_virtual_animals(cx)) {
            self.log_update_error(format!("AnimalPopulationManager.update: {e}"));
        }
        trailer::update(&mut lua.thread, &live);
        if !live.is_empty() {
            self.update_live_animals(lua, sim, &live)?;
        }
        self.settle_animals(lua, &live);
        let players: Vec<(f32, f32)> =
            local_players().into_iter().flatten().map(|p| (p.borrow().vars.x, p.borrow().vars.y)).collect();
        voice::update(&live, &players);
        Ok(())
    }

    fn update_live_animals(&mut self, lua: &mut LuaManager, sim: &FrameSim, live: &LiveAnimals) -> StateResult<()> {
        for _ in 0..live.ids_missing() {
            let id = self.new_object_id();
            live.give_id(id);
        }
        let sm = pz_lua_api::bind_registry::shared_script_manager();
        let chars = shared_characters();
        let lent = self.lend_animals(live);
        let mut dying = Vec::new();
        let IsoWorld {
            sprites,
            states_runtime,
            zombies,
            models,
            floor_world,
            pathfind,
            regions,
            heat_sources,
            hearths,
            ..
        } = self;
        let ran = sprites.as_ref().and_then(|sprites| {
            with_states_characters_and_path(
                sprites,
                states_runtime,
                LentModels::lend(models.as_mut()),
                sim,
                floor_world.as_ref(),
                Some(zombies),
                pathfind.as_mut(),
                None,
                |w| {
                    pz_lua_api::bind_states::with_state_registry(|registry| {
                        let chars = chars.borrow();
                        let mut errors = Vec::new();
                        for &id in &lent.2 {
                            let Some(mut a) = StateWorld::<LuaItem>::take_character(w, id) else { continue };
                            a.preupdate_player();
                            if let Err(error) = fill_square_environment(
                                &mut a,
                                w.cell,
                                w.meta,
                                Some(&*w.sprites),
                                regions.as_ref(),
                                Some(heat_sources),
                                hearths,
                                None,
                            ) {
                                StateWorld::<LuaItem>::put_character(w, a);
                                return Err(StateFailure::from(error));
                            }
                            let from = sim.events.borrow().len();
                            let mut cx = StateCx::new(&sm, &chars, sim, &mut *w);
                            let mut out = PlayerUpdate::default();
                            for order in live.orders(id) {
                                order(&mut a, &mut cx);
                            }
                            let result = a.update_animal(registry, &mut out, &mut cx);
                            let state = cx.state_result();
                            StateWorld::<LuaItem>::put_character(w, a);
                            state?;
                            if died_since(sim, from) {
                                dying.push(id);
                            }
                            if let Err(e) = result {
                                errors.push(format!("IsoAnimal.update: {e}"));
                            }
                        }
                        Ok(errors)
                    })
                },
            )
        });
        self.return_animals(live, lent);
        self.animals_updated(lua, sim, ran, dying)
    }

    /// The end of a phase: its errors, its events and its dead.
    fn animals_updated(
        &mut self,
        lua: &mut LuaManager,
        sim: &FrameSim,
        ran: Option<Result<Vec<String>, StateFailure>>,
        dying: Vec<i32>,
    ) -> StateResult<()> {
        match ran {
            Some(Ok(errors)) => errors.into_iter().for_each(|e| self.log_update_error(e)),
            Some(Err(error)) => return self.finish_state_host_fault(lua, None, sim, Vec::new(), error),
            None => (),
        }
        self.fire_sim_events(lua, None, sim);
        self.animals_become_corpses(lua, sim, dying);
        self.animals_hurt_players(lua, sim)
    }

    /// `postupdate` of the live animals: the move and its collisions, the
    /// action context.
    pub(crate) fn postupdate_animals(&mut self, lua: &mut LuaManager, sim: &FrameSim) -> StateResult<()> {
        let Some(live) = self.live_animals().filter(|l| !l.is_empty()) else { return Ok(()) };
        let sm = pz_lua_api::bind_registry::shared_script_manager();
        let chars = shared_characters();
        let lent = self.lend_animals(&live);
        let mut dying = Vec::new();
        let IsoWorld { sprites, states_runtime, zombies, models, floor_world, .. } = self;
        let ran = sprites.as_ref().and_then(|sprites| {
            with_states_and_characters(
                sprites,
                states_runtime,
                models.as_mut(),
                sim,
                floor_world.as_ref(),
                Some(zombies),
                |w| {
                    let chars = chars.borrow();
                    for &id in &lent.2 {
                        let Some(mut a) = StateWorld::<LuaItem>::take_character(w, id) else { continue };
                        let from = sim.events.borrow().len();
                        let mut cx = StateCx::new(&sm, &chars, sim, &mut *w);
                        a.postupdate_player(&mut cx);
                        let state = cx.state_result();
                        StateWorld::<LuaItem>::put_character(w, a);
                        state?;
                        if died_since(sim, from) {
                            dying.push(id);
                        }
                    }
                    Ok(Vec::new())
                },
            )
        });
        self.return_animals(&live, lent);
        self.animals_updated(lua, sim, ran, dying)?;
        self.settle_animals(lua, &live);
        Ok(())
    }

    /// `ModelManager.update` for the live animals: their animations and
    /// what those set off.
    pub(crate) fn animate_animals(
        &mut self,
        lua: &mut LuaManager,
        sim: &FrameSim,
        models: &mut crate::world_models::WorldModels,
        (dt, days): (f32, f32),
        ids: &mut Vec<i32>,
    ) -> StateResult<()> {
        let Some(live) = self.live_animals().filter(|l| !l.is_empty()) else { return Ok(()) };
        let sm = pz_lua_api::bind_registry::shared_script_manager();
        let chars = shared_characters();
        let mut happened = Vec::new();
        let mut errors = Vec::new();
        for animal in live.list() {
            let mut a = animal.borrow_mut();
            ids.push(a.id);
            match models.update_character(&mut a, dt, days) {
                Ok(events) if events.is_empty() => (),
                Ok(events) => happened.push((a.id, events)),
                Err(e) => errors.push(format!("ModelManager.update: {e}")),
            }
        }
        errors.into_iter().for_each(|e| self.log_update_error(e));
        if happened.is_empty() {
            return Ok(());
        }
        let lent = self.lend_animals(&live);
        let mut dying = Vec::new();
        let IsoWorld { sprites, states_runtime, zombies, floor_world, .. } = self;
        let ran = sprites.as_ref().and_then(|sprites| {
            with_states_and_characters(
                sprites,
                states_runtime,
                Some(models),
                sim,
                floor_world.as_ref(),
                Some(zombies),
                |w| {
                    let chars = chars.borrow();
                    for (id, events) in &happened {
                        let Some(mut a) = StateWorld::<LuaItem>::take_character(w, *id) else { continue };
                        let from = sim.events.borrow().len();
                        let mut cx = StateCx::new(&sm, &chars, sim, &mut *w);
                        let mut state = Ok(());
                        for event in events {
                            a.on_anim_event(event, &mut cx);
                            state = cx.state_result();
                            if state.is_err() {
                                break;
                            }
                        }
                        StateWorld::<LuaItem>::put_character(w, a);
                        state?;
                        if died_since(sim, from) {
                            dying.push(*id);
                        }
                    }
                    Ok(Vec::new())
                },
            )
        });
        self.return_animals(&live, lent);
        self.animals_updated(lua, sim, ran, dying)
    }

    /// `hitConsequences` of the attacks that reached a player.
    fn animals_hurt_players(&mut self, lua: &mut LuaManager, sim: &FrameSim) -> StateResult<()> {
        let attacks: Vec<(i32, AnimalAttack)> = self.live_animals().map(|l| l.attacks.take()).unwrap_or_default();
        let sm = pz_lua_api::bind_registry::shared_script_manager();
        let chars = shared_characters();
        for (id, attack) in attacks {
            let Some(p) = local_players().into_iter().flatten().find(|p| p.borrow().id == id) else { continue };
            let IsoWorld { sprites, states_runtime, models, floor_world, zombies, .. } = self;
            let Some(sprites) = sprites.as_ref() else { return Ok(()) };
            let from = sim.events.borrow().len();
            let result = with_states_and_characters(
                sprites,
                states_runtime,
                models.as_mut(),
                sim,
                floor_world.as_ref(),
                Some(zombies),
                |w| {
                    let chars = chars.borrow();
                    let mut cx = StateCx::new(&sm, &chars, sim, w);
                    p.borrow_mut().on_animal_attack(&attack, &mut cx);
                    cx.state_result()
                },
            );
            let died = died_since(sim, from);
            if let Some(Err(error)) = result {
                return self.finish_state_host_fault(lua, Some(&p), sim, Vec::new(), error);
            }
            self.fire_sim_events(lua, Some(&p), sim);
            if died {
                self.player_becomes_corpse(lua, sim, &p);
            }
        }
        Ok(())
    }

    /// `IsoAnimal.becomeCorpse()` for the ones that died.
    fn animals_become_corpses(&mut self, lua: &mut LuaManager, sim: &FrameSim, mut dying: Vec<i32>) {
        let Some(live) = self.live_animals() else { return };
        dying.sort_unstable();
        dying.dedup();
        for id in dying {
            let Some(animal) = live.by_id(id) else { continue };
            let (placed, errors) = self.place_new_corpses(&[id], sim.world_age_hours as f32);
            errors.into_iter().for_each(|e| self.log_update_error(e));
            if placed.is_empty() {
                continue;
            }
            live.leaves(id);
            drop(animal);
            for body in placed.iter().filter_map(|(_, body)| body.as_ref()) {
                let body = pz_lua_api::bind_dead_body::dead_body_value(body);
                lua.trigger_event("OnContainerUpdate", std::slice::from_ref(&body));
                lua.trigger_event("OnDeadBodySpawn", &[body]);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn animals_become_corpses_for_tests(&mut self, lua: &mut LuaManager, dying: Vec<i32>) {
        self.animals_become_corpses(lua, &FrameSim::capture(), dying);
    }

    /// What the animals left for when nothing of the world is borrowed,
    /// and the hour of the ones in the hutches.
    fn settle_animals(&mut self, lua: &mut LuaManager, live: &LiveAnimals) {
        self.animals_walk_off(live);
        let hutches = look_at_world(|w| w.hutches.clone());
        let next_object_id = &mut self.next_object_id;
        settle::settle(&mut lua.thread, live);
        settle::hutch_hour(&mut lua.thread, live, &hutches, || {
            *next_object_id = next_object_id.wrapping_add(1);
            *next_object_id
        });
    }
}
