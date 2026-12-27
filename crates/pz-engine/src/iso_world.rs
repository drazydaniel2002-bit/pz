//! `zombie.iso.IsoWorld`: the loaded world and `IsoWorld.init`, the world
//! load `GameLoadingState`'s loader runs, in the original's order over the
//! subsystem crates.
//!
//! The meta grid and the current cell live in `pz_lua_api::bind_world`
//! (`IsoWorld.instance.metaGrid` / `currentCell`, which Lua reads); the
//! rest of the world state is here.

use pz_characters::character::save::SaveEnv;
use pz_characters::character::DefaultSimContext;
use pz_characters::CharacterKind;
use pz_core::save_trackers::{InstanceTracker, MetaTracker, Statistics};
use pz_kahlua::Value;
use pz_lua_api::bind_character_sim::{character_value, LuaGameCharacter, LuaGameCharacterRef};
use pz_lua_api::bind_characters::LuaSurvivorDesc;
use pz_lua_api::bind_world::{set_cell, set_meta_grid, look_at_world, with_world};
use pz_lua_api::player_db::{self, LocalPlayerLoad, PlayerDb, VehicleStore};
use pz_lua_api::LuaManager;
use pz_world::chunk::IsoCell;
use pz_world::fix2x::Fix2xTable;
use pz_world::isoregion::IsoRegions;
use pz_world::meta_save::{DefaultMetaEnv, MetaWorld, NetRole};
use pz_world::save::items::AllItems;
use pz_world::save::{SaveHooks, SaveSettings, SaveTables};
use pz_world::streamer::{calc_chunk_width, ChunkStreamer, StreamCtx};
use pz_world::zone_save::{ClockUuids, SpawnedZombieZones};
use pz_world::{
    CreateParams, GameRand, IsoMetaGrid, IsoSpriteManager, ObjectLoadSettings, ObjectTables,
    SpriteTables, WorldGenBounds,
};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

struct EngineSaveHooks<'a> {
    globals: Option<&'a pz_kahlua::TableRef>,
    render: &'a Rc<RefCell<Option<crate::world_render::WorldRender>>>,
}
impl SaveHooks for EngineSaveHooks<'_> {
    fn hutch_max_nest_box(&self, sprite: &str) -> Option<i32> {
        let def = pz_lua_api::farm_definitions::hutch(self.globals?, sprite)?;
        Some(def.get_str("maxNestBox").as_num().unwrap_or(0.0) as i32)
    }
    fn hutch_max_animals(&self, sprite: &str) -> Option<i32> {
        let def = pz_lua_api::farm_definitions::hutch(self.globals?, sprite)?;
        Some(def.get_str("maxAnimals").as_num().unwrap_or(0.0) as i32)
    }
    fn feeding_trough_def(&self, sprite: &str) -> Option<(f32, i32)> {
        let def = pz_lua_api::farm_definitions::trough(self.globals?, sprite)?;
        Some((def.get_str("maxWater").as_num().unwrap_or(0.0) as f32, def.get_str("maxFeed").as_num().unwrap_or(0.0) as i32))
    }
    fn rand_next(&self, min: i32, max: i32) -> i32 {
        pz_core::random::next_range(min, max)
    }
    fn rand_next_float(&self, min: f32, max: f32) -> f32 {
        pz_core::random::next_float(min, max)
    }
    fn mannequin_wear_item(&self, object: &pz_world::IsoObjectRef, item: &pz_inventory::shared::ItemRef) -> pz_inventory::io::SaveResult<()> {
        use pz_inventory::io::SaveError;
        if !pz_lua_api::world_mannequins::wear_item_for_save(object, item)? {
            return Ok(());
        }
        let square = object.try_borrow()
            .map_err(|_| SaveError("mannequin render invalidation: BorrowedObject".into()))?
            .square_slot().cloned();
        let Some(square) = square else { return Ok(()) };
        let (x, y, z) = {
            let square = square.try_borrow()
                .map_err(|_| SaveError("mannequin render invalidation: BorrowedSquare".into()))?;
            (square.x, square.y, square.z)
        };
        let mut render = self.render.try_borrow_mut()
            .map_err(|_| SaveError("mannequin render invalidation: BorrowedRenderer".into()))?;
        if let Some(render) = render.as_mut() {
            render.invalidate_floor_chunk(x.div_euclid(8), y.div_euclid(8), z, u64::MAX);
        }
        // TODO(port): the actual renderSquareOverride, mannequin atlas and
        // AnimatedModel owners are not yet wired into the renderer.
        Ok(())
    }
}

/// `IsoWorld.WorldVersion` in this build (the save format the port reads).
pub const WORLD_VERSION: i32 = 249;

/// How much of a frame goes to making the zombies of new parts of the map
/// real.
pub(crate) const ZOMBIE_CREATION_TIME: std::time::Duration = std::time::Duration::from_millis(1);

/// `Rand` (`RandStandard.INSTANCE`) as the world crates draw from it.
pub struct StandardRand;

impl GameRand for StandardRand {
    fn next(&mut self, max: i32) -> i32 {
        pz_core::random::next(max)
    }
    fn next_float(&mut self) -> f32 {
        pz_core::random::next_float(0.0, 1.0)
    }
}

/// Chunks that entered (`doLoadGridsquare`) or left (`removeFromWorld`)
/// the cell, in order, for the world renderer.
#[derive(Default)]
pub struct RenderChunkEvents {
    pub added: Vec<(i32, i32)>,
    pub removed: Vec<(i32, i32)>,
    /// Floor blood splats the world chunks kept (`IsoChunk.addBloodSplat`),
    /// in order, for the renderer's copy and `invalidateRenderChunkLevel`.
    pub blood: Vec<BloodSplatAdded>,
}

/// One `IsoChunk.addBloodSplat` a world chunk kept: chunk `(wx, wy)`,
/// world position, `type` and `GameTime.getWorldAgeHours()`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BloodSplatAdded {
    pub wx: i32,
    pub wy: i32,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub kind: i32,
    pub world_age: f32,
}

/// What the main menu's Lua leaves on `IsoWorld.instance` for a new game
/// (`CharacterCreationProfession.initWorld` on `OnInitWorld`: the player's
/// descriptor, traits and spawn square). The development entry skips the
/// menu, so it supplies them instead.
#[derive(Clone, Debug, Default)]
pub struct NewGameSetup {
    /// `luaPosX/Y/Z`; `None` picks a point of the map's
    /// `spawnpoints.lua` as `initWorld` does (the `unemployed` list).
    pub spawn: Option<(i32, i32, i32)>,
    /// `WorldGenParams.INSTANCE.setSeedString` (`MapSpawnSelect.saveGenParams`).
    pub seed: String,
}

/// See [`IsoWorld::hot_saved`].
#[derive(Default)]
pub(crate) struct HotSaved {
    pub at: Option<std::time::Instant>,
    /// The rooms and zones of the whole map.
    pub map_at: Option<std::time::Instant>,
    /// Chunks have been written since.
    pub wanted: bool,
}

/// `IsoWorld.instance` and the world singletons `IsoWorld.init` creates.
pub struct IsoWorld {
    pub game_dir: PathBuf,
    pub cache_dir: PathBuf,
    /// `ZomboidFileSystem.getCurrentSaveDir()`.
    pub save_dir: PathBuf,
    /// `IsoWorld.savedWorldVersion` (`-1` for a new game).
    pub saved_world_version: i32,
    /// `spawnRegionName`.
    pub spawn_region: String,
    /// `luaPosX/Y/Z`.
    pub lua_pos: (i32, i32, i32),
    /// `luaDesc`.
    pub lua_player_desc: Option<Rc<RefCell<LuaSurvivorDesc>>>,
    /// `luatraits`.
    pub lua_traits: Vec<Option<Rc<pz_scripts::registry::RegistryKey>>>,
    /// The development stand-in for the menu's `OnInitWorld` handler.
    pub new_game_setup: Option<NewGameSetup>,
    /// `IsoWorld.worldX/worldY`: the chunk player 0's map starts on.
    pub world_x: i32,
    pub world_y: i32,
    /// `IsoChunkMap.worldXa/Ya/Za`.
    pub world_xa: (i32, i32, i32),
    pub world_gen_params: pz_lua_api::bind_world_gen_params::WorldGenParamsRef,
    pub world_gen: Option<pz_worldgen::WorldGenHook>,
    /// `Basements.getInstance()` after `beforeLoadMetaGrid`, handed to the
    /// world generator (`onNewChunkLoaded`).
    pub basements: Option<pz_worldgen::basements::Basements>,
    /// `IsoSpriteManager.instance`.
    /// `IsoSpriteManager.instance`, shared with its Lua object.
    pub sprites: Option<Rc<RefCell<IsoSpriteManager>>>,
    pub object_tables: Option<ObjectTables>,
    pub save_tables: Option<SaveTables>,
    pub save_settings: SaveSettings,
    pub fix2x: Fix2xTable,
    pub rand: StandardRand,
    /// `VehiclesDB2.instance`'s store.
    pub vehicles: VehicleStore,
    /// `PlayerDB.getInstance()` (`PlayerDB.setAllow(true)`).
    pub player_db: Option<PlayerDb>,
    /// `WorldDictionary.isNewGame` (`GameLoadingState.newGame`, set before
    /// the loader runs).
    pub dictionary_new_game: bool,
    /// The save's item registry: `WorldDictionary.data` over the scripts
    /// (`None` until `WorldDictionary.init()` read a `WorldDictionary.bin`).
    pub items: Option<pz_inventory::factory::ScriptItems>,
    /// `ItemConfigurator` selector ID tables populated after `OnLoadedMapZones`.
    pub item_configurator: pz_inventory::item_configurator::ItemConfigurator,
    /// `WorldStreamer.instance` with the chunk maps.
    pub streamer: Option<ChunkStreamer>,
    /// How long the map may take of a frame to follow the players.
    pub(crate) streamer_time: Option<std::time::Duration>,
    /// The thread that writes the chunks and the hot save (`None`: the game
    /// waits for the disk).
    pub(crate) files: Option<std::sync::Arc<pz_jobs::files::Files>>,
    /// The chunks whose furniture waits for its loot.
    pub(crate) unfilled: std::collections::VecDeque<crate::world_activation::Unfilled>,
    /// When the world's other files were last saved with the chunks.
    pub(crate) hot_saved: HotSaved,
    /// A failed native activation stops subsequent handoffs and retains the
    /// actual cursor/receiver for diagnostics and an explicit load abort.
    pub failed_chunk_activation:
        Option<(pz_world::save::chunk_file::ChunkActivationCursor, String)>,
    /// `IsoMetaGrid`'s part of `map_meta.bin` the grid does not keep.
    pub meta_world: MetaWorld,
    pub spawned_zones: SpawnedZombieZones,
    pub uuids: ClockUuids,
    /// `PersistentOutfits.getOutfitNames()`.
    pub outfit_names: Vec<String>,
    /// `ZombiePopulationManager.instance` and `MapCollisionData.instance`.
    pub population: Option<pz_world_popman::WorldPopulation<i32>>,
    /// `IsoRegions`.
    pub regions: Option<Rc<RefCell<IsoRegions>>>,
    /// `PathfindNative`/`PolygonalMap2.instance`.
    pub pathfind: Option<pz_pathfind::host::PathHost>,
    /// `ErosionMain.getInstance()`.
    /// `ErosionMain.getInstance()`, shared with its Lua object.
    pub erosion: Option<Rc<RefCell<pz_erosion::erosion_main::ErosionMain>>>,
    /// `ZomboidRadio.getInstance()` and live world radio/TV devices.
    pub radio: Option<crate::world_radio::WorldRadio>,
    pub instance_tracker: InstanceTracker,
    pub(crate) ambient_parameters: crate::sound::ambient::AmbientParameters,
    pub(crate) house_alarms: crate::sound::house_alarms::HouseAlarms,
    /// The voices, steps and blows of the zombies.
    pub(crate) zombie_sounds: crate::zombie_sounds::ZombieSounds,
    pub(crate) object_sounds: crate::object_sounds::ObjectSounds,
    pub meta_tracker: Rc<RefCell<MetaTracker>>,
    pub statistics: Statistics,
    /// `ObjectIDManager.getInstance()` (`id_manager_data.bin`).
    pub object_ids: pz_world::ObjectIDManager,
    /// `ImportantAreaManager.getInstance()` (`important_area_data.bin`).
    pub important_areas: pz_world::ImportantAreaManager,
    /// World age in minutes when the corpses were last updated.
    pub(crate) corpses_updated_at: f64,
    /// The sandbox preset `map_sand.bin` named.
    pub preset: String,
    /// `IsoCell.getZombieList()`: the real zombies.
    pub zombies: pz_characters::CharacterList<pz_lua_api::bind_characters::LuaItem>,
    /// `ReanimatedPlayers.instance.zombies`: tracked reanimated former players
    /// waiting for their chunk to load (or stored after chunk unload).
    pub reanimated_players: pz_characters::CharacterList<pz_lua_api::bind_characters::LuaItem>,
    /// The stand-ins the local players' cells hold while their characters
    /// are lent to [`Self::zombies`] (`IsoWorld::lend_players`).
    pub player_stand_ins: pz_characters::CharacterList<pz_lua_api::bind_characters::LuaItem>,
    /// The time of a frame the zombies get.
    pub(crate) horde: crate::zombie_turns::HordeTime,
    /// Where the zombies are, while a row of chunks goes.
    pub(crate) zombie_places: pz_characters::character::zombie::places::Places,
    /// The last `IsoMovingObject` id handed out (`IDMax`).
    pub next_object_id: i32,
    /// Object state the character states keep outside the objects.
    pub states_runtime: pz_world_states::StatesRuntime,
    /// Dynamic `ObjectRenderEffects` (`VegetationRustle`, `HitTreeShudder`) and
    /// `TreeSoundManager` (`"Bushes"` 10-slot pool).
    pub render_effects: Rc<RefCell<crate::world_render_effects::WorldRenderEffects>>,
    /// `ActionGroup.getActionGroup(name)`'s loaded groups.
    pub action_groups: pz_characters::character::state::ActionGroups,
    /// `IsoFireManager`.
    pub fire: pz_world::fire::IsoFireManager,
    /// `IsoFireManager.fireSounds`: 20 pooled `FmodSoundEmitter` slots.
    pub fire_sounds: crate::world_fire::FireSoundSlots,
    /// The cell's live `IsoHeatSource` list (permanent fires and hearths).
    pub heat_sources: crate::world_fire::HeatSourceRegistry,
    pub fire_flags: Option<pz_world::fire::manager::FireFlags>,
    /// Per-world `IsoFireplace` and `IsoBarbecue` visual, light, heat, and sound state.
    pub hearths: crate::world_hearths::WorldHearths,
    /// `FliesSound.instance`: corpse-flies emitters and per-player chunk refs.
    pub flies_sound: pz_world::dead_body::flies_sound::FliesSound,
    /// Live `BaseSoundEmitter`s owned by [`Self::flies_sound`].
    pub(crate) flies_emitters: std::collections::HashMap<
        pz_world::dead_body::flies_sound::EmitterId,
        pz_sound::world_emitters::EmitterRef,
    >,
    pub(crate) next_flies_emitter: pz_world::dead_body::flies_sound::EmitterId,
    /// Each local player's `IsoPlayer.sqlId` (its `localPlayers` row; -1
    /// before its first save).
    pub player_sql_ids: [i32; 4],
    /// `IsoDoor`'s double-door offset tables, for the square mutations.
    pub door_tables: Option<Rc<pz_world::square_mutation::DoorTables>>,
    /// Build 42.22 animal genome, breed, track, and migration definitions
    /// (`AnimalDefinitions`, `AnimalGenomeDefinitions`, `AnimalTracksDefinitions`,
    /// `MigrationGroupDefinitions`) loaded from `LuaManager.env`.
    pub animal_defs: Option<Rc<pz_characters::pz_animals::AnimalDefinitionTables>>,
    /// The herds and the live animals.
    pub animals: Option<crate::world_animals::WorldAnimals>,
    /// `IsoWorld.frameNo`.
    pub frame_no: i64,
    /// The last `IsoChunk.loadID` handed out.
    pub chunk_load_id: i16,
    /// `VirtualZombieManager.getKeySpawnChanceD100()`.
    pub key_spawn_chance_d100: f32,
    /// Chunks that entered or left the cell since the renderer last looked.
    pub render_chunks: RenderChunkEvents,
    /// The world renderer (`IsoCell.render`'s state), made on the first
    /// rendered frame.
    farm_globals: Option<pz_kahlua::TableRef>,
    pub render: Rc<RefCell<Option<crate::world_render::WorldRender>>>,
    /// The same live floor service installed for Lua and borrowed states.
    pub(crate) floor_world: Option<Rc<RefCell<crate::floor_world::LiveFloorWorld>>>,
    pub(crate) floor_session: Option<Rc<()>>,
    /// Live character models and animation players for this world.
    pub models: Option<crate::world_models::WorldModels>,
    /// Bullet physics, runtime vehicles and vehicle rendering state.
    pub vehicles_runtime: Option<crate::world_vehicles::WorldVehicles>,
    /// A body was hit by a vehicle a moment ago.
    pub(crate) vehicle_hits_pending: bool,
    /// A siren drew zombies on the last tick.
    pub(crate) siren_heard: bool,
    /// Bullet ragdoll scripts, builder and active simulation tracking.
    pub ragdolls: Option<crate::world_ragdolls::WorldRagdolls>,
    /// Errors of steps that failed without stopping the load (the
    /// original's `ExceptionLogger.logException` calls).
    pub errors: Vec<String>,
}

