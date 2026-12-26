//! The animals of the world: the herds that wander where nobody looks
//! (`AnimalPopulationManager`), the live animals of the loaded map
//! ([`pz_lua_api::live_animals`]) and the way from one to the other.
//!
//! A herd comes to life when its chunk loads and goes back to being a line
//! in `apop/apop_<x>_<y>.bin` when it unloads. The population's own module
//! begins with upstream's `antigravity/world-animal-population` branch.

mod herds;
mod update;

#[cfg(test)]
mod lua_tests;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::rc::Rc;

use pz_characters::character::animal::ordered_stat_decls;
use pz_characters::pz_animals::population::{AnimalPopulation, PopCx, RealAnimal, VirtualAnimal, CHUNKS_PER_CELL};
use pz_kahlua::LuaResult;
use pz_lua_api::bind_character_sim::LuaGameCharacterRef;
use pz_lua_api::bind_characters::shared_characters;
use pz_lua_api::bind_world::with_world;
use pz_lua_api::live_animals::{self, settle, LiveAnimals};
use pz_world::chunk::CHUNK_WIDTH;
use pz_world::save::animal::CharacterStatDecl;
use pz_world::IsoSpriteManager;

use crate::iso_world::IsoWorld;
use crate::sim::FrameSim;
use herds::{Herds, PopAnimal};

/// The population and what it needs to come and go.
pub struct WorldAnimals {
    population: AnimalPopulation<PopAnimal>,
    live: Rc<LiveAnimals>,
    /// `SandboxOptions.animalTrackChance`.
    track_chance: i32,
    stat_defs: Rc<[CharacterStatDecl]>,
    /// The cell file each live animal was last written to, by `animalId`.
    saved_to: HashMap<i32, (i32, i32)>,
    no_save: bool,
}

fn chunk_of(x: f32, y: f32) -> (i32, i32) {
    ((x.floor() as i32).div_euclid(CHUNK_WIDTH), (y.floor() as i32).div_euclid(CHUNK_WIDTH))
}

impl WorldAnimals {
    pub fn live(&self) -> &Rc<LiveAnimals> {
        &self.live
    }
    pub fn population(&self) -> &AnimalPopulation<PopAnimal> {
        &self.population
    }

    /// A live animal as the population keeps it.
    fn real(&self, animal: &LuaGameCharacterRef) -> LuaResult<RealAnimal<PopAnimal>> {
        let new = settle::disembody(animal)?;
        let a = animal.borrow();
        let never = (i32::MIN, i32::MIN);
        Ok(RealAnimal {
            x: a.vars.x,
            y: a.vars.y,
            z: a.vars.z,
            move_forward_on_zone: new.animal.move_forward_on_zone,
            forward_direction: (a.vars.forward_x, a.vars.forward_y),
            virtual_id: new.animal.virtual_id,
            migration_group: new.animal.migration_group.clone(),
            last_cell_saved_to: self.saved_to.get(&new.animal.animal_id).copied().unwrap_or(never),
            animal: PopAnimal(new),
        })
    }
}

impl IsoWorld {
    /// `AnimalPopulationManager.init(metaGrid)`, before the first chunk.
    pub(crate) fn init_animals(&mut self, no_save: bool) {
        self.reset_animals();
        let Some(defs) = self.animal_defs.clone() else { return };
        let stat_defs = {
            let chars = shared_characters();
            let chars = chars.borrow();
            match ordered_stat_decls(&chars.sim.character_stats) {
                Ok(s) => s,
                Err(e) => return self.log_update_error(format!("AnimalPopulationManager.init: {e}")),
            }
        };
        let live = LiveAnimals::new(defs, self.action_groups.clone());
        live.class_id.set(self.save_tables.as_ref().map_or(0, |t| t.class_id("Animal")));
        live_animals::install(Some(live.clone()));
        pz_vehicles::vehicles_db::install_animals_saver(Some(live_animals::trailer::saved));
        self.animals = Some(WorldAnimals {
            population: AnimalPopulation::default(),
            live,
            track_chance: pz_lua_api::bind_sandbox::current_double("AnimalTrackChance").map_or(4, |v| (v as i32).max(1)),
            stat_defs,
            saved_to: HashMap::new(),
            no_save,
        });
        self.with_herds(&FrameSim::capture(), |pop, cx| pop.init(false, false, cx));
    }

    /// The world is left: `AnimalPopulationManager.stop()`.
    pub(crate) fn reset_animals(&mut self) {
        if let Some(mut a) = self.animals.take() {
            a.population.stop();
        }
        live_animals::install(None);
        pz_vehicles::vehicles_db::install_animals_saver(None);
    }

