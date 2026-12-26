//! What the population asks of the engine: making animals, their files and
//! the clock.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use pz_characters::character::animal::CtxClock;
use pz_characters::character::SimContext;
use pz_characters::pz_animals::population::{HerdAnimal, PopulationHost, VirtualAnimal};
use pz_characters::pz_animals::{
    character_ref, Animal, AnimalCtx, AnimalEnv, AnimalWorld, JResult, JavaException, NewAnimal, ObjectRef,
};
use pz_lua_api::bind_character_sim::LuaGameCharacter;
use pz_lua_api::live_animals::LiveAnimals;
use pz_world::save::animal::CharacterStatDecl;
use pz_world::save::io::{Reader, SaveError, SaveResult, Writer};
use pz_world::save::items::AllItems;
use pz_world::save::{NoSaveHooks, SaveCtx, SaveSettings, SaveTables};
use pz_world::zones::ZoneId;
use pz_world::{GameRand, IsoMetaGrid, IsoSpriteManager};

use crate::sim::FrameSim;

/// An animal of a herd that is not in the loaded map.
#[derive(Clone, Debug)]
pub struct PopAnimal(pub NewAnimal);

impl HerdAnimal for PopAnimal {
    fn animal_id(&self) -> i32 {
        self.0.animal.animal_id
    }
    fn attach_back_to_mother(&self) -> i32 {
        self.0.animal.attach_back_to_mother
    }
    /// The herd knows its zone; its animals get it when they come to life.
    fn set_animal_zone(&mut self, zone: Option<ZoneId>) {
        if zone.is_none() {
            self.0.animal.animal_zone = None;
        }
    }
    fn set_move_forward_on_zone(&mut self, forward: bool) {
        self.0.animal.move_forward_on_zone = forward;
    }
}

/// The world of an animal nobody sees: it can only have young.
#[derive(Default)]
struct Nowhere {
    born: Option<NewAnimal>,
}

impl AnimalWorld for Nowhere {
    /// Its zone is looked for when it comes to life.
    fn animal_zone_exists(&self, _msb: i64, _lsb: i64) -> bool {
        true
    }
    fn add_new_animal(&mut self, animal: NewAnimal, _into_vehicle: Option<ObjectRef>) -> ObjectRef {
        let id = animal.animal.animal_id;
        self.born = Some(animal);
        character_ref(id)
    }
}

/// [`PopulationHost`] over the files and tables of the loaded save.
pub(super) struct Herds<'a> {
    pub live: &'a LiveAnimals,
    pub sim: &'a FrameSim,
    pub stat_defs: Rc<[CharacterStatDecl]>,
    pub track_chance: i32,
    pub sprites: &'a IsoSpriteManager,
    pub tables: &'a SaveTables,
    pub items: Option<&'a pz_inventory::factory::ScriptItems>,
    pub files: Option<&'a pz_jobs::files::Files>,
    pub save_dir: &'a Path,
    pub no_save: bool,
    pub rand: crate::iso_world::StandardRand,
    /// The herds that come to life, with the zone they were on.
    pub arrived: Vec<(VirtualAnimal<PopAnimal>, Option<(i64, i64)>)>,
}

impl Herds<'_> {
    fn file(&self, x: i32, y: i32) -> PathBuf {
        self.save_dir.join("apop").join(format!("apop_{x}_{y}.bin"))
    }

    fn with_env<R>(&mut self, world: &mut Nowhere, f: impl FnOnce(&mut AnimalEnv<'_>) -> R) -> R {
        let (clock, sandbox) = (CtxClock(self.sim), self.sim.animal_sandbox());
        f(&mut AnimalEnv {
            ctx: AnimalCtx { defs: &self.live.defs, clock: &clock, sandbox: &sandbox },
            rand: &mut self.rand,
            world,
            stat_defs: self.stat_defs.clone(),
            patience_range: (LuaGameCharacter::PATIENCE_MIN, LuaGameCharacter::PATIENCE_MAX),
        })
    }
}

fn saving(e: JavaException) -> SaveError {
    SaveError(e.0)
}