/// A sandbox option's value as a number (0 when unknown).
pub(crate) fn opt_f64(sb: &pz_sandbox::SandboxOptions, name: &str) -> f64 {
    sb.option_by_name(name)
        .and_then(|o| o.config.get_value_as_string().parse::<f64>().ok())
        .unwrap_or(0.0)
}

/// A boolean sandbox option (false when unknown).
pub(crate) fn opt_bool(sb: &pz_sandbox::SandboxOptions, name: &str) -> bool {
    sb.option_by_name(name)
        .is_some_and(|o| o.config.get_value_as_string() == "true")
}

/// `SandboxOptions.applySettings()`: when the game starts and how long its
/// days are.
fn apply_start(s: &pz_sandbox::SandboxOptions, g: &mut pz_core::game_time::GameTime) {
    g.start_year = s.first_year() + opt_int(s, "StartYear") - 1;
    g.start_month = opt_int(s, "StartMonth") - 1;
    g.start_day = opt_int(s, "StartDay") - 1;
    g.minutes_per_day = s.day_length_minutes() as f32;
    g.start_time_of_day = match opt_int(s, "StartTime") {
        1 => 7.0,
        3 => 12.0,
        4 => 14.0,
        5 => 17.0,
        6 => 21.0,
        7 => 0.0,
        8 => 2.0,
        9 => 5.0,
        _ => 9.0,
    };
}

pub(crate) fn opt_int(sb: &pz_sandbox::SandboxOptions, name: &str) -> i32 {
    sb.option_by_name(name)
        .and_then(|o| o.config.get_value_as_string().parse::<f64>().ok())
        .map_or(0, |v| v as i32)
}

/// `SandboxOptions.instance` (created on first use, as Lua does).
pub(crate) fn sandbox(lua: &mut LuaManager) -> Option<Rc<RefCell<pz_sandbox::SandboxOptions>>> {
    let v = pz_lua_api::bind_sandbox::instance(&mut lua.thread).ok()?;
    let Value::Object(o) = v else { return None };
    o.as_any()
        .downcast_ref::<pz_lua_api::bind_sandbox::SandboxObj>()
        .map(|s| s.0.clone())
}

fn sandbox_vars(lua: &LuaManager) -> Option<pz_kahlua::TableRef> {
    match lua.thread.globals().get_str("SandboxVars") {
        Value::Table(t) => Some(t),
        _ => None,
    }
}

/// Retire whole square and object owners after all callbacks and
/// world/sprite guards. A failed frame may leave these pinned until the
/// next successful boundary or the cell's borrow-free shutdown.
pub(crate) fn drain_retired_world_objects() {
    let retired = with_world(|world| world.cell.as_mut().map(IsoCell::take_retired_owners));
    drop(retired);
}

impl IsoWorld {
    pub(crate) fn apply_snow_effects(&self, effects: pz_lua_api::bind_climate::SnowEffects) {
        if let Some(target) = effects.target {
            pz_lua_api::bind_world::set_snow_target(target);
        }
        if let (Some(snow), Some(erosion), Some(sprites)) = (effects.ice_queen, &self.erosion, &self.sprites) {
            erosion.borrow_mut().ice_queen.set_snow(&sprites.borrow(), snow);
        }
    }

    /// `new IsoWorld()` for the save `<cache>/Saves/<Core.gameMode>/<Core.gameSaveWorld>`.
    pub fn new(game_dir: &Path, cache_dir: &Path, save_dir: PathBuf) -> Self {
        IsoWorld {
            game_dir: game_dir.to_path_buf(),
            cache_dir: cache_dir.to_path_buf(),
            save_dir,
            saved_world_version: -1,
            spawn_region: String::new(),
            lua_pos: (-1, -1, -1),
            lua_player_desc: None,
            lua_traits: Vec::new(),
            new_game_setup: None,
            world_x: 0,
            world_y: 0,
            world_xa: (0, 0, 0),
            world_gen_params: pz_lua_api::bind_world_gen_params::shared_world_gen_params(),
            world_gen: None,
            basements: None,
            sprites: None,
            object_tables: None,
            save_tables: None,
            save_settings: SaveSettings::default(),
            fix2x: Fix2xTable::default(),
            rand: StandardRand,
            vehicles: VehicleStore::default(),
            player_db: None,
            dictionary_new_game: false,
            items: None,
            item_configurator: pz_inventory::item_configurator::ItemConfigurator::new(),
            streamer: None,
            streamer_time: crate::world_update::STREAMER_TIME_PER_FRAME,
            files: None,
            unfilled: Default::default(),
            hot_saved: HotSaved::default(),
            failed_chunk_activation: None,
            meta_world: MetaWorld::default(),
            spawned_zones: SpawnedZombieZones::default(),
            uuids: ClockUuids::default(),
            outfit_names: Vec::new(),
            population: None,
            regions: None,
            pathfind: None,
            erosion: None,
            radio: None,
            instance_tracker: InstanceTracker::default(),
            ambient_parameters: Default::default(),
            house_alarms: Default::default(),
            zombie_sounds: Default::default(),
            object_sounds: Default::default(),
            meta_tracker: Default::default(),
            statistics: Statistics::default(),
            object_ids: pz_world::ObjectIDManager::new(),
            important_areas: pz_world::ImportantAreaManager::new(),
            corpses_updated_at: f64::NEG_INFINITY,
            preset: String::new(),
            zombies: Vec::new(),
            reanimated_players: Vec::new(),
            player_stand_ins: Vec::new(),
            horde: Default::default(),
            zombie_places: Default::default(),
            next_object_id: 0,
            states_runtime: Default::default(),
            render_effects: {
                let re = Rc::new(RefCell::new(
                    crate::world_render_effects::WorldRenderEffects::default(),
                ));
                crate::world_render_effects::set_shared_render_effects(Some(re.clone()));
                re
            },
            action_groups: pz_characters::character::state::ActionGroups::from_media(
                game_dir.join("media"),
            ),
            fire: pz_world::fire::IsoFireManager::new(),
            fire_sounds: crate::world_fire::FireSoundSlots::new(),
            heat_sources: crate::world_fire::HeatSourceRegistry::new(),
            fire_flags: None,
            hearths: crate::world_hearths::WorldHearths::new(),
            flies_sound: pz_world::dead_body::flies_sound::FliesSound::new(),
            flies_emitters: std::collections::HashMap::new(),
            next_flies_emitter: 0,
            door_tables: None,
            animal_defs: None,
            animals: None,
            player_sql_ids: [-1; 4],
            frame_no: 0,
            chunk_load_id: 0,
            key_spawn_chance_d100: 0.0,
            render_chunks: RenderChunkEvents::default(),
            farm_globals: None,
            render: Rc::new(RefCell::new(None)),
            floor_world: None,
            floor_session: None,
            models: None,
            vehicles_runtime: None,
            vehicle_hits_pending: false,
            siren_heard: false,
            ragdolls: None,
            errors: Vec::new(),
        }
    }

    /// Clears active dynamic `ObjectRenderEffects`, stops/returns all
    /// `TreeSoundManager` emitters, and detaches the shared handle.
    pub fn reset_render_effects(&mut self) {
        self.render_effects.borrow_mut().reset();
        crate::world_render_effects::set_shared_render_effects(None);
    }

    fn jar(&self) -> PathBuf {
        self.game_dir.join("projectzomboid.jar")
    }

    fn log_error(&mut self, e: impl Into<String>) {
        let e = e.into();
        eprintln!("ERROR: IsoWorld.init: {e}");
        self.errors.push(e);
    }