    /// Runs `f` with the population; the herds it lets go of come to life.
    fn with_herds<R>(
        &mut self,
        sim: &FrameSim,
        f: impl FnOnce(&mut AnimalPopulation<PopAnimal>, &mut PopCx<'_, PopAnimal>) -> R,
    ) -> Option<R> {
        let IsoWorld { animals, sprites, save_tables, items, files, save_dir, .. } = self;
        let (Some(wa), Some(sprites), Some(tables)) = (animals.as_mut(), sprites.as_ref(), save_tables.as_ref()) else {
            return None;
        };
        let sprites = sprites.borrow();
        let mut host = Herds {
            live: &wa.live,
            sim,
            stat_defs: wa.stat_defs.clone(),
            track_chance: wa.track_chance,
            sprites: &sprites,
            tables,
            items: items.as_ref(),
            files: files.as_deref(),
            save_dir,
            no_save: wa.no_save,
            rand: crate::iso_world::StandardRand,
            arrived: Vec::new(),
        };
        let population = &mut wa.population;
        let out = with_world(|w| {
            let meta = w.meta_grid.as_mut()?;
            Some(f(population, &mut PopCx { meta, defs: &wa.live.defs, host: &mut host }))
        });
        let arrived = std::mem::take(&mut host.arrived);
        drop(host);
        drop(sprites);
        if !arrived.is_empty() {
            self.herds_arrive(arrived);
        }
        out
    }

    /// `AnimalManagerMain.fromWorker(animals)`.
    fn herds_arrive(&mut self, herds: Vec<(VirtualAnimal<PopAnimal>, Option<(i64, i64)>)>) {
        let Some(live) = self.animals.as_ref().map(|a| a.live.clone()) else { return };
        for (herd, zone) in herds {
            let (x, y, z) = (herd.x, herd.y, herd.z);
            let spread = herd.animals.len() > 1;
            for PopAnimal(mut new) in herd.animals {
                // A herd is one point on its trail: its animals stand
                // around it.
                let (mut ax, mut ay) = (x, y);
                if spread {
                    if let Some(free) = self.sprites.as_ref().and_then(|s| free_near(&s.borrow(), x, y, z)) {
                        (ax, ay) = free;
                    }
                }
                (new.chr.x, new.chr.y, new.chr.z) = (ax, ay, z);
                new.animal.animal_zone = zone.or(new.animal.animal_zone);
                new.animal.move_forward_on_zone = herd.move_forward_on_zone;
                new.animal.virtual_id = herd.id;
                new.animal.migration_group = herd.migration_group.clone().or(new.animal.migration_group);
                // Saved twice (the game closed in the middle): one of them.
                if live.by_animal_id(new.animal.animal_id).is_some() {
                    continue;
                }
                let id = self.new_object_id();
                match settle::embody(&live, new, id) {
                    Ok(animal) => {
                        {
                            let mut a = animal.borrow_mut();
                            let (fx, fy) = herd.forward_direction;
                            if fx != 0.0 || fy != 0.0 {
                                a.vars.forward_x = fx;
                                a.vars.forward_y = fy;
                            }
                        }
                        live.enters(animal);
                    }
                    Err(e) => self.log_update_error(format!("AnimalManagerMain.fromWorker: {e:?}")),
                }
            }
        }
    }

    pub(crate) fn new_object_id(&mut self) -> i32 {
        self.next_object_id = self.next_object_id.wrapping_add(1);
        self.next_object_id
    }

    /// `ZoneGenerator.genAnimalsPath`: the cell of the chunk has trails now.
    pub(crate) fn animals_gen_path(&mut self, wx: i32, wy: i32) {
        let (cx_, cy) = (wx.div_euclid(CHUNKS_PER_CELL), wy.div_euclid(CHUNKS_PER_CELL));
        self.with_herds(&FrameSim::capture(), |pop, cx| pop.alloc_cell_at(cx_, cy, cx));
    }

    /// `AnimalPopulationManager.addChunkToWorld(chunk)`.
    pub(crate) fn animals_chunk_added(&mut self, wx: i32, wy: i32) {
        if self.animals.is_none() {
            return;
        }
        let added = self.with_herds(&FrameSim::capture(), |pop, cx| pop.add_chunk_to_world(wx, wy, false, cx));
        if let Some(Err(e)) = added {
            self.log_update_error(format!("AnimalPopulationManager.addChunkToWorld: {}", e.0));
        }
    }

    /// `AnimalPopulationManager.removeChunkFromWorld(chunk)`: the animals
    /// on it go back to the population.
    pub(crate) fn animals_chunk_removed(&mut self, wx: i32, wy: i32) {
        let Some(wa) = self.animals.as_mut() else { return };
        if !wa.population.remove_chunk_from_world_begin(wx, wy) {
            return;
        }
        let here: Vec<LuaGameCharacterRef> = {
            // What a trailer holds goes where the trailer goes.
            let carried = wa.live.vehicles.borrow();
            let here = |a: &LuaGameCharacterRef| {
                let a = a.borrow();
                !carried.contains_key(&a.id) && chunk_of(a.vars.x, a.vars.y) == (wx, wy)
            };
            wa.live.list().into_iter().filter(here).collect()
        };
        self.animals_join_the_herds(here);
        self.with_herds(&FrameSim::capture(), |pop, _| pop.remove_chunk_from_world_end(wx, wy));
    }

    /// The animals that followed their trail where nothing is loaded.
    fn animals_walk_off(&mut self, live: &LiveAnimals) {
        let gone = live.walked_off.take();
        if !gone.is_empty() {
            self.animals_join_the_herds(gone.into_iter().filter_map(|id| live.by_id(id)).collect());
        }
    }

    /// `virtualizeAnimal`: live animals go back to the population.
    fn animals_join_the_herds(&mut self, animals: Vec<LuaGameCharacterRef>) {
        let Some(wa) = self.animals.as_mut() else { return };
        let (mut leaving, mut errors) = (Vec::new(), Vec::new());
        for animal in animals {
            match wa.real(&animal) {
                Ok(real) => leaving.push(real),
                Err(e) => errors.push(format!("AnimalPopulationManager.virtualizeAnimal: {e:?}")),
            }
            let id = animal.borrow().id;
            wa.live.leaves(id);
        }
        let failed = self.with_herds(&FrameSim::capture(), |pop, cx| {
            leaving.into_iter().filter_map(|real| pop.add_real_animal(real, cx).err()).collect::<Vec<_>>()
        });
        errors.extend(failed.into_iter().flatten().map(|e| format!("AnimalPopulationManager.n_addAnimal: {}", e.0)));
        for e in errors {
            self.log_update_error(e);
        }
    }

    /// `AnimalPopulationManager.save()`: the live animals and the herds.
    pub(crate) fn save_animals(&mut self, sim: &FrameSim) {
        let Some(wa) = self.animals.as_ref() else { return };
        let (mut ids, mut reals, mut errors) = (Vec::new(), Vec::new(), Vec::new());
        // What a trailer holds is saved with the trailer.
        let carried = wa.live.vehicles.borrow().clone();
        for animal in wa.live.list() {
            if carried.contains_key(&animal.borrow().id) {
                continue;
            }
            match wa.real(&animal) {
                // The bodies on the ground are the chunk's.
                Ok(real) if real.animal.0.chr.health > 0.0 => {
                    ids.push(real.animal.0.animal.animal_id);
                    reals.push(real);
                }
                Ok(_) => (),
                Err(e) => errors.push(format!("AnimalPopulationManager.save: {e:?}")),
            }
        }
        match self.with_herds(sim, |pop, cx| pop.save(reals, cx)) {
            Some(Ok(saved_to)) => {
                if let Some(wa) = self.animals.as_mut() {
                    wa.saved_to = ids.into_iter().zip(saved_to).collect();
                }
            }
            Some(Err(e)) => errors.push(format!("AnimalPopulationManager.save: {}", e.0)),
            None => (),
        }
        for e in errors {
            self.log_update_error(e);
        }
    }
}

/// A free square within two of `(x, y)`, its middle.
fn free_near(sprites: &IsoSpriteManager, x: f32, y: f32, z: f32) -> Option<(f32, f32)> {
    let (sx, sy, sz) = (x.floor() as i32, y.floor() as i32, z.floor() as i32);
    with_world(|w| {
        let (Some(cell), Some(meta)) = (w.cell.as_ref(), w.meta_grid.as_ref()) else { return None };
        (0..6).find_map(|_| {
            let (nx, ny) = (sx + pz_core::random::next(5) - 2, sy + pz_core::random::next(5) - 2);
            let square = cell.get_grid_square(nx, ny, sz)?;
            let square = square.try_borrow().ok()?;
            pz_world_states::Env::new(cell, sprites, meta).is_free(&square).then_some((nx as f32 + 0.5, ny as f32 + 0.5))
        })
    })
}