impl PopulationHost<PopAnimal> for Herds<'_> {
    fn rand(&mut self) -> &mut dyn GameRand {
        &mut self.rand
    }
    fn hour(&self) -> i32 {
        pz_characters::pz_animals::AnimalClock::hour(&CtxClock(self.sim))
    }
    fn world_age_hours(&self) -> f64 {
        self.sim.world_age_hours
    }
    fn calendar_millis(&self) -> i64 {
        self.sim.calendar_millis
    }
    fn multiplier(&self) -> f32 {
        self.sim.multiplier
    }
    fn thirty_fps_multiplier(&self) -> f32 {
        self.sim.thirty_fps_multiplier()
    }
    fn animal_track_chance(&self) -> i32 {
        self.track_chance
    }

    fn new_animal(&mut self, animal_type: &str, breed: &str) -> JResult<PopAnimal> {
        let live = self.live;
        let breed = live.defs.def(animal_type).and_then(|d| d.breed_by_name(breed));
        self.with_env(&mut Nowhere::default(), |env| Animal::construct(animal_type, breed, (0.0, 0.0, 0.0), env))
            .map(PopAnimal)
    }

    /// Any age from grown to old.
    fn randomize_age(&mut self, PopAnimal(new): &mut PopAnimal) -> JResult<()> {
        self.with_env(&mut Nowhere::default(), |env| {
            let def = new.animal.adef(env.ctx);
            let youngest = def.min_age.max(0);
            let oldest = def.max_age_geriatric.max(youngest);
            new.animal.data.age = youngest + env.rand.next(oldest - youngest + 1);
            new.animal.data_init_size(&new.chr, env.ctx)?;
            new.animal.data_init_weight(env.ctx)
        })
    }

    fn can_have_baby(&self, PopAnimal(new): &PopAnimal) -> bool {
        let (clock, sandbox) = (CtxClock(self.sim), self.sim.animal_sandbox());
        let ctx = AnimalCtx { defs: &self.live.defs, clock: &clock, sandbox: &sandbox };
        new.animal.data_can_have_baby(&new.chr, ctx)
    }

    fn add_baby(&mut self, PopAnimal(mother): &mut PopAnimal) -> JResult<Option<PopAnimal>> {
        let mut world = Nowhere::default();
        self.with_env(&mut world, |env| mother.animal.add_baby(&mut mother.chr, env))?;
        Ok(world.born.map(PopAnimal))
    }

    fn set_virtual_id(&mut self, PopAnimal(new): &mut PopAnimal, virtual_id: f64, migration_group: &str) {
        new.animal.virtual_id = virtual_id;
        new.animal.migration_group = Some(migration_group.to_string());
    }

    fn set_mother(&mut self, PopAnimal(baby): &mut PopAnimal, PopAnimal(mother): &mut PopAnimal) {
        baby.animal.mother_id = mother.animal.animal_id;
        baby.animal.attach_back_to_mother = mother.animal.animal_id;
    }

    fn save_animal(&mut self, PopAnimal(new): &PopAnimal, w: &mut Writer) -> SaveResult<()> {
        let (clock, sandbox) = (CtxClock(self.sim), self.sim.animal_sandbox());
        let ctx = AnimalCtx { defs: &self.live.defs, clock: &clock, sandbox: &sandbox };
        let mother = Some(new.animal.mother_id).filter(|m| *m > 0);
        let saved = new.animal.to_saved(&new.chr, ctx, mother).map_err(saving)?;
        let settings = SaveSettings { calendar_millis: self.sim.calendar_millis, ..Default::default() };
        let all = AllItems;
        w.i8(1);
        w.i8(self.tables.class_id("Animal"));
        saved.save(
            w,
            &SaveCtx {
                sprites: self.sprites,
                tables: self.tables,
                settings: &settings,
                items: self.items.map_or(&all as &dyn pz_world::save::items::ItemRegistry, |i| i),
                hooks: &NoSaveHooks,
                meta: None,
            },
            false,
        )
    }

    fn load_animal(&mut self, r: &mut Reader<'_>, world_version: i32) -> SaveResult<PopAnimal> {
        let (_serialize, _class) = (r.i8()?, r.i8()?);
        self.with_env(&mut Nowhere::default(), |env| Animal::load(r, world_version, env))
            .map(PopAnimal)
            .map_err(saving)
    }

    fn read_apop(&mut self, x: i32, y: i32) -> std::io::Result<Option<Vec<u8>>> {
        let path = self.file(x, y);
        // One that is still on its way to the disk is the newest.
        if let Some(bytes) = self.files.and_then(|f| f.unwritten(&path)) {
            return Ok(Some(bytes.to_vec()));
        }
        match std::fs::read(path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn write_apop(&mut self, x: i32, y: i32, bytes: &[u8]) -> std::io::Result<()> {
        let path = self.file(x, y);
        if let Some(files) = self.files {
            files.write(path, bytes.to_vec());
            return Ok(());
        }
        std::fs::create_dir_all(self.save_dir.join("apop"))?;
        std::fs::write(path, bytes)
    }

    fn no_save(&self) -> bool {
        self.no_save
    }

    fn from_worker(&mut self, meta: &IsoMetaGrid, herds: Vec<VirtualAnimal<PopAnimal>>) {
        for herd in herds {
            let zone = herd.zone.and_then(|z| meta.zone(z).id).map(|u| (u.msb, u.lsb));
            self.arrived.push((herd, zone));
        }
    }
}