    /// `ItemConfigurator.Preprocess()` from the loaded `IsoMetaGrid`,
    /// `IsoSpriteManager`, and `ScriptManager`.
    pub fn preprocess_item_configurator(&mut self, sm: &pz_scripts::ScriptManager) {
        let mut zones: Vec<(String, String)> = Vec::new();
        let mut rooms: Vec<String> = Vec::new();
        look_at_world(|w| {
            if let Some(meta) = w.meta_grid.as_ref() {
                for &zid in &meta.zones {
                    let z = meta.zone(zid);
                    zones.push((z.name.clone(), z.zone_type.clone()));
                }
                for &bid in &meta.buildings {
                    if let Some(b) = meta.building_defs.get(bid.0 as usize) {
                        for &rid in &b.rooms {
                            if let Some(r) = meta.room_defs.get(rid.0 as usize) {
                                rooms.push(r.name.clone());
                            }
                        }
                    }
                }
            }
        });
        let mut container_props: Vec<String> = Vec::new();
        let mut tile_sprites: Vec<(String, i32)> = Vec::new();
        if let Some(sprites_rc) = self.sprites.as_ref() {
            let sprites = sprites_rc.borrow();
            let flag = sprites.tables.flag.container;
            for &idx in sprites.named_map.values() {
                if let Some(sp) = sprites.sprites.get(idx) {
                    if sp.properties.has(flag) {
                        if let Some(val) = sp.properties.get(&sprites.alias, "container") {
                            container_props.push(val.to_string());
                        }
                    }
                }
            }
            for &idx in sprites.int_map.values() {
                if let Some(sp) = sprites.sprites.get(idx) {
                    if let Some(name) = sp.name.as_deref() {
                        tile_sprites.push((name.to_string(), sp.id));
                    }
                }
            }
        }
        self.item_configurator.preprocess(
            sm,
            zones.iter().map(|(n, t)| (n.as_str(), t.as_str())),
            rooms.iter().map(String::as_str),
            container_props.iter().map(String::as_str),
            tile_sprites.iter().map(|(n, id)| (n.as_str(), *id)),
        );
    }

    /// `ZomboidFileSystem.getFileInCurrentSave(name)`.
    pub fn file_in_save(&self, name: &str) -> PathBuf {
        self.save_dir.join(name)
    }

    /// Runs `f` with the chunk streamer, the current cell and a
    /// [`StreamCtx`] over the world's systems.
    pub fn with_stream<R>(
        &mut self,
        f: impl FnOnce(&mut ChunkStreamer, &mut IsoCell, &mut StreamCtx<'_>) -> R,
    ) -> Option<R> {
        let no_save = pz_lua_api::bind_core::shared_core().borrow().is_no_save();
        let IsoWorld {
            save_dir,
            sprites,
            object_tables,
            save_tables,
            save_settings,
            fix2x,
            rand,
            vehicles,
            vehicles_runtime,
            streamer,
            world_gen,
            items,
            erosion,
            render, farm_globals,
            radio,
            ..
        } = self;
        // `GameTime.getWorldAgeHours()` as the item loads read it.
        if let Some(items) = items.as_mut() {
            items.world_age_hours = pz_lua_api::bind_climate::shared_game_time()
                .borrow()
                .world_age_hours();
        }
        let dictionary = items.as_ref().map(|i| &i.dictionary);
        let items: &dyn pz_world::save::items::ItemRegistry = match items.as_ref() {
            Some(i) => i,
            None => &AllItems,
        };
        let (Some(streamer), Some(sprites), Some(object_tables), Some(save_tables)) = (
            streamer.as_mut(),
            sprites.as_ref(),
            object_tables.as_ref(),
            save_tables.as_ref(),
        ) else {
            return None;
        };
        let (result, retired) = {
            // Keep this outside both guards: callbacks may finish an outer
            // Lua call while the actual world and sprite manager are borrowed.
            let _collection_deferral = pz_kahlua::gc::defer_collection();
            let mut sprites = sprites.borrow_mut();
            // `ErosionMain.LoadGridsquare` / `ChunkLoaded` from
            // `IsoChunk.doLoadGridsquare`. A borrowed instance (a Lua call
            // into erosion on the stack) skips erosion for this pass rather
            // than aborting the stream.
            let mut erosion_main = erosion.as_ref().and_then(|e| e.try_borrow_mut().ok());
            // `Rand` is the one global generator; this is a second handle.
            let mut erosion_rand = StandardRand;
            let mut erosion_hook =
                erosion_main
                    .as_deref_mut()
                    .map(|main| pz_erosion::erosion_main::ErosionChunkHook {
                        main,
                        hooks: &pz_world::square::NoSquareHooks,
                        cell_objects: true,
                        dictionary,
                        rand: &mut erosion_rand,
                        logs_per_size: Some(&object_tables.logs_per_size),
                    });
            let (result, retired_objects, retired_chunks) = with_world(|w| {
                let (Some(meta), Some(cell)) = (w.meta_grid.as_ref(), w.cell.as_mut()) else {
                    return (None, pz_world::RetiredWorldOwners::default(), Vec::new());
                };
                let mut object_hooks =
                    crate::world_radio::RadioObjectLoadHooks::new(radio.as_ref());
                let sounds = pz_lua_api::bind_zombie::shared_world_sounds();
                let mut sounds = sounds.borrow_mut();
                let mut chunk_hook = pz_world_sound::ClearSoundsOnUnload::new(&mut sounds,
                    erosion_hook.as_mut().map(|h| h as &mut dyn pz_world::save::chunk_file::ChunkLoadHook));
                let vehicle_saver = crate::world_vehicles::WorldVehicles::saver();
                let mut vehicle_meta = crate::world_vehicles::WorldVehicles::meta_hook();
                let mut vehicle_ids_guard = vehicles_runtime
                    .as_ref()
                    .and_then(|wv| wv.ids().try_borrow_mut().ok());
                let mut ctx = StreamCtx {
                    save_dir,
                    meta,
                    sprites: &mut sprites,
                    fix2x,
                    rand,
                    object_tables,
                    object_settings: ObjectLoadSettings::default(),
                    object_hooks: &mut object_hooks,
                    save_tables,
                    save_settings,
                    // The save's `WorldDictionary`; without one (a new game, see
                    // `world_dictionary::init`) items load raw.
                    items,
                    save_hooks: &EngineSaveHooks { render, globals: farm_globals.as_ref() },
                    brand_new: world_gen
                        .as_mut()
                        .map(|h| h as &mut dyn pz_world::chunk::BrandNewHook),
                    chunk_hook: Some(&mut chunk_hook),
                    no_save,
                    vehicles_db: vehicles.conn.as_mut(),
                    vehicle_saver: vehicles_runtime.is_some().then_some(&vehicle_saver as &dyn pz_world::save::vehicles_db::ChunkVehicleSaver),
                    vehicle_meta: vehicles_runtime.is_some().then_some(&mut vehicle_meta as &mut dyn pz_world::save::vehicles_db::VehicleMetaHook),
                    vehicle_ids: vehicle_ids_guard.as_deref_mut(),
                };
                let result = Some(f(streamer, cell, &mut ctx));
                let mut chunks = streamer.take_retired_chunks();
                // These terminal chunks have finished their last save. Keep
                // whole square owners in the cell's retry queue, including
                // never-installed squares still borrowed by a retained user.
                // Move slots only; actual square fields remain untouched.
                for chunk in &mut chunks {
                    for square in chunk.take_square_owners_for_retirement() {
                        cell.retire_square(square);
                    }
                }
                (result, cell.take_retired_owners(), chunks)
            });
            (result, (retired_chunks, retired_objects))
        };
        // A queued floor item may be the last owner of a bag's opaque Lua
        // parent. Its destructor can reenter WORLD and the sprite manager.
        // Both guards above must end before these payloads are destroyed.
        drop(retired);
        result
    }

    /// `readWorldVersion()` (single player: `map_ver.bin`'s first int,
    /// `-1` when missing).
    fn read_world_version(&self) -> i32 {
        match std::fs::read(self.file_in_save("map_ver.bin")) {
            Ok(b) if b.len() >= 4 => i32::from_be_bytes([b[0], b[1], b[2], b[3]]),
            _ => -1,
        }
    }

    /// The menu and direct-game entry update the same static parameters;
    /// a saved world's file then overwrites them in place.
    fn load_world_gen_params(&mut self) {
        let mut params = self.world_gen_params.borrow_mut();
        if let Some(setup) = &self.new_game_setup {
            params.seed_string = setup.seed.clone();
            params.seed = pz_worldgen::java::string_hash(&setup.seed);
        }
        let _ = params.load_file(&self.save_dir);
    }

    /// Loads `AnimalGenomeDefinitions`, `AnimalDefinitions`, `AnimalTracksDefinitions`,
    /// and `MigrationGroupDefinitions` from `env` (`LuaManager.env`).
    pub fn load_animal_definitions(&mut self, env: &pz_kahlua::TableRef) {
        match pz_characters::pz_animals::AnimalDefinitionTables::load(env) {
            Ok(tables) => {
                self.animal_defs = Some(Rc::new(tables));
            }
            Err(e) => {
                self.errors
                    .push(format!("AnimalDefinitions.getAnimalDefs: {e}"));
            }
        }
    }

    /// Reloads `AnimalTracksDefinitions` from `env` (`loadTracksDefinitions`).
    pub fn reload_animal_tracks(&mut self, env: &pz_kahlua::TableRef) {
        match pz_characters::pz_animals::AnimalTracksDefinitions::load_all(env) {
            Ok(tracks) => {
                let mut tables = self
                    .animal_defs
                    .as_deref()
                    .cloned()
                    .unwrap_or_default();
                tables.tracks = tracks;
                self.animal_defs = Some(Rc::new(tables));
            }
            Err(e) => {
                self.errors
                    .push(format!("AnimalTracksDefinitions.loadTracksDefinitions: {e}"));
            }
        }
    }

    /// What is saved while playing goes to the disk from threads of its own:
    /// the original writes the chunks, the cars and the player from its
    /// streamer thread. Without them (the system refuses a thread) the game
    /// waits for the disk.
    pub(crate) fn save_in_background(&mut self) {
        match pz_jobs::files::Files::new() {
            Ok(files) => self.files = Some(std::sync::Arc::new(files)),
            Err(e) => self.log_error(format!("saving in background: {e}")),
        }
        if let Some(Err(e)) = self.vehicles.conn.as_mut().map(|c| c.commit_in_background()) {
            self.log_error(format!("vehicles.db: {e}"));
        }
    }

    /// `IsoWorld.init()` on the loader (`GameLoadingState`'s
    /// `runInner`, between `IsoWorld.instance = new IsoWorld()` and
    /// `OnGameTimeLoaded`). Returns `Err` where the original throws out of
    /// the loader (`unexpectedError`).
    pub fn init(&mut self, lua: &mut LuaManager) -> Result<(), String> {
        pz_lua_api::lua_zombies::install_dresser(crate::zombie_dress::dress_as_told);
        self.horde = crate::zombie_turns::HordeTime::of_a_game();
        self.farm_globals = Some(lua.thread.globals().clone());
        // Server-system registration loads gos_*.bin from this actual world.
        pz_lua_api::global_objects_save::set_save_dir(Some(self.save_dir.clone()));
        let core_rc = pz_lua_api::bind_core::shared_core();
        let (tutorial, no_save, last_stand, game_mode) = {
            let c = core_rc.borrow();
            (
                c.tutorial,
                c.is_no_save(),
                c.is_last_stand(),
                c.game_mode_name().unwrap_or("null").to_owned(),
            )
        };
        if !tutorial {
            // TODO(port): the `RB*` randomized buildings, `RVS*` vehicle
            // stories and `RZS*` zone stories lists (`randomizedBuildingList`,
            // `randomizedVehicleStoryList`, `randomizedZoneList`).
        }
        pz_lua_api::bind_randomized_world::clear_unique_rds_spawned();
        // TODO(port): `BodyDamageSync` (network only).
        self.saved_world_version = self.read_world_version();
        // `map_ver.bin`: the map the save was made on.
        if let Some(v) =
            pz_lua_api::savefile::read_map_ver(&self.file_in_save("map_ver.bin").to_string_lossy())
        {
            if let Some(map) = v.map_name {
                core_rc.borrow_mut().game_map = map;
            }
        }
        // `ObjectIDManager.load` (`id_manager_data.bin`) and
        // `ImportantAreaManager.load` (`important_area_data.bin`).
        self.object_ids.clear();
        self.important_areas.clear();
        if !no_save {
            if let Err(e) = self.object_ids.load_file(&self.save_dir) {
                self.log_error(format!("ObjectIDManager.load: {e}"));
            }
            if let Err(e) = self.important_areas.load_file(&self.save_dir) {
                self.log_error(format!("ImportantAreaManager.load: {e}"));
            }
        }
        // `WorldGenParams.INSTANCE.load()`; a new single-player world keeps
        // the seed the menu set (`MapSpawnSelect.saveGenParams`).
        self.load_world_gen_params();
        // `metaGrid.CreateStep1()`.
        let game_map = core_rc.borrow().game_map.clone();
        let wg = {
            let params = self.world_gen_params.borrow();
            WorldGenBounds {
                min_x: params.min_x_cell,
                min_y: params.min_y_cell,
                max_x: params.max_x_cell,
                max_y: params.max_y_cell,
            }
        };
        let voronois = {
            let seed = self.world_gen_params.borrow().seed();
            let noise_enabled =
                sandbox(lua).is_some_and(|sb| opt_bool(&sb.borrow(), "ZombieVoronoiNoise"));
            pz_worldgen::zombie_voronoi::from_lua_globals(
                lua.thread.globals(),
                seed,
                noise_enabled,
            )
        };
        let meta = {
            let fs = lua.fs.borrow();
            IsoMetaGrid::create(
                &fs,
                CreateParams {
                    game_map: &game_map,
                    world_gen: wg,
                    rand: &mut self.rand,
                    voronois,
                },
            )
            .map_err(|e| format!("IsoMetaGrid.Create: {e}"))?
        };
        let mut meta = meta;
        // `Zone.s_PreferredZoneTypes` / `IsoDirections` for zone
        // registration, and the native clipper (`PZClipper`).
        meta.zone_tables = pz_world::zones::ZoneTables::load_from_game_jar(&self.jar())?;
        meta.clipper = Some(Box::new(crate::zone_clipper::ZoneClipperOps::default()));
        set_meta_grid(Some(meta));
        lua.trigger_event("OnPreDistributionMerge", &[]);
        lua.trigger_event("OnDistributionMerge", &[]);
        lua.trigger_event("OnPostDistributionMerge", &[]);
        // `VehiclesDB2.instance.init()`.
        if !no_save {
            if let Err(e) = self.vehicles.create(&self.save_dir.to_string_lossy()) {
                self.log_error(format!("VehiclesDB2.init: {e}"));
            }
        }
        if !no_save && self.streamer_time.is_some() {
            self.save_in_background();
        }
        println!("triggerEvent OnInitWorld");
        lua.trigger_event("OnInitWorld", &[]);
        if self.new_game_setup.is_some() {
            self.apply_new_game_setup(lua);
        } else {
            // What the menu's handler (`CharacterCreationProfession.initWorld`)
            // set on `IsoWorld.instance`: `luaDesc`, `luatraits` and
            // `luaPosX/Y/Z`.
            use pz_lua_api::bind_world::lua_world;
            self.lua_player_desc = lua_world::lua_player_desc();
            self.lua_traits = lua_world::lua_traits();
            self.lua_pos = lua_world::lua_world_fields().lua_pos;
        }
        // `SandboxOptions.instance.load()`.
        let sb = sandbox(lua).ok_or("SandboxOptions.instance")?;
        self.load_sandbox(lua, &sb);
        pz_lua_api::bind_world::power::install_sandbox(Some(sb.clone()));
        // `IsoGridSquare.lighting[player]` for Lua: the renderer's decoded
        // lighting (undecoded squares keep the constructor's).
        let render = Rc::downgrade(&self.render);
        pz_lua_api::bind_world::square_queries::install_square_light(Some(Box::new(
            move |player, x, y, z| {
                use pz_lua_api::bind_world::square_queries::SquareLighting;
                if player == -1 {
                    // `getLightLevel2()`: `LightingJNI.lightInts[1]`, not
                    // tracked yet (as `StateLighting`).
                    return Some(SquareLighting {
                        light_level: pz_lighting::jni::light_level2(0),
                        mean: pz_lighting::jni::light_level2(0),
                        vis: 0,
                    });
                }
                let render = render.upgrade()?;
                let render = render.try_borrow().ok()?;
                let light = render.as_ref()?.lighting.square_light(player, x, y, z)?;
                Some(SquareLighting { light_level: light.light_level_value(), mean: light.light_mean(), vis: light.vis })
            },
        )));
        let render = Rc::downgrade(&self.render);
        pz_lua_api::bind_world::square_queries::install_sight(Some(Box::new(move |player| {
            let render = render.upgrade()?;
            let render = render.try_borrow().ok()?;
            render.as_ref()?.lighting.sight(player)
        })));
        // `ItemPickerJava.Parse()` (with `InitSandboxLootSettings()`,
        // which the original runs a few steps later from the same
        // options).
        pz_lua_api::bind_item_picker::parse(&lua.thread, sb.clone());
        {
            let gt = pz_lua_api::bind_climate::shared_game_time();
            let options = sb.borrow();
            let days = gt.borrow().world_age_days_since_begin(options.time_since_apo()) as f32;
            pz_lua_api::bind_world::power::set_hydro_power_on(options.does_power_grid_exist(days, 0));
        }
        // `ZomboidGlobals.Load()` (from `media/lua/shared/defines.lua`).
        // TODO(port): `ZomboidGlobals.toLua()` sandbox loot overrides,
        // `survivorDescriptors.clear()`.
        pz_lua_api::bind_character_sim::load_zomboid_globals(lua.thread.globals());
        // `LoadTileDefinitions*` (property strings, custom values, lookup
        // tables, the definitions), `PostTileDefinitions`, then
        // `loadedTileDefinitions`.
        let sm = pz_lua_api::bind_registry::shared_script_manager();
        let entity_names: Vec<String> = sm
            .get_all::<pz_scripts::objects::entity::GameEntityScript>(
                pz_scripts::ScriptType::Entity,
            )
            .iter()
            .filter_map(|e| e.borrow().full_name().ok())
            .collect();
        let tables = SpriteTables::from_game_jar(&self.jar())?;
        // TODO(port): mod tile definitions (`loadModTileDefPropertyStrings`,
        // `loadModTileDefs`) and `registerFakeJumboTree`.
        let mut sprites = IsoSpriteManager::load_tile_definitions_from(
            tables,
            &self.game_dir.join("media"),
            &entity_names,
        )?;
        sprites.post_tile_definitions(&pz_world::sprite::EntitySpriteConfig::from_scripts(&sm));
        let sprites = Rc::new(RefCell::new(sprites));
        pz_lua_api::bind_sprites::install_sprite_manager(Some(sprites.clone()));
        println!("triggerEvent OnLoadedTileDefinitions");
        lua.trigger_event("OnLoadedTileDefinitions", &[pz_lua_api::bind_sprites::instance_value()]);
        // `!IsoSprite.hasNoTextures()`: a client has every tile's textures.
        // TODO(port): the world tile packs are not loaded at boot yet.
        sprites.borrow_mut().loaded_tile_definitions(&|_| true)?;
        self.sprites = Some(sprites);
        self.object_tables = Some(ObjectTables::from_game_jar(&self.jar())?);
        self.save_tables = Some(SaveTables::from_game_jar(&self.jar())?);
        self.door_tables = Some(Rc::new(pz_world::square_mutation::DoorTables::from_jar(
            &pz_classfile::Jar::open(self.jar()).map_err(|e| e.to_string())?,
        )?));
        // `AnimalDefinitions.getAnimalDefs()` (`pz_animals::AnimalDefinitionTables::load`).
        self.load_animal_definitions(lua.thread.globals());
        // TODO(port): `WeatherFxMask.init`.
        pz_lua_api::bind_template_text::initialize(&mut lua.thread);
        // `IsoRegions.init()`.
        let chunk_grid_width = {
            let c = core_rc.borrow();
            calc_chunk_width(c.get_screen_width(), c.get_screen_height())
        };
        self.regions = Some(Rc::new(RefCell::new(IsoRegions::init_world(
            &self.save_dir,
            chunk_grid_width,
            no_save,
        ))));
        // `BentFences.init()` (empty): the registry reads the sandbox's
        // `ZombieLore.FenceThumpersRequired` / `FenceDamageMultiplier`.
        {
            let s = sb.borrow();
            let multiplier = s
                .option_by_name("ZombieLore.FenceDamageMultiplier")
                .and_then(|o| o.config.get_value_as_string().parse::<f64>().ok())
                .unwrap_or(1.0) as f32;
            let bf = pz_lua_api::bind_bent_fences::shared_bent_fences();
            let mut bf = bf.borrow_mut();
            let bf = Rc::make_mut(&mut bf);
            bf.thumpers_required = opt_int(&s, "ZombieLore.FenceThumpersRequired");
            bf.damage_multiplier = multiplier;
        }
        pz_lua_api::bind_object_render_effects::init();
        // TODO(port): `WorldConverter.instance.convert` (and its `worldVersionError`).
        // `SandboxOptions.handleOldZombiesFile2()`.
        self.handle_old_zombies_file2(&sb);
        // `GameTime.init()` then `GameTime.load()`.
        {
            let gt = pz_lua_api::bind_climate::shared_game_time();
            let mut ctx = pz_lua_api::bind_climate::LuaClimateContext::new();
            let mut g = gt.borrow_mut();
            g.init(&mut ctx);
            let mut core = core_rc.borrow_mut();
            if let Err(e) = pz_core::game_time_save::load_map_t_file(
                &mut g,
                &mut core,
                &self.save_dir,
                self.saved_world_version,
            ) {
                drop((g, core));
                self.log_error(format!("GameTime.load: {e}"));
            }
        }
        // TODO(port): `ImprovedFog.init`.
        self.init_radio(lua, &sb, no_save);
        // `GlobalModData.init()`, right after `ZomboidRadio.Init`: reset, load `global_mod_data.bin`, and fire
        // `OnInitGlobalModData(WorldDictionary.isIsNewGame())`.
        if let Err(e) = pz_lua_api::bind_global_moddata::load_file(&self.save_dir, no_save) {
            self.log_error(format!("GlobalModData.init: {e}"));
        }
        lua.trigger_event(
            "OnInitGlobalModData",
            &[pz_kahlua::Value::Bool(self.dictionary_new_game)],
        );
        if let Err(e) = self.instance_tracker.load_file(&self.save_dir, no_save) {
            self.log_error(format!("InstanceTracker.load: {e}"));
        }
        // `ErosionGlobals.Boot` → `ErosionMain` (its `start()` reads
        // `erosion.ini`), whose season `OnInitSeasons` hands to Lua.
        self.boot_erosion(lua, &sb, no_save);
        // `WorldDictionary.init()`: the save's item registry.
        println!("WorldDictionary.init() start");
        let object_names = self
            .erosion
            .as_ref()
            .map(|e| e.borrow().world.get_object_names())
            .unwrap_or_default();
        let dictionary = crate::world_dictionary::init(
            &self.save_dir,
            no_save,
            self.dictionary_new_game,
            &sm,
            &object_names,
        )?;
        sm.post_world_dictionary_init();
        println!("WorldDictionary.init() end");
        pz_lua_api::worldmap::map_definitions::init_from_lua(&lua.thread);
        self.items = match (dictionary, self.save_tables.as_ref()) {
            (Some(d), Some(tables)) => {
                let world_age_hours = pz_lua_api::bind_climate::shared_game_time()
                    .borrow()
                    .world_age_hours();
                let sprites = self.sprites.as_ref().map(|s| s.borrow());
                let inputs = crate::world_dictionary::RegistryInputs {
                    game_dir: &self.game_dir,
                    save_tables: tables,
                    sprites: sprites.as_deref(),
                    world_age_hours,
                    recorded_media: self.radio.as_ref().map(|r| r.recorded_media_names()),
                    channels: self.radio.as_ref().map(|r| r.channel_lists()),
                };
                Some(crate::world_dictionary::script_items(d, inputs))
            }
            _ => None,
        };
        pz_lua_api::hud::world_markers::with_markers(|m| m.init());
        pz_lua_api::ghost_tiles::set_draw_world(true);
        // TODO(port): `FishSchoolManager.init`;
        // `GameEntityManager.Init`.
        let fish_seed = self.rand.next(i32::MAX);
        let fish_age = pz_lua_api::bind_climate::shared_game_time()
            .borrow()
            .world_age_hours();
        pz_lua_api::bind_fish_school::init(fish_seed, fish_age);
        // TODO(port): `WorldMarkers.instance.init`; `GameEntityManager.Init`.
        // `PersistentOutfits.instance.init()`.
        self.outfit_names = pz_lua_api::bind_zombie_outfits::init_persistent_outfits(
            &lua.thread,
            Some((&self.file_in_save("z_outfits.bin"), no_save)),
        );
        // `VehicleIDMap.Reset`, `new VehicleManager()`.
        pz_lua_api::bind_vehicle_manager::reset_vehicle_id_map();
        pz_lua_api::bind_vehicle_manager::init_vehicle_manager();
        // `metaGrid.CreateStep2()`: the building alarms (the adjacent-cell
        // rooms ran in `IsoMetaGrid::create`).
        {
            let s = sb.borrow();
            let alarm = opt_int(&s, "Alarm");
            let alarm_decay = opt_int(&s, "AlarmDecay");
            let power = pz_lua_api::bind_world::power::hydro_power_on();
            let rand = &mut self.rand;
            with_world(|w| {
                if let Some(g) = w.meta_grid.as_mut() {
                    g.assign_alarms(rand, last_stand, power, alarm, || {
                        s.random_alarm_decay(alarm_decay)
                    });
                }
            });
        }
        let bounds = look_at_world(|w| {
            w.meta_grid
                .as_ref()
                .map(|g| (g.min_x, g.min_y, g.max_x, g.max_y))
        });
        pz_lua_api::bind_climate::init_climate_manager(&mut lua.thread, bounds);
        pz_lua_api::bind_stash::init(&mut lua.thread);
        // TODO(port): `SafeHouse.init`, `VirtualZombieManager.instance.init`.
        self.init_designation_registry()?;
        pz_lua_api::bind_basements::before_on_load_map_zones();
        lua.trigger_event("OnLoadMapZones", &[]);
        self.before_load_meta_grid();
        pz_lua_api::bind_building_rooms_editor::load();
        self.load_meta_grid_files()?;
        // `Basements.afterLoadMetaGrid()` releases the spawn locations and
        // headers; the port keeps the headers for `onNewChunkLoaded`.
        println!("triggerEvent OnLoadedMapZones");
        lua.trigger_event("OnLoadedMapZones", &[]);
        // `ItemConfigurator.Preprocess()`.
        self.preprocess_item_configurator(&sm);
        let save_dir = self.save_dir.to_string_lossy().into_owned();
        let is_player_alive = pz_lua_api::savefile::is_player_alive(no_save, &save_dir, 1);
        // `PlayerDB.setAllow(true)`.
        let mut player_db = PlayerDb::new(no_save, &save_dir);
        if self.files.is_some() {
            if let Some(Err(e)) = player_db.store.conn.as_mut().map(|c| c.commit_in_background()) {
                self.log_error(format!("players.db: {e}"));
            }
        }
        self.player_db = Some(player_db);
        let load_character;
        if is_player_alive {
            load_character = true;
            // `LoadPlayerForInfo()`.
            let db = self.player_db.as_mut().unwrap();
            match player_db::load_player_for_info(db, &mut self.vehicles, &save_dir, (0, 0)) {
                LocalPlayerLoad::Db(Some(info)) => {
                    self.world_xa = (info.world_xa, info.world_ya, info.world_za);
                    self.world_x = info.s_world_x;
                    self.world_y = info.s_world_y;
                }
                LocalPlayerLoad::Db(None) => return Ok(()),
                // TODO(port): pre-database saves (`map_p.bin`).
                LocalPlayerLoad::MapPBin(p) => {
                    return Err(format!("{p}: map_p.bin saves are not supported"))
                }
            }
        } else {
            load_character = false;
            self.world_xa = self.lua_pos;
            self.world_x = pz_world::java::fastfloor(self.world_xa.0 as f32 / 8.0);
            self.world_y = pz_world::java::fastfloor(self.world_xa.1 as f32 / 8.0);
        }
        // TODO(port): `selectedDebugScenario` start location.
        // `MapCollisionData.init` and `ZombiePopulationManager.init`.
        self.init_population(&sb, &game_mode, last_stand, no_save);
        self.init_animals(no_save);
        // Pathfinding: `PolygonalMap2.instance.init(metaGrid)`.
        let pf = look_at_world(|w| {
            w.meta_grid
                .as_ref()
                .map(|g| (g.min_x, g.min_y, g.width, g.height))
        });
        if let Some((x, y, wd, h)) = pf {
            let mut service = pz_pathfind::service::PathfindService::new(x, y, wd, h, false);
            // Tests follow the paths frame by frame.
            if !cfg!(test) {
                service.run_in_thread();
            }
            self.pathfind = Some(pz_pathfind::host::PathHost::new(service));
            // GlobalObjectLookup.init(metaGrid), before the cell is loaded.
            pz_lua_api::global_objects::init_lookup(pz_lua_api::global_objects::GridBounds {
                min_x: x,
                min_y: y,
                width: wd,
                height: h,
            });
        }
        // `SpawnPoints.initSinglePlayer`: resolve starter spawn buildings on
        // the meta grid before world generation and chunk streaming.
        pz_lua_api::bind_spawn_points::init_single_player(&mut lua.thread);
        // `WorldStreamer.instance.create()` and
        // `CellLoader.LoadCellBinaryChunk`: the world generator for
        // brand-new chunks, then player 0's chunk map around (worldX, worldY).
        self.world_gen = self.load_world_gen(lua, &sb, &game_map);
        if let Some(g) = self.world_gen.as_mut() {
            g.basements = self.basements.take();
        }
        self.streamer = Some(ChunkStreamer::new(1, chunk_grid_width));
        self.streamer
            .as_mut()
            .unwrap()
            .set_deferred_world_activation(true);
        if let (Some(streamer), Some(files)) = (&mut self.streamer, &self.files) {
            streamer.write_with(files.clone());
        }
        // The dedicated tests load everything where it is asked for.
        if let (Some(streamer), true) = (&mut self.streamer, self.streamer_time.is_some()) {
            if let Err(error) = streamer.look_ahead() {
                self.log_error(format!("the map is not read ahead: {error}"));
            }
        }
        set_cell(Some(IsoCell::default()));
        with_world(|w| {
            if let Some(items) = &self.items {
                w.object_names = items.dictionary.object_names.clone();
                w.sprite_names = Rc::new(items.dictionary.sprite_names.clone());
                w.script_dictionary = Rc::new(crate::world_dictionary::runtime_dictionary(
                    &items.dictionary, &pz_lua_api::bind_registry::shared_script_manager(),
                ));
            }
            w.meta_tracker = Some(self.meta_tracker.clone());
            w.regions = self.regions.clone();
            w.geometry.pathfind = self.pathfind.as_ref().map(|path| path.service().square_changes());
        });
        self.install_floor_world()?;
        let render_weak = Rc::downgrade(&self.render);
        pz_lua_api::bind_tile_overlays::install_overlay_invalidator(Some(Rc::new(
            move |x, y, z| {
                if let Some(render) = render_weak.upgrade() {
                    if let Ok(mut guard) = render.try_borrow_mut() {
                        if let Some(r) = guard.as_mut() {
                            let size = pz_world::chunk::CHUNK_WIDTH;
                            r.invalidate_floor_chunk(
                                x.div_euclid(size),
                                y.div_euclid(size),
                                z,
                                pz_iso_render::chunk::dirty::OBJECT_MODIFY,
                            );
                        }
                    }
                }
            },
        )));
        let (wx, wy) = (self.world_x, self.world_y);
        self.init_vehicles(
            lua,
            &sb,
            (wx - chunk_grid_width / 2, wy - chunk_grid_width / 2, chunk_grid_width),
        );
        self.init_ragdolls();
        self.with_stream(|s, cell, ctx| s.stage_initial_world(wx, wy, cell, ctx));
        // `ClimateManager.postCellLoadSetSnow()`.
        let snow = pz_lua_api::bind_climate::post_cell_load_set_snow(&mut lua.thread);
        self.apply_snow_effects(snow);
        // TODO(port): `MapCollisionData.instance.start()` (the worker
        // thread starts in `startGame`); `MapItem.LoadWorldMap()`.
        // The initial chunks are visible here. IngameState.enter activates their objects.
        if load_character {
            // `currentCell.LoadPlayer(savedWorldVersion)`.
            self.load_player(&save_dir)?;
            self.handle_legacy_listened_lines(true);
        } else {
            self.handle_legacy_listened_lines(false);
            if pz_lua_api::bind_players::num_players() == 0 {
                pz_lua_api::bind_players::set_num_players(1);
            }
            self.create_new_player(lua, &sm)?;
        }
        // `PlayerDB.getInstance().canSavePlayers = true`.
        if let Some(db) = self.player_db.as_mut() {
            db.can_save_players = true;
        }
        // TODO(port): `TutorialManager.activeControlZombies`.
        // `ReanimatedPlayers.loadReanimatedPlayers()`.
        self.load_reanimated_players(no_save);
        if let Some(p) = pz_lua_api::bind_players::player_instance() {
            // `ScriptManager.checkAutoLearn` & `checkMetaRecipes`.
            // TODO(port): `VerifyAllCraftRecipesAreLearnable`.
            // `IsoPlayer.setCurrentSquareFromPosition()`.
            let mut c = p.borrow_mut();
            pz_lua_api::bind_scripts::check_auto_learn(&sm, &mut c);
            pz_lua_api::bind_scripts::check_meta_recipes(&sm, &mut c);
            let (x, y, z) = (
                pz_world::java::fastfloor(c.vars.x),
                pz_world::java::fastfloor(c.vars.y),
                pz_world::java::fastfloor(c.vars.z),
            );
            let exists = look_at_world(|w| {
                w.cell
                    .as_ref()
                    .is_some_and(|cell| cell.get_grid_square(x, y, z).is_some())
            });
            c.path.current_square = exists.then_some((x, y, z));
        }
        // TODO(port): `PopulateCellWithSurvivors`, the cell's object list,
        // `LightingThread.instance.create()`.
        let loaded_meta = self.meta_tracker.borrow_mut().load_file(
            &self.save_dir,
            no_save,
            pz_lua_api::bind_players::player(0).is_some(),
        );
        if let Err(e) = loaded_meta {
            self.log_error(format!("MetaTracker.load: {e}"));
        }
        if let Err(e) = self.statistics.load_file(&self.save_dir, no_save) {
            self.log_error(format!("StatisticsManager.load: {e}"));
        }
        // TODO(port): `AnimationPlayerRecorder.initMessaging`,
        // `WorldDictionary.onWorldLoaded`, and the script / sprite-config
        // load-error check.
        pz_lua_api::bind_puddles::init_weather_fx(&lua.fs.borrow());
        let chunks = look_at_world(|w| w.cell.as_ref().map_or(0, |c| c.chunks.len()));
        let pos = pz_lua_api::bind_players::player(0).map(|p| {
            let p = p.borrow();
            (p.vars.x, p.vars.y, p.vars.z)
        });
        println!(
            "IsoWorld.init: chunk map at {},{}, {chunks} chunks in the cell, player 0 at {pos:?}",
            self.world_x, self.world_y
        );
        Ok(())
    }

    /// The development stand-in for `CharacterCreationProfession.initWorld`
    /// (`OnInitWorld`): a `SurvivorFactory.CreateSurvivor()` descriptor and
    /// a spawn point of the map's `spawnpoints.lua`.
    fn apply_new_game_setup(&mut self, lua: &mut LuaManager) {
        let Some(setup) = self.new_game_setup.clone() else {
            return;
        };
        if self.lua_player_desc.is_none() {
            let sm = pz_lua_api::bind_registry::shared_script_manager();
            let chars = pz_lua_api::bind_characters::shared_characters();
            let made = chars.borrow_mut().create_survivor(&sm);
            match made {
                Ok(d) => {
                    let d = Rc::new(RefCell::new(d));
                    self.dress_new_game_desc(lua, &d);
                    self.lua_player_desc = Some(d);
                }
                Err(e) => self.log_error(format!("SurvivorFactory.CreateSurvivor: {e:?}")),
            }
        }
        self.lua_pos = match setup.spawn {
            Some(p) => p,
            None => match self.map_spawn_point(lua) {
                Some(p) => p,
                None => {
                    self.log_error(
                        "no spawn point was chosen, don't know where to spawn the player",
                    );
                    self.lua_pos
                }
            },
        };
        // What the menu's `getWorld():setLuaPosX/Y/Z` would have set.
        pz_lua_api::bind_world::lua_world::set_lua_pos(self.lua_pos);
    }

    /// The clothes the character creation screen gives a new descriptor:
    /// `CharacterCreationMain:setVisible` calls `randomGenericOutfit`,
    /// which runs `dressWithDefinitions` with
    /// `ClothingSelectionDefinitions.default` (worn items cleared first),
    /// then with the profession's definitions. This runs the same Lua on the
    /// descriptor. No traits are chosen here, so the trait outfits
    /// (`TraitClothingSelectionDefinitions`) are not applied.
    fn dress_new_game_desc(&mut self, lua: &mut LuaManager, desc: &Rc<RefCell<LuaSurvivorDesc>>) {
        const SRC: &str = r#"
local desc = ...
local function dressWithDefinitions(definition, resetWornItems)
    if resetWornItems then
        desc:getWornItems():clear()
    end
    for bodyLocation, profTable in pairs(definition) do
        local chance = profTable.chance
        if not chance or ZombRand(100) < chance then
            desc:setWornItem(ItemBodyLocation.get(ResourceLocation.of(bodyLocation)), nil)
            local items = profTable.items
            local itemType = items[ZombRand(0, #items)+1]
            if itemType then
                local item = instanceItem(itemType)
                if item then
                    desc:setWornItem(ItemBodyLocation.get(ResourceLocation.of(bodyLocation)), item)
                end
            end
        end
    end
end
local default = ClothingSelectionDefinitions.default
if desc:isFemale() then
    dressWithDefinitions(default.Female, true)
else
    dressWithDefinitions(default.Male, true)
end
local profession = ClothingSelectionDefinitions[desc:getCharacterProfession():getName()]
if profession then
    if desc:isFemale() then
        dressWithDefinitions(profession.Female, false)
    elseif profession.Male then
        dressWithDefinitions(profession.Male, false)
    else
        dressWithDefinitions(profession.Female, false)
    end
end
"#;
        let g = lua.thread.globals().clone();
        let result = pz_kahlua::stdlib::load_string(SRC, Some("randomGenericOutfit"), g)
            .map_err(|e| format!("{e:?}"))
            .and_then(|f| {
                let arg = pz_lua_api::bind_characters::survivor_desc_value(desc);
                lua.thread
                    .pcall(&f, &[arg])
                    .map(|_| ())
                    .map_err(|(e, _)| pz_kahlua::exec::java_value_of(&e))
            });
        if let Err(e) = result {
            self.log_error(format!("CharacterCreationMain:randomGenericOutfit: {e}"));
        }
    }

    /// The single-map spawn region `SpawnRegionMgr` builds
    /// (`media/maps/<map>/spawnpoints.lua`'s `SpawnPoints()`), its
    /// `unemployed` list, and one point at `ZombRand(#spawn) + 1`.
    fn map_spawn_point(&mut self, lua: &mut LuaManager) -> Option<(i32, i32, i32)> {
        let map = pz_lua_api::bind_core::shared_core()
            .borrow()
            .game_map
            .clone();
        let map = map.split(';').next().unwrap_or("").to_string();
        let path = lua
            .fs
            .borrow()
            .resolve(&format!("media/maps/{map}/spawnpoints.lua"))?;
        let src = std::fs::read_to_string(&path).ok()?;
        let g = lua.thread.globals().clone();
        let f =
            pz_kahlua::stdlib::load_string(&src, Some(&path.to_string_lossy()), g.clone()).ok()?;
        lua.thread.pcall(&f, &[]).ok()?;
        let Value::Table(points) = lua
            .thread
            .pcall(&g.get_str("SpawnPoints"), &[])
            .ok()?
            .into_iter()
            .next()?
        else {
            return None;
        };
        let Value::Table(list) = points.get_str("unemployed") else {
            return None;
        };
        let n = list.len() as i32;
        if n == 0 {
            return None;
        }
        let Value::Table(p) = list.get_int(pz_core::random::next(n) as i64 + 1) else {
            return None;
        };
        let num = |k: &str| p.get_str(k).as_num();
        let z = num("posZ").unwrap_or(0.0) as i32;
        match (num("worldX"), num("worldY")) {
            // The old format, in 300x300 cells.
            (Some(wx), Some(wy)) => Some((
                (wx * 300.0 + num("posX")?) as i32,
                (wy * 300.0 + num("posY")?) as i32,
                z,
            )),
            _ => Some((num("posX")? as i32, num("posY")? as i32, z)),
        }
    }

    /// `SandboxOptions.load()`: `map_sand.bin` (then
    /// `handleOldZombiesFile1`, `applySettings`, `toLua`), or with no file
    /// `resetToDefault` and `updateFromLua`.
    fn load_sandbox(&mut self, lua: &mut LuaManager, sb: &Rc<RefCell<pz_sandbox::SandboxOptions>>) {
        let vars = sandbox_vars(lua);
        let gt = pz_lua_api::bind_climate::shared_game_time();
        let mut s = sb.borrow_mut();
        match std::fs::read(self.file_in_save("map_sand.bin")) {
            Ok(bytes) => match s.load_bin(&bytes) {
                Ok(preset) => {
                    self.preset = preset;
                    // `handleOldZombiesFile1()` (never on a server): an old
                    // `zombies.ini` holds `ZombieConfig.` options without
                    // the table prefix.
                    s.load_server_zombies_file(&self.file_in_save("zombies.ini"));
                    // `applySettings()`.
                    apply_start(&s, &mut gt.borrow_mut());
                    if let Some(v) = &vars {
                        s.to_lua(v);
                    }
                    return;
                }
                Err(e) => {
                    drop(s);
                    self.log_error(format!("SandboxOptions.load: {e}"));
                    s = sb.borrow_mut();
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                drop(s);
                self.log_error(format!("SandboxOptions.load: {e}"));
                s = sb.borrow_mut();
            }
        }
        s.reset_to_default();
        // `updateFromLua()`.
        let mut g = gt.borrow_mut();
        // Legacy name-based approximation; the installed caller still needs verification.
        if pz_lua_api::bind_core::shared_core().borrow().game_mode_name() == Some("LastStand") {
            g.multiplier_bias = 1.2;
        }
        if let Some(v) = &vars {
            s.update_from_lua(v);
        }
        // A world without settings of its own (the tutorial) starts the day
        // its options say too, not the one `GameTime` is made with.
        apply_start(&s, &mut g);
        g.multiplier_bias = match opt_int(&s, "Speed") {
            1 => 0.8,
            2 => 0.9,
            4 => 1.1,
            5 => 1.2,
            _ => 1.0,
        };
        // `VirtualZombieManager.maxRealZombies`: the `Zombies` switch is
        // overwritten with 1 straight after, the field's initial value.
    }

    /// `SandboxOptions.handleOldZombiesFile2()` (never on a server): after
    /// `handleOldZombiesFile1` folded an old `zombies.ini` into the options,
    /// the file is deleted and `map_sand.bin` rewritten
    /// (`saveCurrentGameBinFile`). Failures are logged, not fatal.
    fn handle_old_zombies_file2(&mut self, sb: &Rc<RefCell<pz_sandbox::SandboxOptions>>) {
        let file = self.file_in_save("zombies.ini");
        if !file.exists() {
            return;
        }
        println!("deleting {}", file.display());
        if let Err(e) = std::fs::remove_file(&file) {
            self.log_error(format!("SandboxOptions.handleOldZombiesFile2: {e}"));
            return;
        }
        let world_version = pz_classfile::Jar::open(self.jar())
            .ok()
            .and_then(|j| pz_sandbox::save_bin::world_version(&j).ok())
            .unwrap_or(WORLD_VERSION);
        let bytes = sb.borrow().save_bin(world_version, &self.preset);
        if let Err(e) = std::fs::write(self.file_in_save("map_sand.bin"), bytes) {
            self.log_error(format!("SandboxOptions.saveCurrentGameBinFile: {e}"));
        }
    }

    /// `ErosionGlobals.Boot(spriteManager)`: `new ErosionMain` (whose
    /// `start()` reads the config), then the season it set up goes to the
    /// climate with `OnInitSeasons` (`bind_climate::start_erosion_season`).
    fn boot_erosion(
        &mut self,
        lua: &mut LuaManager,
        sb: &Rc<RefCell<pz_sandbox::SandboxOptions>>,
        no_save: bool,
    ) {
        let tables = match pz_erosion::tables::ErosionTables::from_jar_path(self.jar()) {
            Ok(t) => t,
            Err(e) => return self.log_error(format!("ErosionGlobals.Boot: {e}")),
        };
        let (day, month, year) = {
            let gt = pz_lua_api::bind_climate::shared_game_time();
            let g = gt.borrow();
            (g.day, g.month, g.year)
        };
        let s = sb.borrow();
        let settings = pz_erosion::erosion_main::ErosionSettings {
            erosion_speed: s.erosion_speed(),
            erosion_days: opt_int(&s, "ErosionDays"),
            time_since_apo: s.time_since_apo(),
            temperature_modifier: s.temperature_modifier(),
            day_night_cycle: opt_int(&s, "DayNightCycle"),
            day,
            month,
            year,
            core_debug: pz_lua_api::bind_core::shared_core().borrow().debug,
            no_save,
            world_seed: self.world_gen_params.borrow().seed,
            save_config: Some(self.file_in_save("erosion.ini")),
            cache_config: Some(self.cache_dir.join("erosion.ini")),
            media_config: Some(self.game_dir.join("media/data/erosion.ini")),
            ..Default::default()
        };
        let temperature = s.temperature_modifier();
        drop(s);
        let Some(sprites) = self.sprites.clone() else {
            return;
        };
        let main = pz_erosion::erosion_main::ErosionMain::new(
            tables,
            settings,
            &mut sprites.borrow_mut(),
            None,
            None,
        );
        let c = &main.get_config().season;
        let cfg = pz_core::weather::season::SeasonConfig {
            lat: c.lat,
            temp_max: c.temp_max,
            temp_min: c.temp_min,
            temp_diff: c.temp_diff,
            season_lag: c.season_lag,
            noon: c.noon,
            seed_a: c.seed_a,
            seed_b: c.seed_b,
            seed_c: c.seed_c,
            rain: c.rain,
        };
        pz_lua_api::bind_climate::start_erosion_season(&mut lua.thread, &cfg, temperature);
        // `ErosionMain.instance`: `mainTimer` runs via `EveryTenMinutes`
        // (`bind_erosion::every_ten_minutes`) and chunk load/unload hooks run
        // in `IsoWorld::chunk_added` / `chunk_removed`.
        // TODO(port): per-square `load_grid_square` sprite mutation pass.
        let main = Rc::new(RefCell::new(main));
        let hooks = pz_lua_api::bind_erosion::ErosionLuaHooks {
            game_date: Some(Box::new(|| {
                let gt = pz_lua_api::bind_climate::shared_game_time();
                let g = gt.borrow();
                (g.day, g.month, g.year)
            })),
            ..Default::default()
        };
        pz_lua_api::bind_erosion::set_instance(Some((main.clone(), Rc::new(hooks))));
        self.erosion = Some(main);
    }

    /// `metaGrid.load()` (`map_meta.bin`), `map_zone.bin`, the meta cells
    /// and animal zones, then `processZones()`.
    fn load_meta_grid_files(&mut self) -> Result<(),String> {
        use pz_world::designation::DesignationIoError;
        use pz_world::meta_save::MetaCells;
        use pz_lua_api::bind_world::{try_with_world,try_with_world_read};
        // `SafeHouse.safehouseList` belongs to this world's metadata.
        pz_lua_api::bind_safehouse::install_safehouses(Vec::new());
        let has_grid=try_with_world_read(|world|Ok(world.meta_grid.is_some()))
            .map_err(|error|format!("metadata current world: {error:?}"))?;
        if !has_grid {return Ok(());}
        match std::fs::read(self.save_dir.join("map_meta.bin")) {
            Ok(data)=>{
                let mut reader=pz_kahlua::java_io::JavaReader::new(&data);
                let result=(|| -> Result<(),DesignationIoError> {
                    let cells=MetaCells::read(&mut reader)?;
                    try_with_world(|world| {
                        let grid=world.meta_grid.as_mut().ok_or(pz_entity::runtime_load::RuntimeHostError::InvalidHostState("metadata grid disappeared"))?;
                        grid.apply_meta_cells(&cells);
                        Ok(())
                    })?;
                    // No WORLD/grid guard crosses a real designation constructor,
                    // current-cell query, or future synchronization capability.
                    let phase=self.meta_world.load_prefix_to_designation(&mut reader,cells.world_version,&mut DefaultMetaEnv)?;
                    let mut retired=pz_entity::RetiredComponents::new();
                    let loaded=phase.load(&mut reader,&mut crate::designation::ActualDesignationHost,&mut retired);
                    pz_inventory::component_host::retire_components(retired);
                    loaded?;
                    self.meta_world.load_suffix_after_designation(&mut reader,NetRole::SinglePlayer)?;
                    Ok(())
                })();
                let notices=reader.take_notices();
                pz_inventory::component_host::emit_mod_data_notices(&notices)
                    .map_err(|error|format!("metadata StringUTF diagnostics host failure: {error:?}"))?;
                pz_lua_api::bind_safehouse::install_safehouses(
                    self.meta_world.safehouses.iter().map(|s| [s.x, s.y, s.w, s.h]).collect(),
                );
                pz_lua_api::bind_randomized_world::install_unique_rds_spawned(
                    &self.meta_world.unique_rds_spawned,
                );
                if let Some(stash) = self.meta_world.stash.clone() {
                    pz_lua_api::bind_stash::install_state(stash);
                }
                match result {
                    Ok(())=>{},
                    Err(DesignationIoError::Io(error))=>self.errors.push(format!("IsoMetaGrid.load: {error}")),
                    Err(DesignationIoError::Host(error))=>return Err(format!("IsoMetaGrid.load host failure: {error:?}")),
                }
            },
            Err(error) if error.kind()==std::io::ErrorKind::NotFound=>{},
            Err(error)=>self.errors.push(format!("IsoMetaGrid.load: {error}")),
        }
        let save_dir=&self.save_dir;
        let spawned_zones=&mut self.spawned_zones;
        let uuids=&mut self.uuids;
        let errors=&mut self.errors;
        try_with_world(|world| {
            let grid=world.meta_grid.as_mut().ok_or(pz_entity::runtime_load::RuntimeHostError::InvalidHostState("metadata grid disappeared before zones"))?;
            if let Err(error)=grid.load_zones_file(save_dir,spawned_zones,uuids) {errors.push(format!("IsoMetaGrid.loadZone: {error}"));}
            errors.extend(pz_lua_api::world_save::load_meta_grid_extras(grid,save_dir));
            grid.process_zones();
            Ok(())
        }).map_err(|error|format!("metadata zones host failure: {error:?}"))
    }

    /// `MapCollisionData.instance.init(metaGrid)` then
    /// `ZombiePopulationManager.instance.init(metaGrid)`.
    fn init_population(
        &mut self,
        sb: &Rc<RefCell<pz_sandbox::SandboxOptions>>,
        game_mode: &str,
        last_stand: bool,
        no_save: bool,
    ) {
        let s = sb.borrow();
        let mut gs = pz_world_popman::world::save_game_state(&self.save_dir);
        gs.game_mode = game_mode.to_string();
        gs.last_stand = last_stand;
        gs.no_save = no_save;
        gs.distribution = opt_int(&s, "Distribution");
        gs.zombies = opt_int(&s, "Zombies");
        gs.zombies_disabled = gs.zombies == 6;
        let config = s.zombie_config();
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u32);
        let native = pz_popman::native::Native::new(seed);
        let outfits = &self.outfit_names;
        let origins = pz_lua_api::bind_world::lua_world::take_spawn_origins();
        self.population = look_at_world(|w| {
            w.meta_grid.as_ref().map(|m| {
                pz_world_popman::WorldPopulation::init_with_spawn_origins(
                    native, m, &gs, &config, outfits, &origins,
                )
            })
        });
        // Tests follow the population frame by frame.
        if let Some(p) = self.population.as_mut().filter(|_| !cfg!(test)) {
            p.run_in_thread();
            p.manager.creation_time = Some(ZOMBIE_CREATION_TIME);
        }
    }

    /// `new WorldGenChunk(seed)`, the biome map and the map's `WorldGen`
    /// zones (`IsoChunk.LoadBrandNew`'s world generation).
    /// `Basements.beforeLoadMetaGrid()`: the definitions `basements.lua`
    /// and the `Basement` zones registered on `OnLoadMapZones`. A world with
    /// `map_basements.bin` takes its placements and buildings from it;
    /// otherwise the definitions' `.pzby` headers are loaded, the
    /// placements calculated (seeded by the world-generation seed), their
    /// buildings created and the file written (unless saving is off). Either
    /// way the buildings then go to the lot headers and the meta grid.
    fn before_load_meta_grid(&mut self) {
        let mut b =
            pz_worldgen::basements::Basements::new(Rc::new(pz_fs::GameFs::new(&self.game_dir)));
        b.per_map = pz_lua_api::bind_basements::take_per_map();
        let file = self.file_in_save(pz_worldgen::basements::SAVEFILE_NAME);
        let loaded = match b.load_savefile(&file) {
            Ok(l) => l,
            Err(e) => {
                // `ExceptionLogger.logException`; the world recomputes.
                self.log_error(format!("Basements.loadSavefile: {e}"));
                b.placements.clear();
                b.buildings.clear();
                false
            }
        };
        // Read before `rand` borrows the world; only the not-loaded branch
        // writes the file.
        let world_version = (!loaded).then(|| {
            pz_classfile::Jar::open(self.jar())
                .ok()
                .and_then(|j| pz_sandbox::save_bin::world_version(&j).ok())
                .unwrap_or(WORLD_VERSION)
        });
        let rand = &mut self.rand;
        if loaded {
            with_world(|w| {
                if let Some(meta) = w.meta_grid.as_mut() {
                    b.meta_buildings = b.add_building_defs_to_meta_grid(meta, rand);
                }
            });
        } else {
            b.load_headers(rand);
            let seed = self.world_gen_params.borrow().seed();
            let no_save = pz_lua_api::bind_core::shared_core().borrow().is_no_save();
            let mut write_err = None;
            with_world(|w| {
                if let Some(meta) = w.meta_grid.as_mut() {
                    b.calculate_placements(meta, seed);
                    b.create_building_defs(meta);
                    // `writeSavefile()`.
                    if !no_save {
                        write_err = b.write_savefile(&file, world_version.unwrap_or(WORLD_VERSION)).err();
                    }
                    b.meta_buildings = b.add_building_defs_to_meta_grid(meta, rand);
                }
            });
            if let Some(e) = write_err {
                self.log_error(format!("Basements.writeSavefile: {e}"));
            }
        }
        for e in std::mem::take(&mut b.errors) {
            self.log_error(format!("Basements: {e}"));
        }
        self.basements = Some(b);
    }

    fn load_world_gen(
        &mut self,
        lua: &LuaManager,
        sb: &Rc<RefCell<pz_sandbox::SandboxOptions>>,
        game_map: &str,
    ) -> Option<pz_worldgen::WorldGenHook> {
        let jar = match pz_classfile::Jar::open(self.jar()) {
            Ok(j) => j,
            Err(e) => {
                self.log_error(format!("world generation: {e}"));
                return None;
            }
        };
        // TODO(port): mod lot directories (the world generator reads the
        // installed game's files).
        let _ = lua;
        let fs = Rc::new(pz_fs::GameFs::new(&self.game_dir));
        let maps: Vec<&str> = game_map.split(';').collect();
        let Some(bounds) = look_at_world(|w| {
            w.meta_grid
                .as_ref()
                .map(|g| (g.min_x, g.min_y, g.max_x, g.max_y))
        }) else {
            return None;
        };
        let s = sb.borrow();
        let lookup = |k: &str| {
            s.option_by_name(k)
                .and_then(|o| o.config.get_value_as_string().parse::<f64>().ok())
        };
        let seed = self.world_gen_params.borrow().seed_string.clone();
        let r = pz_worldgen::load(&pz_worldgen::WorldGenSetup {
            fs,
            jar: &jar,
            seed: &seed,
            maps: &maps,
            cell_bounds: bounds,
            sandbox: &lookup,
        });
        match r {
            Ok(g) => Some(pz_worldgen::WorldGenHook::new(g)),
            Err(e) => {
                drop(s);
                self.log_error(format!("world generation: {e}"));
                None
            }
        }
    }

    /// `IsoCell.LoadPlayer(savedWorldVersion)` in a local game:
    /// `importPlayersFromVehiclesDB`, then `PlayerDB.loadLocalPlayer(1)`.
    /// That makes a `new IsoPlayer(cell)` the instance and player 0 when
    /// there is none, then `loadPlayer` decodes the row into it with
    /// `IsoPlayer.load(bytes, worldVersion)` over the save's item registry
    /// (inventory, worn and hand items, body damage, stats, XP, nutrition,
    /// ...); a dead player gets 0 overall body health and health. On
    /// success player 0's chunk map moves to the player's chunk. A missing
    /// row or a failed decode is logged and the load goes on (the original
    /// ignores `LoadPlayer`'s result), leaving the player as far as it got.
    fn load_player(&mut self, save_dir: &str) -> Result<(), String> {
        let db = self.player_db.as_mut().ok_or("PlayerDB")?;
        let data = match player_db::load_local_player_1(db, &mut self.vehicles, save_dir) {
            LocalPlayerLoad::Db(d) => d,
            // TODO(port): pre-database saves (`map_p.bin`).
            LocalPlayerLoad::MapPBin(p) => {
                return Err(format!("{p}: map_p.bin saves are not supported"))
            }
        };
        let sm = pz_lua_api::bind_registry::shared_script_manager();
        let chars = pz_lua_api::bind_characters::shared_characters();
        let chr = match pz_lua_api::bind_players::player_instance() {
            Some(p) => p,
            None => {
                let chr = Rc::new(RefCell::new(
                    self.new_iso_player(&sm, &mut chars.borrow_mut())?,
                ));
                pz_lua_api::bind_players::set_player_instance(Some(chr.clone()));
                pz_lua_api::bind_players::set_player(0, Some(chr.clone()));
                chr
            }
        };
        let Some(data) = data else {
            self.log_error("PlayerDB.loadLocalPlayer(1): no player");
            return Ok(());
        };
        let ctx = DefaultSimContext;
        let loaded = {
            let Some(tables) = self.save_tables.as_ref() else {
                return Err("SaveTables".into());
            };
            // Actual receiver entry requires the production factory/assets environment.
            // AllItems is an archive fixture and would falsely turn every record into null.
            let items: &dyn pz_inventory::env::ItemEnv = self.items.as_ref()
                .ok_or("pz.host.Unsupported: actual player item factory environment")?;
            let env = SaveEnv { items, tables };
            let mut on_fire = false;
            let mut r = pz_inventory::io::Reader::new(&data.bytes);
            let res = pz_characters::character::save::load_player_ref(
                &chr,
                &sm,
                &chars,
                &ctx,
                &env,
                &mut r,
                data.world_version,
                &mut |_| on_fire = true,
            );
            if res.is_ok() && data.is_dead {
                let mut c = chr.borrow_mut();
                c.body_damage.overall_body_health = 0.0;
                c.set_health(&ctx, 0.0);
            }
            // `player.sqlId = sqlId` (kept by the world: `GameCharacter`
            // has no field for it).
            if res.is_ok() {
                self.player_sql_ids[0] = data.sql_id;
            }
            if on_fire {
                // TODO(port): `SetOnFire()` (`pz_world::fire::character::set_on_fire`
                // needs the world's `IsoFireManager`).
                self.log_error("IsoPlayer.load: the player is on fire (SetOnFire is not ported)");
            }
            res.map(|()| r.pos)
        };
        match loaded {
            Ok(consumed) => {
                let c = chr.borrow();
                let inv = c.items.inventory_items().len();
                let worn = c.items.worn_items.as_ref().map_or(0, |w| w.size());
                println!(
                    "IsoPlayer.load: {consumed} of {} bytes (world version {}), {inv} inventory items, {worn} worn, hours survived {}, health {}",
                    data.bytes.len(),
                    data.world_version,
                    c.hours_survived,
                    c.body_damage.overall_body_health()
                );
            }
            Err(e) => {
                if e.is_host_fault() { return Err(format!("PlayerDB.loadPlayer host failure: {e}")); }
                self.log_error(format!("PlayerDB.loadPlayer: IsoPlayer.load: {e:?}"));
                return Ok(());
            }
        }
        let (x, y) = {
            let c = chr.borrow();
            (c.vars.x, c.vars.y)
        };
        let (wx, wy) = player_db::local_player_chunk_map_pos(x, y, (0, 0));
        if let Some(s) = self.streamer.as_mut() {
            let m = s.chunk_map_mut(0);
            m.world_x = wx;
            m.world_y = wy;
        }
        Ok(())
    }

    /// `ReanimatedPlayers.loadReanimatedPlayers()`: reads `reanimated.bin`
    /// (skipped when `no_save` or missing) into [`Self::reanimated_players`],
    /// enters each loaded zombie's default state, and moves any whose chunk is
    /// already in the cell into [`Self::zombies`].
    pub(crate) fn load_reanimated_players(&mut self, no_save: bool) {
        self.reanimated_players.clear();
        if no_save {
            return;
        }
        let path = self.file_in_save("reanimated.bin");
        if !path.is_file() {
            return;
        }
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) => {
                self.log_error(format!("ReanimatedPlayers.loadReanimatedPlayers: {e}"));
                return;
            }
        };
        let (Some(tables), Some(items)) = (self.save_tables.as_ref(), self.items.as_ref()) else {
            self.log_error("ReanimatedPlayers.loadReanimatedPlayers: missing save_tables or items");
            return;
        };
        let sm = pz_lua_api::bind_registry::shared_script_manager();
        let chars_ref = pz_lua_api::bind_characters::shared_characters();
        let ctx = DefaultSimContext;
        let env = SaveEnv { items, tables };
        let mut tracked: pz_characters::CharacterList<pz_lua_api::bind_characters::LuaItem> = Vec::new();
        let mut next_id = self.next_object_id;
        let mut err_msg: Option<String> = None;
        {
            let mut chars = chars_ref.borrow_mut();
            let res = pz_characters::character::save::load_reanimated_players(
                &sm,
                &mut chars,
                &ctx,
                &env,
                &bytes,
                &mut |chars| {
                    let mut create = || Ok(Rc::new(RefCell::new(chars.create_survivor(&sm)?)));
                    let mut z = pz_characters::character::GameCharacter::new_zombie(
                        &sm,
                        &ctx,
                        pz_characters::character::zombie::ZombieSpawn {
                            descriptor: None,
                            create_survivor: &mut create,
                        },
                    )?;
                    next_id += 1;
                    z.id = next_id;
                    Ok(z)
                },
                &mut |z| {
                    z.vars.on_fire = true;
                },
                &mut tracked,
            );
            if let Err(e) = res {
                err_msg = Some(format!("ReanimatedPlayers.loadReanimatedPlayers: {e}"));
            }
            let mut world = pz_characters::character::state::NullWorld;
            let mut cx = pz_characters::character::state::StateCx::new(&sm, &chars, &ctx, &mut world);
            for z in &mut tracked {
                z.set_default_state(&mut cx);
            }
        }
        self.next_object_id = next_id;
        self.reanimated_players = tracked;
        if let Some(e) = err_msg {
            self.log_error(e);
        }
        // Any reanimated player whose chunk is already resident enters the cell now.
        let loaded_chunks: Vec<(i32, i32)> = look_at_world(|w| {
            w.cell
                .as_ref()
                .map(|c| c.chunks.keys().copied().collect())
                .unwrap_or_default()
        });
        for (wx, wy) in loaded_chunks {
            self.add_reanimated_players_to_chunk(wx, wy);
        }
    }

    /// `new IsoPlayer(cell)` as far as the port models it: a player
    /// character with a `new SurvivorDesc()` and `initWornItems("Human")`.
    /// TODO(port): the rest of the constructor (sprite parts, the state
    /// machine and action context, the speak colour's draws).
    fn new_iso_player(
        &mut self,
        sm: &pz_scripts::ScriptManager,
        chars: &mut pz_characters::Characters,
    ) -> Result<LuaGameCharacter, String> {
        let mut chr = LuaGameCharacter::new(sm, CharacterKind::Player);
        self.next_object_id += 1;
        chr.id = self.next_object_id;
        chr.human_visual = Some(pz_world::save::visual::HumanVisual::new(
            pz_characters::character::items::blood_part::MAX,
        ));
        let desc =
            LuaSurvivorDesc::new(chars, sm).map_err(|e| format!("new SurvivorDesc(): {e:?}"))?;
        chr.descriptor = Some(Rc::new(RefCell::new(desc)));
        let group = chars
            .body_locations
            .get_group("Human")
            .map_err(|e| format!("initWornItems: {e:?}"))?;
        chr.init_worn_items(sm, group);
        Ok(chr)
    }

    /// `IsoPlayer.players[0] = player`, `IsoPlayer.setInstance(player)`.
    fn place_player(&mut self, chr: LuaGameCharacterRef) {
        // Share the world's moving-object identity allocation with real
        // zombies; model/state lookups must never alias another player.
        if chr.borrow().id == 0 {
            self.next_object_id += 1;
            chr.borrow_mut().id = self.next_object_id;
        }
        pz_lua_api::bind_players::set_player(0, Some(chr.clone()));
        pz_lua_api::bind_players::set_player_instance(Some(chr.clone()));
        pz_lua_api::bind_players::set_camera_character(Some(chr));
    }

    /// The new-game branch of `IsoWorld.init`: the spawn square (a free
    /// tile of its room), `new IsoPlayer(cell, luaDesc, x, y, z)`, traits
    /// and granted recipes, the spawn building explored, then
    /// `OnNewGame(player, square)`.
    fn create_new_player(
        &mut self,
        lua: &mut LuaManager,
        sm: &pz_scripts::ScriptManager,
    ) -> Result<(), String> {
        let (xa, ya, za) = self.world_xa;
        let sprites = self.sprites.clone();
        let sq = look_at_world(|w| {
            let cell = w.cell.as_ref()?;
            let sp = sprites.as_ref().map(|s| s.borrow());
            find_free_spawn_square(cell, w.meta_grid.as_ref(), sp.as_deref(), xa, ya, za)
        });
        let mut player = None;
        if let Some(desc) = self.lua_player_desc.clone() {
            let Some((x, y, z)) = sq else {
                return Err(format!(
                    "can't create player at x,y,z={xa},{ya},{za} because the square is null"
                ));
            };
            // TODO(port): `WorldSimulation.instance.create()`.
            // `new IsoPlayer(cell, desc, x, y, z)`: the simulation state, the
            // descriptor and its worn items on the "Human" group. TODO(port):
            // the rest of the IsoPlayer constructor (sprite, state machine,
            // inventory setup, chat element).
            let mut chr = LuaGameCharacter::new(sm, CharacterKind::Player);
            chr.human_visual = Some(pz_world::save::visual::HumanVisual::new(
                pz_characters::character::items::blood_part::MAX,
            ));
            let group = desc.borrow().worn_items.body_location_group().clone();
            chr.descriptor = Some(desc.clone());
            chr.init_worn_items(sm, group);
            chr.vars.x = x as f32 + 0.5;
            chr.vars.y = y as f32 + 0.5;
            chr.vars.z = z as f32;
            chr.vars.dir = pz_world::square::IsoDirections::SE;
            let chr = Rc::new(RefCell::new(chr));
            // `Dressup(desc)`: the player wears new copies of the clothes
            // the descriptor wears.
            pz_lua_api::character_dressup::dressup(&mut lua.thread, sm, &chr, &desc)
                .map_err(|e| format!("IsoPlayer.Dressup: {e}"))?;
            // `getHumanVisual().copyFrom(descriptor.getHumanVisual())`.
            pz_lua_api::character_dressup::copy_human_visual(&lua.thread, &chr, &desc)
                .map_err(|e| format!("IsoPlayer HumanVisual.copyFrom: {e}"))?;
            // `player.sqlId = 1`.
            self.player_sql_ids[0] = 1;
            self.place_player(chr.clone());
            player = Some(chr);
        }
        // `IsoPlayer.getInstance().applyTraits(..)`: without a player (no
        // descriptor from the menu) the original throws here.
        let Some(p) = pz_lua_api::bind_players::player_instance() else {
            return Err("java.lang.NullPointerException: IsoPlayer.getInstance() is null (no player descriptor)".into());
        };
        {
            let chars = pz_lua_api::bind_characters::shared_characters();
            let mut p_ref = p.borrow_mut();
            let r = p_ref.apply_traits(
                sm,
                &chars.borrow(),
                Some(&self.lua_traits),
                &DefaultSimContext,
            );
            if let Err(e) = r {
                self.log_error(format!("IsoPlayer.applyTraits: {e:?}"));
            }
            if let Err(e) = p_ref.apply_profession_recipes(sm) {
                self.log_error(format!("IsoPlayer.applyProfessionRecipes: {e:?}"));
            }
            p_ref.apply_character_traits_recipes(sm);
        }
        // `IsoWorld.init`: mark the spawn room/building (and any overlapping
        // basement) explored and notify
        // `ZombiePopulationManager.playerSpawnedAt`; pick poisonous flora.
        if let Some((x, y, z)) = sq {
            with_world(|w| {
                if let Some(meta) = w.meta_grid.as_mut() {
                    meta.mark_spawn_explored(x, y, z);
                    if let Some(pop) = self.population.as_mut() {
                        pop.manager.player_spawned_at(meta, x, y, z);
                    }
                }
            });
        }
        {
            let core = pz_lua_api::bind_core::shared_core();
            let mut c = core.borrow_mut();
            if c.get_poisonous_berry().is_none() {
                c.init_poisonous_berry();
            }
            if c.get_poisonous_mushroom().is_none() {
                c.init_poisonous_mushroom();
            }
        }
        let pv = player.as_ref().map(character_value).unwrap_or_default();
        let sv = sq
            .map(|(x, y, z)| pz_lua_api::bind_world::square_value(x, y, z))
            .unwrap_or_default();
        println!("triggerEvent OnNewGame");
        lua.trigger_event("OnNewGame", &[pv, sv]);
        Ok(())
    }
}

/// `IsoWorld.init` spawn-square selection: when `(xa, ya, za)` is occupied
/// (`!sq.isFree(false)`) and belongs to a room, pick a loaded free tile from
/// that room (`sq.getRoom().getFreeTile()`). Falls back to `(xa, ya, za)`.
fn find_free_spawn_square(
    cell: &IsoCell,
    meta: Option<&IsoMetaGrid>,
    sprites: Option<&IsoSpriteManager>,
    xa: i32,
    ya: i32,
    za: i32,
) -> Option<(i32, i32, i32)> {
    let sq = cell.get_grid_square(xa, ya, za)?;
    let sq = sq.borrow();
    let (Some(meta), Some(sprites)) = (meta, sprites) else {
        return Some((sq.x, sq.y, sq.z));
    };
    if pz_world_popman::is_free_ignoring_movers(&sq, sprites) {
        return Some((sq.x, sq.y, sq.z));
    }
    let Some(room) = sq.room_def(meta) else {
        return Some((sq.x, sq.y, sq.z));
    };
    let mut candidates = Vec::new();
    for rect in &room.rects {
        for y in rect.y..rect.y + rect.h {
            for x in rect.x..rect.x + rect.w {
                if let Some(other) = cell.get_grid_square(x, y, za) {
                    if let Ok(other) = other.try_borrow() {
                        if pz_world_popman::is_free_ignoring_movers(&other, sprites) {
                            candidates.push((other.x, other.y, other.z));
                        }
                    }
                }
            }
        }
    }
    if candidates.is_empty() {
        Some((sq.x, sq.y, sq.z))
    } else {
        let pick = pz_core::random::with_standard(|r| r.next(candidates.len() as i32))
            .rem_euclid(candidates.len() as i32) as usize;
        Some(candidates[pick])
    }
}

#[cfg(test)]
mod world_gen_params_tests {
    use super::*;

    #[test]
    fn worlds_reuse_menu_parameters_and_load_saved_seed_and_bounds_in_place() {
        let shared = pz_lua_api::bind_world_gen_params::shared_world_gen_params();
        struct Restore(
            pz_lua_api::bind_world_gen_params::WorldGenParamsRef,
            pz_worldgen::WorldGenParams,
        );
        impl Drop for Restore {
            fn drop(&mut self) {
                *self.0.borrow_mut() = self.1.clone();
            }
        }
        let _restore = Restore(shared.clone(), shared.borrow().clone());
        *shared.borrow_mut() = pz_worldgen::WorldGenParams::new("from menu");
        shared.borrow_mut().min_x_cell = -21;
        shared.borrow_mut().max_y_cell = 33;
        let temp = std::env::temp_dir().join(format!(
            "pz-worldgen-owner-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        std::fs::create_dir(&temp).unwrap();
        let mut world = IsoWorld::new(&temp, &temp, temp.clone());
        assert!(Rc::ptr_eq(&world.world_gen_params, &shared));
        world.load_world_gen_params();
        assert_eq!(shared.borrow().seed_string, "from menu");
        assert_eq!(shared.borrow().min_x_cell, -21);
        world.new_game_setup = Some(NewGameSetup {
            spawn: None,
            seed: "direct entry".into(),
        });
        world.load_world_gen_params();
        assert_eq!(shared.borrow().seed_string, "direct entry");
        assert_eq!(
            shared.borrow().seed,
            pz_worldgen::java::string_hash("direct entry")
        );
        assert_eq!(
            shared.borrow().min_x_cell,
            -21,
            "direct entry discarded menu bounds"
        );
        let mut saved = pz_worldgen::WorldGenParams::new("loaded world");
        saved.min_x_cell = -12;
        saved.max_y_cell = 24;
        saved.save_file(&temp, false).unwrap();
        world.load_world_gen_params();
        assert!(Rc::ptr_eq(&world.world_gen_params, &shared));
        assert_eq!(
            *shared.borrow(),
            saved,
            "loaded seed/bounds did not reach the menu owner"
        );
        drop(world);
        let next = IsoWorld::new(&temp, &temp, temp.clone());
        assert!(Rc::ptr_eq(&next.world_gen_params, &shared));
        assert_eq!(
            *next.world_gen_params.borrow(),
            saved,
            "new world reset the static parameters"
        );
        std::fs::remove_dir_all(temp).unwrap();
    }

    #[test]
    fn find_free_spawn_square_relocates_from_blocked_tile_inside_room() {
        let sprites = IsoSpriteManager::new(pz_world::sprite::test_tables());
        let solid = sprites.tables.flag.solid;
        let solidfloor = sprites.tables.flag.solidfloor;
        let mut cell = IsoCell::default();
        let mut chunk = pz_world::IsoChunk::new(0, 0);
        let mut blocked = pz_world::IsoGridSquare::new(2, 2, 0);
        blocked.room_id = 42;
        blocked.properties.set_flag(solidfloor);
        blocked.properties.set_flag(solid);
        chunk.set_square(2, 2, 0, Some(blocked.into()));
        let mut free_sq = pz_world::IsoGridSquare::new(3, 2, 0);
        free_sq.room_id = 42;
        free_sq.properties.set_flag(solidfloor);
        chunk.set_square(3, 2, 0, Some(free_sq.into()));
        cell.chunks.insert((0, 0), chunk);

        let mut meta = IsoMetaGrid::blank(0, 0, 0, 0);
        meta.create_cell(0, 0);
        let mut room = pz_world::defs::RoomDef::new(42, "bedroom".into());
        room.rects.push(pz_world::defs::RoomRect {
            x: 2,
            y: 2,
            w: 2,
            h: 1,
        });
        room.x = 2;
        room.y = 2;
        room.x2 = 4;
        room.y2 = 3;
        let room_idx = pz_world::defs::RoomIdx(meta.room_defs.len() as u32);
        meta.room_defs.push(room);
        meta.get_cell_data_mut(0, 0).unwrap().rooms.insert(42, room_idx);
        meta.add_room_to_cell(0, 0, room_idx);

        assert_eq!(
            find_free_spawn_square(&cell, Some(&meta), Some(&sprites), 2, 2, 0),
            Some((3, 2, 0))
        );
    }
}

#[cfg(test)]
mod stream_retirement_tests;
