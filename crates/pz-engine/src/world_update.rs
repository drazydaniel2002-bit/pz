//! `IsoWorld.update` (`updateInternal`, `updateWorld`, `updateThread`),
//! `IsoCell.update` and the world systems `IngameState.update` steps: the
//! chunk maps' `ProcessChunkPos`, `ZombiePopulationManager.updateMain`,
//! `WorldSoundManager.update`, `IsoFireManager.Update` and the
//! pathfinder's main-thread pass.
//!
//! The characters live in two places: the local players in
//! `pz_lua_api::bind_players` (`IsoPlayer.players`, shared with Lua) and
//! the real zombies in [`IsoWorld::zombies`] (`IsoCell.getZombieList()`).
//! The cell is `pz_lua_api::bind_world`'s; nothing here calls into Lua
//! while it is borrowed.

use crate::iso_world::{IsoWorld, StandardRand};
use crate::sim::FrameSim;
use crate::world_models::WorldModels;
use pz_lua_api::bind_zombie::NoiseKind;
use pz_characters::character::state::{StateCx, StateWorld};
use pz_characters::character::zombie::population::RealZombies;
use pz_characters::character::SimEvent;
use pz_characters::survivor::SurvivorDescRef;
use pz_inventory::floor_drop::{HostResult, RuntimeHostError};
use pz_kahlua::Value;
use pz_lua_api::bind_character_sim::{character_value, LuaGameCharacter, LuaGameCharacterRef};
use pz_lua_api::bind_characters::{shared_characters, LuaItem};
use pz_lua_api::bind_world::with_world;
use pz_lua_api::live_animals::{self, view::AnimalView, LiveAnimals};
use pz_lua_api::LuaManager;
use pz_world::isoregion::IsoRegions;
use pz_world::streamer::{PlayerPos, Serve, StreamEvent};
use pz_world::{GameRand, IsoCell, IsoMetaGrid, IsoSpriteManager};
use pz_world_popman::{PopulationFrame, WorldPopulation, WorldPopulationHost};
use pz_world_states::{StatesEngine, StatesRuntime, StatesWorldAdapter, ThumpSettings};
use std::cell::RefCell;
use std::rc::Rc;

/// `threadLoop` iterations of the `WorldStreamer` thread per game frame
/// (the original's thread runs beside the game loop; one chunk and one
/// queued save per iteration).
pub const STREAMER_JOBS_PER_FRAME: usize = 4;

/// And how long they may take of it, while the map only has to follow a
/// player. (By the count alone in the tests, that must come out the same
/// each time.)
pub(crate) const STREAMER_TIME_PER_FRAME: Option<std::time::Duration> =
    if cfg!(test) { None } else { Some(std::time::Duration::from_millis(3)) };

/// The least time between two savings of the world's other files while
/// chunks are written: the time and the players, and the rooms and zones of
/// the whole map, that take long enough to show as a jerk. The original saves
/// them all each time it runs out of chunks to write, and on the move that is
/// several times a second. Leaving the game saves them all anyway.
const HOT_SAVE_EVERY: std::time::Duration = std::time::Duration::from_secs(5);
const HOT_SAVE_MAP_EVERY: std::time::Duration = std::time::Duration::from_secs(30);

/// `IsoPlayer.MAX`.
const MAX_PLAYERS: usize = 4;

#[cfg(test)]
mod animation_bridge_tests {
    use super::*;
    use pz_characters::character::state::StateWorld;
    use pz_fs::GameFs;
    use std::path::Path;

    #[test]
    fn states_world_reaches_the_drawn_rig_and_consumes_actual_root_motion() {
        let ident = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let mut sd = pz_model::SkinningData {
            bind_pose: vec![ident; 2],
            inverse_bind_pose: vec![ident; 2],
            bone_offset: vec![ident; 2],
            skeleton_hierarchy: vec![-1, 0],
            ..Default::default()
        };
        sd.bone_indices.insert("Root".into(), 0);
        sd.bone_indices.insert("Bip01".into(), 1);
        let mut keys = Vec::new();
        for bone in 0..2 {
            for time in [0.0, 1.0] {
                keys.push(pz_model::Keyframe {
                    bone,
                    bone_name: String::new(),
                    time,
                    position: if bone == 1 {
                        [2.0 * time, 0.0, 0.5 * time]
                    } else {
                        [0.0; 3]
                    },
                    rotation: pz_model::Quat {
                        x: 0.0,
                        y: 0.0,
                        z: 0.0,
                        w: 1.0,
                    },
                    scale: [1.0; 3],
                });
            }
        }
        sd.animation_clips.insert(
            "synthetic".into(),
            pz_model::AnimationClip {
                name: "synthetic".into(),
                duration: 1.0,
                keep_last_frame: true,
                is_ragdoll: false,
                keyframes: keys,
            },
        );
        let mut player = pz_anim::AnimationPlayer::new(Rc::new(sd));
        let xml = pz_anim::xml::parse(
            "<animNode><m_Name>IdleSynthetic</m_Name><m_AnimName>synthetic</m_AnimName>\
             <m_Looped>true</m_Looped><m_BlendTime>0</m_BlendTime>\
             <m_DeferredBoneName>Bip01</m_DeferredBoneName><m_useDeferredMovement>true</m_useDeferredMovement>\
             <m_Events><m_EventName>ThumpFrame</m_EventName><m_TimePc>0.5</m_TimePc></m_Events></animNode>",
        ).unwrap();
        let mut state = pz_anim::AnimState::new("idle");
        state.add_node(pz_anim::AnimNode::from_element(&xml));
        let mut set = pz_anim::AnimationSet::default();
        set.add_state(state);
        let mut animator = pz_anim::AdvancedAnimator::new();
        animator.set_anim_set(Some(Rc::new(set)));
        let mut vars = pz_anim::MapVariableSource::new();
        animator.set_state(&mut player, &mut vars, "idle", &[]);
        animator.animate(&mut player, &mut vars, 0.25);
        let raw = player.deferred_movement(false);
        assert!(raw.length_squared() > 0.0);
        let expected_angle = player.rendered_angle();
        let mut models = WorldModels::new(
            Path::new("unused-synthetic-root"),
            Rc::new(RefCell::new(GameFs::new("unused-synthetic-root"))),
            Rc::new(RefCell::new(pz_render::TextureManager::new())),
        );
        models.insert_test_animation(7, player, animator);
        let mut cell = IsoCell::default();
        let meta = IsoMetaGrid::empty();
        let mut sprites = IsoSpriteManager::new(pz_world::sprite::test_tables());
        let mut runtime = StatesRuntime::default();
        {
            let mut engine = EngineStates {
                geometry: None,
                sim: None,
                closing_windows: Vec::new(),
                rand: StandardRand,
                movers: Vec::new(),
                models: LentModels::lend(Some(&mut models)),
                animation_time_delta: 0.5,
                floor_world: None,
                bullet: None,
                player_firearms: Vec::new(),
                animals: live_animals::current(),
            };
            let mut world = StatesWorldAdapter::new(
                &mut cell,
                &meta,
                &mut sprites,
                ThumpSettings::default(),
                &mut runtime,
                &mut engine,
            );
            assert!(StateWorld::<LuaItem>::animation_player_ready(&world, 7));
            assert!(!StateWorld::<LuaItem>::animation_player_ready(&world, 8));
            assert_eq!(
                StateWorld::<LuaItem>::rendered_angle(&world, 7),
                Some(expected_angle)
            );
            assert_eq!(StateWorld::<LuaItem>::rendered_angle(&world, 8), None);
            assert!(StateWorld::<LuaItem>::contains_any_idle_nodes(&world, 7));
            assert_eq!(StateWorld::<LuaItem>::thumps_this_frame(&mut world, 7), 1);
            assert_eq!(
                StateWorld::<LuaItem>::deferred_movement(&world, 7),
                (raw.x, raw.y)
            );
            let stopped = pz_anim::DeferredMovementInput {
                animation_updating_this_frame: false,
                ..Default::default()
            };
            assert_eq!(
                StateWorld::<LuaItem>::deferred_movement_step(&mut world, 7, &stopped),
                None
            );
            assert_eq!(
                StateWorld::<LuaItem>::deferred_movement(&world, 7),
                (raw.x, raw.y)
            );
            assert_eq!(
                StateWorld::<LuaItem>::deferred_movement_step(&mut world, 7, &Default::default()),
                Some((raw.x, raw.y))
            );
            StateWorld::<LuaItem>::turn_alerted_enter(&mut world, 7, 0.75);
        }
        let (player, animator) = models.animation_mut(7).unwrap();
        assert_eq!(player.target_angle(), 0.75);
        animator.animate(player, &mut vars, 0.25);
        // The preceding state-world step reset the actual accumulator:
        // the new quarter-second contains one step rather than two.
        let next = player.deferred_movement(false);
        assert!((next.length_squared() - raw.length_squared()).abs() < 1.0e-6);
    }
}

/// Snapshot of a local player's position and aiming reticle captured before
/// a state-world call borrows the player mutably.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PlayerFirearmSnapshot {
    pub(crate) id: i32,
    pub(crate) pos: [f32; 3],
    pub(crate) reticle_iso: (f32, f32),
    /// The seat it shoots from.
    pub(crate) vehicle: Option<pz_characters::character::firearm::VehicleAim>,
}

impl PlayerFirearmSnapshot {
    pub(crate) fn from_character(
        c: &LuaGameCharacter,
        input: &dyn pz_characters::character::player::PlayerInput,
        sim: &FrameSim,
    ) -> Self {
        let p_idx = c.player.player_index;
        let rx = c.aiming_reticle_x(input);
        let ry = c.aiming_reticle_y(input);
        Self {
            id: c.id,
            pos: [c.vars.x, c.vars.y, c.vars.z],
            reticle_iso: input.screen_to_iso(p_idx, rx, ry, c.vars.z),
            vehicle: crate::world_vehicles::aim_of(c, sim),
        }
    }
}

/// The engine's side of the character states: the game's `Rand`, the
/// squares' moving objects outside the zombie list and the squares'
/// visibility from the renderer's lighting. The rest of
/// `StatesEngine` (other characters by id, corpses, sounds, the path
/// host) keeps its defaults: TODO(port): those owners.
/// The animation players the states read and steer, while their owner is not
/// updating them itself.
pub(crate) enum LentModels<'a> {
    None,
    Lent(RefCell<&'a mut WorldModels>),
    /// The owner updates a character and lets the states have the players in
    /// between: while it is at it there are none.
    Shared(&'a RefCell<WorldModels>),
}

impl<'a> LentModels<'a> {
    pub(crate) fn lend(models: Option<&'a mut WorldModels>) -> Self {
        models.map_or(LentModels::None, |m| LentModels::Lent(RefCell::new(m)))
    }

    /// The same loan for a shorter time (the `RefCell` keeps the compiler
    /// from doing it by itself).
    fn shorten<'b>(self) -> LentModels<'b>
    where
        'a: 'b,
    {
        match self {
            LentModels::None => LentModels::None,
            LentModels::Lent(m) => LentModels::Lent(RefCell::new(m.into_inner())),
            LentModels::Shared(m) => LentModels::Shared(m),
        }
    }

    fn with<R>(&self, f: impl FnOnce(&mut WorldModels) -> Option<R>) -> Option<R> {
        match self {
            LentModels::None => None,
            LentModels::Lent(m) => f(&mut m.borrow_mut()),
            LentModels::Shared(m) => f(&mut *m.try_borrow_mut().ok()?),
        }
    }
}

pub(crate) struct EngineStates<'a> {
    pub(crate) geometry: Option<&'a pz_lua_api::bind_world::GeometryChanges>,
    pub(crate) sim: Option<&'a FrameSim>,
    pub(crate) closing_windows: Vec<pz_world_states::ClosingWindow>,
    pub(crate) rand: StandardRand,
    /// The squares the local players stand on (`getCurrentSquare()`),
    /// taken before the frame lends any of them out. TODO(port): animals.
    pub(crate) movers: Vec<(i32, i32, i32)>,
    /// The same animation players that the world draws, lent for this
    /// states-world call. Interior borrowing permits a non-consuming
    /// root-motion query through StateWorld's immutable query method.
    pub(crate) models: LentModels<'a>,
    pub(crate) animation_time_delta: f32,
    pub(crate) floor_world: Option<Rc<RefCell<crate::floor_world::LiveFloorWorld>>>,
    pub(crate) bullet: Option<crate::world_vehicles::SharedBullet>,
    /// Pre-borrow position & aiming reticle snapshots for local players so
    /// `muzzle_attachment` and `aim_reticle_iso` work while the shooter is
    /// mutably borrowed during `advance_player_update` / `update_player_after_actions`.
    pub(crate) player_firearms: Vec<PlayerFirearmSnapshot>,
    /// The live animals of the loaded world.
    pub(crate) animals: Option<Rc<LiveAnimals>>,
}

impl EngineStates<'_> {
    /// For the end of the phase, when nothing of the world is borrowed.
    fn raise(&self, event: SimEvent) {
        if let Some(sim) = self.sim {
            pz_characters::character::SimContext::event(sim, event);
        }
    }
}

impl StatesEngine for EngineStates<'_> {
    fn door_sprite_effects_enabled(&self) -> bool {
        pz_lua_api::bind_core::shared_core().borrow().get_option_do_door_sprite_effects()
    }

    fn geometry_changed(&mut self, cell: &IsoCell, meta: &pz_world::IsoMetaGrid,
        sprites: &IsoSpriteManager, pos: (i32, i32, i32)) {
        if let Some(geometry) = self.geometry {
            geometry.notify(cell, meta, sprites, pos);
        }
    }

    fn player_input(&self) -> Option<&dyn pz_characters::character::player::PlayerInput> {
        self.sim.map(|sim| sim.player_input() as &dyn pz_characters::character::player::PlayerInput)
    }

    fn zombie_triggers_house_alarm(&self) -> bool {
        pz_lua_api::bind_sandbox::current_bool("ZombieLore.TriggerHouseAlarm").unwrap_or(false)
    }

    fn vehicle_box(&self, script_name: &str) -> Option<pz_world_states::VehicleBox> {
        let sm = pz_lua_api::bind_registry::shared_script_manager();
        let script = sm.get::<pz_scripts::objects::vehicles::VehicleScript>(
            pz_scripts::ScriptType::Vehicle,
            script_name,
        )?;
        let s = script.borrow();
        let e = s.extents();
        let com = s.center_of_mass_offset();
        Some(pz_world_states::VehicleBox {
            extents: [e.x, e.y, e.z],
            center_of_mass_offset: [com.x, com.y, com.z],
        })
    }

    fn add_world_sound(&mut self, request: pz_world_states::WorldSoundRequest) {
        if let Some(sim) = self.sim {
            pz_characters::character::SimContext::event(sim, SimEvent::InteractionNoise(request));
        }
    }

    fn play_world_sound(&mut self, name: &str, square: (i32, i32, i32)) {
        if let Some(sim) = self.sim {
            pz_characters::character::SimContext::event(sim, SimEvent::PositionedSound { name: name.into(), square });
        }
    }

    fn animal_host<'a>(
        &'a mut self,
        chr: i32,
        around: pz_world_states::AnimalSurroundings<'a>,
    ) -> Option<pz_characters::character::animal::AnimalHost<'a>> {
        use pz_characters::character::animal::{AnimalHost, AnimalWorldRef};
        let live = self.animals.as_deref()?;
        let at = around.actor.as_ref().filter(|a| a.id == chr).and_then(|a| a.current_square);
        Some(AnimalHost { defs: &live.defs, world: AnimalWorldRef::Made(Box::new(AnimalView::new(live, around, chr, at))) })
    }

    fn animal_left_map(&mut self, chr: i32) -> bool {
        self.animals.as_deref().is_some_and(|l| l.walks_off(chr))
    }

    fn animal_thump_strength(&self, chr: i32) -> i32 {
        self.animals.as_deref().map_or(1, |l| l.thump_strength(chr))
    }

    fn cell_animals(&self) -> Vec<i32> {
        self.animals.as_deref().map(|l| l.lent_ids()).unwrap_or_default()
    }

    fn animal_hit_player(&mut self, player: i32, attack: pz_characters::character::animal::hurt::AnimalAttack) {
        if let Some(l) = &self.animals {
            l.attacks.borrow_mut().push((player, attack));
        }
    }

    fn vehicle_driver(&self, vehicle: i16) -> Option<i32> {
        crate::world_vehicles::contact::driver_of(vehicle)
    }

    fn vehicle_animals(&self, vehicle: i16) -> Vec<i32> {
        self.animals.as_deref().map(|l| l.in_vehicle(vehicle)).unwrap_or_default()
    }

    fn do_room_alarm(&mut self, room: i64, _building: pz_world::BuildingIdx) {
        if let Some(sim) = self.sim {
            pz_characters::character::SimContext::event(sim, SimEvent::RoomAlarm(room));
        }
    }

    fn play_sound(&mut self, chr: i32, name: &str, _object: Option<pz_pathfind::mover::ObjectRef>) {
        self.raise(SimEvent::CharacterSound { chr, name: name.into() });
    }

    fn object_removed(&mut self, square: (i32, i32, i32), object: &pz_world::IsoObjectRef, destroyed: bool) {
        self.raise(SimEvent::ObjectRemoved { square, object: object.clone(), destroyed });
    }

    fn force_awake(&mut self, building: pz_world::BuildingIdx) {
        self.raise(SimEvent::ForceAwake(building));
    }

    fn weapon_hit_thumpable(&mut self, chr: i32, o: pz_pathfind::mover::ObjectRef) {
        self.raise(SimEvent::WeaponHitThumpable { chr, square: (o.x, o.y, o.z), object: o.id });
    }

    fn fence_collapsed(&mut self, f: pz_pathfind::mover::ObjectRef, trip: &[i32], crush: &[i32]) {
        if !trip.is_empty() || !crush.is_empty() {
            self.raise(SimEvent::FenceCollapsed { fence: (f.x, f.y, f.z), trip: trip.to_vec(), crush: crush.to_vec() });
        }
    }

    fn has_farming_plant(&self, (x, y, z): (i32, i32, i32)) -> bool {
        global_object_at("farming", x, y, z).is_some()
    }

    fn destroy_farming_plant(&mut self, square: (i32, i32, i32)) {
        self.raise(SimEvent::GlobalObjectCall { system: "farming", method: "destroyThis", square });
    }

    fn has_lit_campfire(&self, square: (i32, i32, i32)) -> bool {
        lit_campfire_at(square)
    }

    fn square_light(&self, sq: (i32, i32, i32), player: i32) -> (f32, f32) {
        let l = pz_lua_api::bind_world::square_queries::square_lighting(player, sq.0, sq.1, sq.2);
        (l.mean, l.light_level)
    }

    fn ambient_for_player(&self, player: i32) -> f32 {
        pz_world_render::lighting::ambient_for_player(player)
    }

    fn game_speed(&self) -> i32 {
        current_game_speed()
    }

    fn put_out_campfire(&mut self, square: (i32, i32, i32)) {
        self.raise(SimEvent::GlobalObjectCall { system: "campfire", method: "putOut", square });
    }

    fn is_ghost(&self, chr: i32) -> bool {
        let Some(sim) = self.sim else { return false };
        local_players()
            .iter()
            .flatten()
            .any(|p| p.try_borrow().is_ok_and(|p| p.id == chr && p.is_ghost_mode(sim)))
    }

    fn add_world_item(
        &mut self,
        cell: &mut IsoCell,
        meta: &IsoMetaGrid,
        sprites: &mut IsoSpriteManager,
        sq: (i32, i32, i32),
        item: &str,
        x: f32,
        y: f32,
        key_id: Option<i32>,
    ) {
        let Ok(Some(item)) = pz_lua_api::bind_items::try_create_item(item, 1.0) else { return };
        if let Some(key) = key_id {
            if let Ok(mut item) = item.try_borrow_mut() {
                item.key_id = key;
            }
        }
        if let Err(e) = self.add_world_inventory_item(cell, meta, sprites, sq, &item, x, y, 0.0) {
            self.raise(SimEvent::Error(format!("AddWorldInventoryItem: {e:?}")));
        }
    }

    fn vehicle_thump_info(&self, vehicle: i16, _chr: i32) -> Option<pz_characters::character::state::ThumpInfo> {
        crate::world_vehicles::thump_info(vehicle)
    }

    fn vehicle_thump(&mut self, vehicle: i16, chr: &pz_world_states::Thumper) {
        crate::world_vehicles::thump(vehicle, (chr.x, chr.y), &mut self.rand);
    }

    fn vehicle_aim(&self, chr: i32) -> Option<pz_characters::character::firearm::VehicleAim> {
        self.player_firearms.iter().find(|p| p.id == chr)?.vehicle
    }

    fn on_window_toggled(&mut self, actor: i32, window: &pz_world::IsoObjectRef) {
        if let Some(sim) = self.sim {
            pz_characters::character::SimContext::event(sim, SimEvent::WindowToggled { actor, window: window.clone() });
        }
    }

    fn closing_windows(&self) -> &[pz_world_states::ClosingWindow] { &self.closing_windows }

    fn broken_fences(&self) -> Option<Rc<RefCell<pz_world_states::BrokenFences>>> {
        Some(pz_lua_api::bind_broken_fences::shared_broken_fences())
    }

    fn is_breakable_fence(&self, sprite_name: &str) -> bool {
        pz_lua_api::bind_broken_fences::shared_broken_fences()
            .borrow()
            .is_breakable_sprite(Some(sprite_name))
    }

    fn spawn_broken_fence_item(
        &mut self,
        cell: &mut IsoCell,
        meta: &pz_world::IsoMetaGrid,
        sprites: &mut IsoSpriteManager,
        sq: (i32, i32, i32),
        item_type: &str,
        x: f32,
        y: f32,
    ) {
        if let Some(item) = pz_lua_api::bind_items::create_item(item_type, 1.0) {
            let _ = self.add_world_inventory_item(cell, meta, sprites, sq, &item, x, y, 0.0);
        }
    }

    fn bent_fences_enabled(&self) -> bool {
        pz_lua_api::bind_bent_fences::shared_bent_fences()
            .borrow()
            .is_enabled()
    }

    fn bent_fences(&self) -> Option<Rc<pz_world_states::BentFences>> {
        Some(Rc::clone(&pz_lua_api::bind_bent_fences::shared_bent_fences().borrow()))
    }

    fn is_unbent_fence(
        &self,
        sprite_name: &str,
        facing: pz_world::square::EdgeFacing,
    ) -> bool {
        pz_lua_api::bind_bent_fences::shared_bent_fences()
            .borrow()
            .is_unbent_sprite(sprite_name, facing)
    }

    fn on_container_update(&mut self) {
        if let Some(sim) = self.sim {
            pz_characters::character::SimContext::event(sim, SimEvent::ContainerUpdate);
        }
    }

    fn rand(&mut self) -> &mut dyn GameRand {
        &mut self.rand
    }
    fn validate_floor_session(&self) -> HostResult<()> {
        let floor = self.floor_world.as_ref().ok_or(
            pz_inventory::floor_drop::RuntimeHostError::Unsupported {
                operation: "actual state floor service",
                kind: None,
            },
        )?;
        let floor = floor.try_borrow().map_err(|_| {
            pz_inventory::floor_drop::RuntimeHostError::Borrowed("actual state floor service")
        })?;
        floor.validate()
    }
    fn floor_fbo_render_chunk(&self) -> HostResult<bool> {
        let floor = self.floor_world.as_ref().ok_or(
            pz_inventory::floor_drop::RuntimeHostError::Unsupported {
                operation: "actual state floor service",
                kind: None,
            },
        )?;
        let floor = floor.try_borrow().map_err(|_| {
            pz_inventory::floor_drop::RuntimeHostError::Borrowed("actual state floor service")
        })?;
        floor.fbo_render_chunk()
    }
    fn add_world_inventory_item(
        &mut self,
        cell: &mut IsoCell,
        meta: &IsoMetaGrid,
        sprites: &mut IsoSpriteManager,
        square: (i32, i32, i32),
        item: &pz_inventory::shared::ItemRef,
        x: f32,
        y: f32,
        height: f32,
    ) -> HostResult<()> {
        let floor = self.floor_world.as_ref().ok_or(
            pz_inventory::floor_drop::RuntimeHostError::Unsupported {
                operation: "actual state floor service",
                kind: None,
            },
        )?;
        let floor = floor.try_borrow().map_err(|_| {
            pz_inventory::floor_drop::RuntimeHostError::Borrowed("actual state floor service")
        })?;
        floor.place_borrowed(cell, meta, sprites, square, item, x, y, height)
    }

    fn add_world_inventory_item_on(
        &mut self,
        cell: &mut IsoCell,
        _meta: &IsoMetaGrid,
        _sprites: &mut IsoSpriteManager,
        square: &pz_world::SquareRef,
        item: &pz_inventory::shared::ItemRef,
        x: f32,
        y: f32,
        height: f32,
    ) -> HostResult<()> {
        let floor = self.floor_world.as_ref().ok_or(
            pz_inventory::floor_drop::RuntimeHostError::Unsupported {
                operation: "actual state floor service",
                kind: None,
            },
        )?;
        let floor = floor.try_borrow().map_err(|_| {
            pz_inventory::floor_drop::RuntimeHostError::Borrowed("actual state floor service")
        })?;
        floor.place_retained(cell, square, item, x, y, height)
    }

    /// `square.isCanSee(playerIndex)`: the renderer's decoded lighting.
    fn can_see(&self, sq: (i32, i32, i32), player_index: i32) -> bool {
        pz_lua_api::bind_world::square_queries::square_vis(player_index, sq.0, sq.1, sq.2) & 2 != 0
    }

    /// `square.isCouldSee(playerIndex)`: the renderer's decoded lighting.
    fn could_see(&self, sq: (i32, i32, i32), player_index: i32) -> bool {
        pz_lua_api::bind_world::square_queries::square_vis(player_index, sq.0, sq.1, sq.2) & 4 != 0
    }

    fn sight(&self, player_index: i32) -> Option<Rc<pz_world::sight::Sight>> {
        pz_lua_api::bind_world::square_queries::sight(player_index)
    }

    fn in_sight(&self) -> Option<Rc<Vec<i32>>> {
        self.sim?.in_sight.borrow().clone()
    }

    fn sees(&self, sq: (i32, i32, i32), player_index: i32) -> (bool, bool) {
        let vis = pz_lua_api::bind_world::square_queries::square_vis(player_index, sq.0, sq.1, sq.2);
        (vis & 2 != 0, vis & 4 != 0)
    }

    /// `!square.getMovingObjects().isEmpty()` for the players and animals;
    /// the population host counts the real zombies itself.
    fn has_moving_objects(&self, sq: (i32, i32, i32)) -> bool {
        self.movers.contains(&sq)
    }

    fn thumps_this_frame(&mut self, chr: i32) -> i32 {
        let dt = self.animation_time_delta * self.sim.map_or(1.0, FrameSim::share);
        self.models
            .with(|m| {
                let (player, animator) = m.animation_mut(chr)?;
                Some(pz_anim::CharacterAnim { player, animator }.thumps_this_frame(true, dt))
            })
            .unwrap_or(0)
    }
    fn turn_alerted_enter(&mut self, chr: i32, target_angle: f32) {
        self.models.with(|m| {
            let (player, animator) = m.animation_mut(chr)?;
            pz_anim::CharacterAnim { player, animator }.turn_alerted_enter(target_angle);
            Some(())
        });
    }
    fn deferred_movement_step(
        &mut self,
        chr: i32,
        input: &pz_anim::DeferredMovementInput,
    ) -> Option<(f32, f32)> {
        self.models.with(|m| {
            let (player, animator) = m.animation_mut(chr)?;
            pz_anim::CharacterAnim { player, animator }.deferred_movement_step(input)
        })
    }
    fn deferred_movement(&self, chr: i32) -> (f32, f32) {
        self.models
            .with(|m| m.animation_mut(chr).map(|(p, _)| p.deferred_movement(false)))
            .map_or((0.0, 0.0), |d| (d.x, d.y))
    }
    fn contains_any_idle_nodes(&self, chr: i32) -> bool {
        self.models
            .with(|m| m.animation(chr).map(|(_, a)| a.contains_any_idle_nodes()))
            .unwrap_or(false)
    }
    fn animation_player_ready(&self, chr: i32) -> bool {
        // A rig is inserted only after loading the actual body mesh's
        // skinning data. Texture preparation is a separate readiness.
        self.models
            .with(|m| m.animation(chr).map(|_| ()))
            .is_some()
    }
    fn rendered_angle(&self, chr: i32) -> Option<f32> {
        self.models
            .with(|m| m.animation(chr).map(|(p, _)| p.rendered_angle()))
    }
    fn primary_hand_model_ready(&self, chr: i32) -> bool {
        self.models
            .with(|m| Some(m.primary_hand_model_ready(chr)))
            .unwrap_or(false)
    }
    fn physics(&mut self) -> Option<&mut dyn pz_characters::character::firearm::PhysicsWorld> {
        self.bullet
            .as_mut()
            .map(|b| b as &mut dyn pz_characters::character::firearm::PhysicsWorld)
    }
    fn muzzle_attachment(
        &self,
        chr: i32,
    ) -> Option<pz_characters::character::firearm::MuzzleAttachment> {
        let pos = local_players()
            .iter()
            .flatten()
            .find_map(|p| {
                let c = p.try_borrow().ok()?;
                (c.is_player() && c.id == chr).then_some([c.vars.x, c.vars.y, c.vars.z])
            })
            .or_else(|| {
                self.player_firearms
                    .iter()
                    .find(|p| p.id == chr)
                    .map(|p| p.pos)
            })
            .unwrap_or([0.0; 3]);
        self.models
            .with(|m| m.muzzle_attachment(chr, pos))
    }
    fn aim_reticle_iso(&self, chr: i32) -> (f32, f32) {
        use pz_characters::character::player::PlayerInput;
        if let Some(sim) = self.sim {
            let input = sim.player_input();
            if let Some(reticle) = local_players().iter().flatten().find_map(|p| {
                let c = p.try_borrow().ok()?;
                if !c.is_player() || c.id != chr {
                    return None;
                }
                let p_idx = c.player.player_index;
                let rx = c.aiming_reticle_x(input);
                let ry = c.aiming_reticle_y(input);
                Some(input.screen_to_iso(p_idx, rx, ry, c.vars.z))
            }) {
                return reticle;
            }
        }
        self.player_firearms
            .iter()
            .find(|p| p.id == chr)
            .map(|p| p.reticle_iso)
            .unwrap_or((0.0, 0.0))
    }
    fn ballistics_skeleton(
        &self,
        chr: i32,
    ) -> Option<pz_characters::character::firearm::TargetSkeleton> {
        self.models
            .with(|m| m.ballistics_skeleton(chr))
    }
    fn ragdoll_pelvis(&self, chr: i32) -> Option<[f32; 3]> {
        self.models
            .with(|m| m.ragdoll_pelvis(chr))
    }

    fn do_tree_noises(&mut self, _chr: i32, sq: (i32, i32, i32)) {
        if let Some(re) = crate::world_render_effects::shared_render_effects() {
            if let Ok(mut store) = re.try_borrow_mut() {
                store.add_tree_noise_square(sq);
            }
        }
    }

    fn has_render_effect(&self, obj: pz_pathfind::mover::ObjectRef) -> bool {
        crate::world_render_effects::shared_render_effects()
            .and_then(|re| re.try_borrow().ok().map(|s| s.has_effect(obj)))
            .unwrap_or(false)
    }

    fn set_render_effect(
        &mut self,
        obj: pz_pathfind::mover::ObjectRef,
        effect: pz_world_states::NewRenderEffect,
    ) {
        if let Some(re) = crate::world_render_effects::shared_render_effects() {
            if let Ok(mut store) = re.try_borrow_mut() {
                store.set_effect(obj, effect);
            }
        }
    }
}

/// The local players' current squares, for [`EngineStates::movers`].
fn player_squares() -> Vec<(i32, i32, i32)> {
    local_players()
        .iter()
        .flatten()
        .filter_map(|p| p.try_borrow().ok().and_then(|c| c.path.current_square))
        .collect()
}

/// Those whose turn comes after the `i`th are brought closer meanwhile.
fn expect_turns(w: &StatesWorldAdapter<'_>, turns: &[(i32, f32)], i: usize) {
    let id = |n: usize| turns.get(i + n).map(|t| t.0);
    StateWorld::<LuaItem>::expect(w, id(1), id(3));
}

/// The local players, `IsoPlayer.players[0..MAX]`.
pub(crate) fn local_players() -> [Option<LuaGameCharacterRef>; MAX_PLAYERS] {
    std::array::from_fn(pz_lua_api::bind_players::player)
}

/// `IsoPlayer.players[n]` as the chunk streamer sees it.
fn player_positions() -> [Option<PlayerPos>; MAX_PLAYERS] {
    local_players().map(|p| {
        p.map(|p| {
            let c = p.borrow();
            PlayerPos::moved(c.vars.last_x, c.vars.last_y, c.vars.x, c.vars.y)
        })
    })
}

/// What the sandbox and the game mode say about breaking things.
fn thump_settings(sim: &FrameSim, trigger_house_alarm: bool) -> ThumpSettings {
    use pz_lua_api::bind_sandbox::{current_bool, current_double};
    let d = ThumpSettings::default();
    ThumpSettings {
        lore_strength: current_double("ZombieLore.Strength").map_or(d.lore_strength, |s| s as i32),
        thump_on_construction: current_bool("ZombieLore.ThumpOnConstruction").unwrap_or(d.thump_on_construction),
        trigger_house_alarm,
        last_stand: sim.game_mode == "LastStand",
        tutorial: sim.game_mode == "Tutorial",
        ..d
    }
}

/// Runs `f` over the character states' world (`StatesWorldAdapter` over
/// the current cell); `None` without a cell.
/// Whether the events raised since `from` include `IsoGameCharacter.die()`.
pub(crate) fn died_since(sim: &FrameSim, from: usize) -> bool {
    sim.events
        .borrow()
        .get(from..)
        .is_some_and(|new| new.iter().any(|e| matches!(e, SimEvent::Die)))
}

pub(crate) fn with_states<R>(
    sprites: &Rc<RefCell<IsoSpriteManager>>,
    runtime: &mut StatesRuntime,
    models: Option<&mut WorldModels>,
    sim: &FrameSim,
    floor_world: Option<&Rc<RefCell<crate::floor_world::LiveFloorWorld>>>,
    f: impl FnOnce(&mut StatesWorldAdapter<'_>) -> R,
) -> Option<R> {
    with_states_and_characters(sprites, runtime, models, sim, floor_world, None, f)
}

/// [`with_states`] where the states also reach `characters` by id (the
/// real zombies a player's attack finds and hits).
pub(crate) fn with_states_and_characters<R>(
    sprites: &Rc<RefCell<IsoSpriteManager>>,
    runtime: &mut StatesRuntime,
    models: Option<&mut WorldModels>,
    sim: &FrameSim,
    floor_world: Option<&Rc<RefCell<crate::floor_world::LiveFloorWorld>>>,
    characters: Option<&mut pz_characters::CharacterList<LuaItem>>,
    f: impl FnOnce(&mut StatesWorldAdapter<'_>) -> R,
) -> Option<R> {
    with_states_characters_and_path(sprites, runtime, LentModels::lend(models), sim, floor_world, characters, None, None, f)
}

/// [`with_states_and_characters`] carrying a pre-borrow snapshot of the
/// actively updating local player so firearm/ballistics hooks still see its
/// position and reticle while the caller holds `p.borrow_mut()`.
#[allow(clippy::too_many_arguments)]
fn with_states_for_player<R>(
    sprites: &Rc<RefCell<IsoSpriteManager>>,
    runtime: &mut StatesRuntime,
    models: Option<&mut WorldModels>,
    sim: &FrameSim,
    floor_world: Option<&Rc<RefCell<crate::floor_world::LiveFloorWorld>>>,
    characters: Option<&mut pz_characters::CharacterList<LuaItem>>,
    path: Option<&mut pz_pathfind::host::PathHost>,
    active_player: PlayerFirearmSnapshot,
    f: impl FnOnce(&mut StatesWorldAdapter<'_>) -> R,
) -> Option<R> {
    with_states_characters_and_path(
        sprites,
        runtime,
        LentModels::lend(models),
        sim,
        floor_world,
        characters,
        path,
        Some(active_player),
        f,
    )
}

/// Someone running meets a zombie on the way: both are thrown to a side,
/// and the one that ran may trip over it. The faster, the likelier; the
/// strong and the nimble keep their feet.
fn run_into_zombie(p: &mut LuaGameCharacter, z: &mut LuaGameCharacter, sim: &FrameSim) {
    use pz_characters::character::context::SimContext;
    use pz_characters::character::states::ids;
    /// Thirtieths of a second running before a knock throws anyone.
    const RUN_UP: f32 = 12.0;
    let fast = p.environment.sprinting;
    if !(fast || p.running)
        || p.player.running_time < RUN_UP
        || p.is_bumped()
        || p.is_current_state_id(ids::BUMPED)
        || SimContext::game_mode(sim) == "Tutorial"
    {
        return;
    }
    let (dx, dy) = (z.vars.x - p.vars.x, z.vars.y - p.vars.y);
    let (fx, fy) = (p.vars.forward_x, p.vars.forward_y);
    // Only what is ahead.
    if dx * fx + dy * fy <= 0.0 {
        return;
    }
    let left = fx * dy - fy * dx > 0.0;
    let chars = shared_characters();
    let chars = chars.borrow();
    let skill = ["Fitness", "Strength", "Nimble"].iter().map(|k| p.perk_lv(&chars, k)).sum::<i32>();

    let odds = (if fast { 65 } else { 25 }) - skill;
    let falls = SimContext::rand_next(sim, 100) < odds.max(3);
    p.set_bump_type(if left { "left" } else { "right" });
    p.set_var_bool("BumpDone", false);
    p.set_var_bool("BumpFall", falls);
    if falls {
        p.set_var_str("TripObstacleType", "zombie");
    }
    p.report_event("wasBumped");
    if !z.is_bumped() {
        z.set_bump_type(if left { "right" } else { "left" });
    }
}

/// `UIManager.speedControls.getCurrentGameSpeed()`.
fn current_game_speed() -> i32 {
    pz_ui::with_ui(|ui| ui.speed_controls.clone())
        .and_then(|e| e.ext::<pz_lua_api::hud::speed_controls::SpeedControls>().map(|s| s.get_current_game_speed()))
        .unwrap_or(1)
}

/// What `PathFindBehavior2` reads of the game: the sandbox through the
/// frame's [`FrameSim`], `BentFences` and the speed controls.
struct EnginePathHooks<'s> {
    sim: &'s FrameSim,
    bent_fences: bool,
    game_speed: i32,
}

impl<'s> EnginePathHooks<'s> {
    fn new(sim: &'s FrameSim) -> Self {
        let bent_fences = pz_lua_api::bind_bent_fences::shared_bent_fences().borrow().is_enabled();
        EnginePathHooks { sim, bent_fences, game_speed: current_game_speed() }
    }
}

impl pz_pathfind::mover::PathWorldHooks for EnginePathHooks<'_> {
    // The sandbox and the clock as the characters read them (`SimContext`).
    fn lore_speed(&self) -> i32 {
        pz_characters::character::context::SimContext::lore_speed(self.sim)
    }
    fn easy_climbing(&self) -> bool {
        pz_characters::character::context::SimContext::easy_climbing(self.sim)
    }
    fn bent_fences_enabled(&self) -> bool {
        self.bent_fences
    }
    fn is_client(&self) -> bool {
        pz_characters::character::context::SimContext::is_client(self.sim)
    }
    fn is_server(&self) -> bool {
        pz_characters::character::context::SimContext::is_server(self.sim)
    }
    fn game_time_multiplier(&self) -> f32 {
        pz_characters::character::context::SimContext::multiplier(self.sim)
    }
    fn thirty_fps_multiplier(&self) -> f32 {
        pz_characters::character::context::SimContext::thirty_fps_multiplier(self.sim)
    }
    fn current_game_speed(&self) -> i32 {
        self.game_speed
    }
}

/// Leaves what the player holds down where its timed actions read it.
fn note_pressed(p: &pz_lua_api::bind_character_sim::LuaGameCharacterRef, input: &dyn pz_characters::character::player::PlayerInput) {
    let mut chr = p.borrow_mut();
    let now = pz_lua_api::lua_paths::Pressed {
        movement: chr.pressed_movement(input, false),
        movement_blocked: chr.pressed_movement(input, true),
        cancel: input.is_key_down("CancelAction"),
    };
    pz_lua_api::lua_paths::pressed(chr.id, now);
}

/// [`with_states_and_characters`] where the states also find paths
/// through `path` (the zombie update).
#[allow(clippy::too_many_arguments)]
pub(crate) fn with_states_characters_and_path<R>(
    sprites: &Rc<RefCell<IsoSpriteManager>>,
    runtime: &mut StatesRuntime,
    models: LentModels<'_>,
    sim: &FrameSim,
    floor_world: Option<&Rc<RefCell<crate::floor_world::LiveFloorWorld>>>,
    characters: Option<&mut pz_characters::CharacterList<LuaItem>>,
    path: Option<&mut pz_pathfind::host::PathHost>,
    active_player: Option<PlayerFirearmSnapshot>,
    f: impl FnOnce(&mut StatesWorldAdapter<'_>) -> R,
) -> Option<R> {
    let mut movers = player_squares();
    let mut closing_windows = pz_lua_api::bind_players::closing_windows();
    let input = sim.player_input();
    let mut player_firearms = Vec::new();
    if let Some(snap) = active_player {
        player_firearms.push(snap);
    }
    for p in local_players().into_iter().flatten() {
        if let Ok(c) = p.try_borrow() {
            if c.is_player() && !player_firearms.iter().any(|s| s.id == c.id) {
                player_firearms.push(PlayerFirearmSnapshot::from_character(&c, input, sim));
            }
        }
    }
    // The players lent to `characters` (their cells hold stand-ins).
    // They are at its end, and only a player's states have `closewindow`:
    // the horde before them is not gone through.
    if let Some(list) = characters.as_ref() {
        let first = list.iter().rposition(|c| !c.is_player()).map_or(0, |i| i + 1);
        debug_assert!(!list[..first].iter().any(|c| c.is_player()));
        for actor in &list[first..] {
            movers.extend(actor.path.current_square);
            if !player_firearms.iter().any(|s| s.id == actor.id) {
                player_firearms.push(PlayerFirearmSnapshot::from_character(actor, input, sim));
            }
            if let Some(action) = pz_world_states::ClosingWindow::of(actor) {
                closing_windows.push(action);
            }
        }
    }
    let animation_time_delta = sim
        .game_time
        .borrow()
        .get_time_delta(&pz_lua_api::bind_climate::LuaClimateContext::new());
    with_world(|w| {
        let (Some(meta), Some(cell)) = (w.meta_grid.as_ref(), w.cell.as_mut()) else {
            return None;
        };
        let mut engine = EngineStates {
            geometry: Some(&w.geometry),
            sim: Some(sim),
            closing_windows,
            rand: StandardRand,
            movers,
            models: models.shorten(),
            animation_time_delta,
            floor_world: floor_world.cloned(),
            bullet: crate::world_vehicles::shared_bullet(),
            player_firearms,
            animals: live_animals::current(),
        };
        let mut sprites = sprites.borrow_mut();
        let sounds = pz_lua_api::bind_zombie::shared_world_sounds();
        let sounds = sounds.borrow();
        let mut adapter = StatesWorldAdapter::new(
            cell,
            meta,
            &mut sprites,
            thump_settings(sim, engine.zombie_triggers_house_alarm()),
            runtime,
            &mut engine,
        ).with_world_sounds(&sounds);
        if let Some(characters) = characters {
            adapter = adapter.with_characters(characters);
        }
        let hooks = EnginePathHooks::new(sim);
        if let Some(path) = path {
            adapter = adapter.with_path(path, &hooks);
        }
        Some(f(&mut adapter))
    })
}

/// Keep the genuine state event before the queued Lua action event. A Host
/// failure is returned before calling Lua, with all state/world guards gone.
fn dispatch_player_animation_event(
    lua: &mut LuaManager,
    character: &LuaGameCharacterRef,
    event: &pz_anim::AnimEventRecord,
    state_phase: impl FnOnce(&mut LuaManager) -> pz_characters::character::state::StateResult<()>,
) -> pz_characters::character::state::StateResult<()> {
    state_phase(lua)?;
    pz_lua_api::timed_actions::anim_event(
        &mut lua.thread,
        character,
        &event.event.event_name,
        event.event.parameter_value.as_deref(),
    );
    Ok(())
}

/// `SurvivorFactory.CreateSurvivor()` for a new real zombie.
fn create_survivor(
    chars: &RefCell<pz_characters::Characters>,
) -> pz_scripts::ScriptResult<SurvivorDescRef<LuaItem>> {
    let sm = pz_lua_api::bind_registry::shared_script_manager();
    let d = chars.borrow_mut().create_survivor(&sm)?;
    Ok(Rc::new(RefCell::new(d)))
}

/// The real zombies and the world the population manager drives, for one
/// call: `(population, host, frame)`.
type PopulationCall<'a, R> = &'a mut dyn FnMut(
    &mut WorldPopulation<i32>,
    &mut WorldPopulationHost<'_, RealZombies<'_, LuaItem, StatesWorldAdapter<'_>>>,
    &PopulationFrame<'_, i32>,
) -> R;

/// The weapon a character fights with: the one in its hand, or its bare
/// hands.
fn weapon_in_hands(chr: &LuaGameCharacterRef) -> Value {
    let held = chr.borrow().items.primary_hand_item();
    if let Some(item) = held {
        return pz_lua_api::bind_items::item_value(&item);
    }
    pz_lua_api::bind_items::bare_hands_value(chr)
}

impl IsoWorld {
    /// The `IngameState.updateInternal` loop before `IsoWorld.update`:
    /// `chunkMap[n].ProcessChunkPos(player)` for each local player
    /// (`IsoWorld.doChunkMapUpdate`), then this frame's share of the
    /// `WorldStreamer` thread.
    pub fn process_chunk_pos(&mut self, lua: &mut LuaManager) {
        let players = player_positions();
        let time = self.streamer_time;
        self.with_stream(|s, cell, ctx| {
            let start = std::time::Instant::now();
            for (n, p) in players.iter().enumerate().take(s.num_players()) {
                if let Some(p) = p {
                    if !s.chunk_map(n).ignore {
                        s.process_chunk_pos(n, *p, cell, ctx);
                    }
                }
            }
            // Taking a row out of the map is part of the frame's share.
            let serve = match time {
                Some(time) => Serve::JobsWithin(STREAMER_JOBS_PER_FRAME, time.saturating_sub(start.elapsed())),
                None => Serve::Jobs(STREAMER_JOBS_PER_FRAME),
            };
            s.serve(&players, serve, ctx);
        });
        if let Err(error) = self.activate_streamed_chunks(lua) {
            self.log_update_error(error);
        }
        self.hand_off_events();
    }

    /// `IsoWorld.update()`: `updateInternal`, then `DesignationZone.update`
    /// (TODO(port): `DesignationZone`).
    pub fn update(&mut self, lua: &mut LuaManager, sim: &FrameSim) -> pz_characters::character::state::StateResult<()> {
        self.frame_no += 1;
        // `ImprovedFog.update` and `CorpseFlies.update` (client/SP only).
        if let Ok(mut render) = self.render.try_borrow_mut() {
            if let Some(r) = render.as_mut() {
                r.extras.update_tick(sim.multiplier, sim.realworld_seconds);
            }
        }
        // TODO(port): `WorldSimulation.instance.update()`,
        // `HutchManager.updateAll`,
        // `helicopter.update`,
        // `metaGrid.getCurrentCellData().checkTriggers()`.
        let emitter_update = pz_lua_api::bind_audio::sound_system().borrow_mut()
            .with_world_emitters(|pool, ctx| pool.update(pz_lua_api::player_db::current_time_millis(), ctx));
        pz_lua_api::bind_eat::update_emitters(emitter_update);
        // TODO(port): `WorldSoundManager.instance.initFrame()`,
        // `ZombieGroupManager.preupdate`, `OnceEvery.update`,
        // `CollisionManager.initUpdate`.
        // `ClimateManager.getInstance().update()` runs with `GameTime.update`
        // in `bind_climate::update_game_time` (`IngameState.UpdateStuff`).
        self.update_world(lua, sim)?;
        crate::guard::part("los sonidos de los zombis", || self.zombie_sounds.update(&mut self.zombies, sim));
        crate::guard::part("los sonidos de las cosas", || {
            let IsoWorld { object_sounds, sprites: Some(sprites), radio: Some(radio), .. } = self else { return };
            let night = pz_lua_api::bind_climate::shared_game_time().borrow().get_night() > 0.5;
            object_sounds.update(sprites, night, |at| radio.has_power_at(at, sprites));
        });
        self.step("los hilos del mundo", |w| w.update_thread(sim))
    }

    /// One step of the update. A fault ends the step; whoever it had lent
    /// goes home.
    fn step(
        &mut self,
        name: &'static str,
        f: impl FnOnce(&mut Self) -> pz_characters::character::state::StateResult<()>,
    ) -> pz_characters::character::state::StateResult<()> {
        match crate::guard::part(name, || f(self)) {
            Some(Err(error)) if crate::guard::contained() => {
                crate::guard::note(name, &error);
                self.call_back_lent();
            }
            Some(result) => return result,
            None => self.call_back_lent(),
        }
        Ok(())
    }

    /// After a fault: the players and the animals still in the character
    /// list go back to their own cells.
    pub(crate) fn call_back_lent(&mut self) {
        for (n, p) in local_players().into_iter().enumerate() {
            let Some(p) = p else { continue };
            let Ok(mut own) = p.try_borrow_mut() else { continue };
            if own.is_player() {
                continue;
            }
            let mine = |c: &LuaGameCharacter| c.is_player() && c.player.player_index as usize == n;
            let Some(i) = self.zombies.iter().rposition(|c| mine(c)) else { continue };
            let mut c = self.zombies.remove(i);
            std::mem::swap(&mut *own, &mut *c);
            self.player_stand_ins.push(c);
        }
        if let Some(live) = self.live_animals() {
            live.call_back(&mut self.zombies);
        }
    }

    /// `updateWorld()`: `IsoCell.update`, `IsoRegions.update`, then
    /// `MovingObjectUpdateScheduler.postupdate`.
    fn update_world(&mut self, lua: &mut LuaManager, sim: &FrameSim) -> pz_characters::character::state::StateResult<()> {
        self.update_cell(lua, sim)?;
        let player = pz_lua_api::bind_players::player_instance().map(|p| {
            let c = p.borrow();
            (c.vars.x, c.vars.y)
        });
        self.step("las zonas", |w| {
            w.update_regions(player);
            pz_lua_api::bind_halo_text::update();
            Ok(())
        })?;
        self.step("separar a los personajes", |w| {
            w.keep_apart(sim);
            Ok(())
        })?;
        self.step("mover a los personajes", |w| w.postupdate_characters(lua, sim))?;
        self.step("mover a los animales", |w| w.postupdate_animals(lua, sim))?;
        // `IsoGameCharacter.postUpdateAnimating` follows movement and
        // action-context updates, before the rest of UpdateStuff.
        self.step("animar a los personajes", |w| w.update_models(lua, sim))
    }

    /// `IsoCell.update()`.
    fn update_cell(&mut self, lua: &mut LuaManager, sim: &FrameSim) -> pz_characters::character::state::StateResult<()> {
        // TODO(port): `MovingObjectUpdateScheduler.startFrame`,
        // `IsoSprite.alphaStep`, `ProcessSpottedRooms`.
        let alive: Vec<usize> = local_players()
            .iter()
            .enumerate()
            .filter_map(|(n, p)| p.as_ref().filter(|p| !p.borrow().is_dead()).map(|_| n))
            .collect();
        self.step("el mapa y los objetos", |w| {
            w.update_cell_things(lua, sim, &alive);
            Ok(())
        })?;
        self.step("los personajes", |w| w.update_characters(lua, sim))?;
        self.step("los coches", |w| w.update_vehicles(lua, sim))?;
        self.step("los animales", |w| w.update_animals(lua, sim))?;
        self.step("las radios, los cuerpos y el tiempo", |w| {
            w.update_cell_rest(lua, sim);
            Ok(())
        })
    }

    /// What `IsoCell.update` does after its characters.
    fn update_cell_rest(&mut self, lua: &mut LuaManager, sim: &FrameSim) {
        // `ProcessStaticUpdaters`: world `IsoRadio` / `IsoTelevision` and
        // local players' equipped radio items.
        self.update_radio_devices(lua);
        self.process_static_updaters(sim);
        // Corpses change over game hours, and looking for them visits every
        // loaded square: once a game minute is enough.
        let minutes = sim.world_age_hours * 60.0;
        if !((minutes - self.corpses_updated_at).abs() < 1.0) {
            self.corpses_updated_at = minutes;
            self.update_dead_bodies(lua, sim);
        }
        pz_lua_api::bind_fish_school::update(sim.world_age_hours);
        // TODO(port): `ObjectDeletionAddition` and the rain scroll.
        self.update_weather_fx();
    }

    /// What `IsoCell.update` does before its characters: the map around the
    /// living players, the items and the objects.
    fn update_cell_things(&mut self, lua: &mut LuaManager, sim: &FrameSim, alive: &[usize]) {
        self.with_stream(|s, cell, ctx| {
            for &n in alive {
                if n < s.num_players() {
                    s.chunk_map_update(n, cell, ctx);
                }
            }
        });
        if let Err(error) = self.activate_streamed_chunks(lua) {
            self.log_update_error(error);
        }
        self.fill_new_chunks_in_time(lua);
        self.hand_off_events();
        self.process_remove_items();
        for error in pz_lua_api::bind_process_items::process_items(&mut lua.thread, sim.multiplier) {
            self.log_update_error(error);
        }
        self.update_player_alarm_clocks(lua, sim);
        self.process_remove_items();
        self.process_iso_objects(lua, sim);
    }

    /// `AlarmClock.update()` / `AlarmClockClothing.update()` on set alarms
    /// carried by local players, applying repeating world sounds and
    /// positional ring/stop audio clips.
    fn update_player_alarm_clocks(&mut self, lua: &mut LuaManager, sim: &FrameSim) {
        for update in pz_lua_api::hud::alarm_clocks::update_player_alarm_clocks(sim.world_age_hours)
        {
            let Some(player) = pz_lua_api::bind_players::player(update.player) else {
                continue;
            };
            let (x, y, z) = {
                let p = player.borrow();
                (
                    p.vars.x.floor() as i32,
                    p.vars.y.floor() as i32,
                    p.vars.z.floor() as i32,
                )
            };
            if update.effects.world_sound {
                let radius = update.sound_radius();
                if radius > 0 {
                    let request = pz_world_states::WorldSoundRequest {
                        source: None,
                        x,
                        y,
                        z,
                        radius,
                        volume: 3,
                        stress_humans: false,
                        zombie_ignore_dist: 0.0,
                        stress_mod: 1.0,
                    };
                    self.interaction_noise(lua, request, NoiseKind::Repeating);
                }
            }
            if update.effects.started_ringing {
                if let Some(clip) = update.alarm_sound() {
                    pz_lua_api::bind_audio::sound_system()
                        .borrow_mut()
                        .play_world_clip(&clip, [x as f32 + 0.5, y as f32 + 0.5, z as f32], true);
                }
            }
            if update.effects.stopped_ringing && update.is_alarm_clock_item() {
                pz_lua_api::bind_audio::sound_system()
                    .borrow_mut()
                    .play_world_clip(
                        "AlarmClockRingingStop",
                        [x as f32 + 0.5, y as f32 + 0.5, z as f32],
                        true,
                    );
            }
        }
    }

    /// `IsoCell.updateWeatherFx()`: `IsoWeatherFX.update` once per tick
    /// (the effects exist once `initWeatherFx` ran at world init). The
    /// camera character is last frame's: player 0's square and mask.
    fn update_weather_fx(&mut self) {
        let Some((fx, square)) = with_world(|w| {
            let fx = w.weather_fx.clone()?;
            let p = pz_lua_api::bind_players::player(0)?;
            let p = p.borrow();
            let at = (p.vars.x.floor() as i32, p.vars.y.floor() as i32, p.vars.z.floor() as i32);
            let exists = w.cell.as_ref()?.get_grid_square(at.0, at.1, at.2).is_some();
            Some((fx, exists.then_some(at)))
        }) else {
            return;
        };
        // `camCharacterSquare.has(IsoFlagType.exterior)` from the square's
        // render view (its sprites' flags).
        let (indoors, has_mask) = match self.render.try_borrow() {
            Ok(r) => match r.as_ref() {
                Some(r) => (
                    square
                        .and_then(|at| r.world.squares.get(&at))
                        .is_some_and(|sq| !sq.is_exterior()),
                    r.fx_mask_to_draw[0],
                ),
                None => (false, false),
            },
            Err(_) => return,
        };
        let multiplier = {
            let gt = pz_lua_api::bind_climate::shared_game_time();
            let g = gt.borrow();
            g.get_multiplier(&pz_lua_api::bind_climate::LuaClimateContext::new())
        };
        let frame = {
            let core = pz_lua_api::bind_core::shared_core();
            let core = core.borrow();
            pz_iso_render::weather_fx::WeatherFxFrame {
                multiplier,
                player_indoors: indoors,
                player_has_mask_to_draw: has_mask,
                zoom: core.get_zoom(0),
                zoom_enabled: core.is_zoom_enabled(),
                precipitation_speed: core.get_option_precipitation_speed_multiplier(),
            }
        };
        let Ok(mut fx) = fx.try_borrow_mut() else { return };
        pz_core::random::with_standard(|rand| fx.update(rand, &frame));
    }

    fn object_update_context(&self, sim: &FrameSim) -> pz_world::object_update::ObjectUpdateContext {
        let (world_age_hours, delta_game_seconds) = {
            let gt = sim.game_time.borrow();
            let hours = gt.world_age_hours();
            let dt = gt
                .game_world_seconds_since_last_update(&pz_lua_api::bind_climate::LuaClimateContext::new())
                .max(0.0)
                .floor() as i32;
            (hours, dt)
        };
        let generator_fuel_mult =
            pz_lua_api::bind_sandbox::current_double("GeneratorFuelConsumption").unwrap_or(1.0)
                as f32;
        let compost_hours = pz_lua_api::bind_sandbox::with_current(|sb| sb.compost_hours())
            .unwrap_or(336);
        pz_world::object_update::ObjectUpdateContext {
            world_age_hours,
            generator_fuel_mult,
            compost_hours,
            delta_game_seconds,
        }
    }

    fn process_iso_objects(&mut self, lua: &mut LuaManager, sim: &FrameSim) {
        let lists = with_world(|w| w.cell.as_ref().map(|c| c.process_objects.clone()));
        let Some(lists) = lists else { return };
        let retired = lists.borrow_mut().drain_removed();
        drop(retired);
        let ctx = self.object_update_context(sim);
        // Pending removal is applied on the next frame. Additions during
        // update run next frame too, matching the native captured list size.
        let size = lists.borrow().process().len();
        for index in 0..size {
            let object = lists.borrow().process().get(index).cloned();
            let Some(object) = object else { break };
            if matches!(object.borrow().kind, pz_world::ObjectKind::FeedingTrough(_)) {
                if let Err(error) = pz_lua_api::bind_world_object::trough::update(&mut lua.thread, &object) {
                    self.log_update_error(format!("feeding trough update: {error}"));
                }
                continue;
            }
            let _ = pz_world::object_update::update_iso_object(&mut object.borrow_mut(), &ctx);
        }
    }

    /// `IsoCell.ProcessStaticUpdaters`: tick objects registered in
    /// `IsoCell.StaticUpdaterObjectList`.
    fn process_static_updaters(&mut self, sim: &FrameSim) {
        let lists = with_world(|w| w.cell.as_ref().map(|c| c.process_objects.clone()));
        let Some(lists) = lists else { return };
        let ctx = self.object_update_context(sim);
        let size = lists.borrow().static_updaters().len();
        for index in 0..size {
            let object = lists.borrow().static_updaters().get(index).cloned();
            let Some(object) = object else { break };
            let _ = pz_world::object_update::update_iso_object(&mut object.borrow_mut(), &ctx);
        }
    }

    /// `IsoCell.ProcessRemoveItems`, before and after its item-update phase.
    fn process_remove_items(&mut self) {
        let removed = with_world(|w| {
            w.cell
                .as_ref()
                .map(|cell| cell.process_items.drain_remove())
        });
        drop(removed);
    }

    /// `IsoDeadBody.updateBodies()`: advances corpse decay/skeleton stage,
    /// removes decomposed/burnt corpses (`HoursForCorpseRemoval`), and
    /// reanimates corpses whose `reanimate_time` has elapsed into live zombies.
    pub(crate) fn update_dead_bodies(&mut self, lua: &mut LuaManager, sim: &FrameSim) {
        let hours_for_corpse_removal = crate::iso_world::sandbox(lua)
            .and_then(|sb| {
                let sb = sb.borrow();
                sb.option_by_name("HoursForCorpseRemoval")
                    .and_then(|o| o.config.get_value_as_string().parse::<f32>().ok())
            })
            .unwrap_or(216.0);
        let cfg = pz_world::dead_body::update::DeadBodyUpdateConfig {
            world_age_hours: sim.world_age_hours as f32,
            hours_for_corpse_removal,
        };
        let Some(report) = with_world(|w| {
            w.cell
                .as_mut()
                .map(|cell| pz_world::dead_body::update::update_bodies(cell, cfg))
        }) else {
            return;
        };
        if !report.reanimated.is_empty() {
            let sm = pz_lua_api::bind_registry::shared_script_manager();
            for body_ref in report.reanimated {
                let Ok(body) = body_ref.try_borrow() else {
                    continue;
                };
                let mut z = LuaGameCharacter::new(&sm, pz_characters::character::CharacterKind::Zombie);
                self.next_object_id = self.next_object_id.wrapping_add(1);
                z.id = self.next_object_id;
                z.vars.x = body.base.x;
                z.vars.y = body.base.y;
                z.vars.z = body.base.z;
                z.vars.last_x = body.base.x;
                z.vars.last_y = body.base.y;
                z.vars.last_z = body.base.z;
                z.vars.dir = pz_world::IsoDirections::ALL
                    .get(body.base.dir as usize)
                    .copied()
                    .unwrap_or(pz_world::IsoDirections::S);
                z.vars.crawling = body.crawling;
                z.zombie.female = body.female;
                z.zombie.persistent_outfit_id = body.persistent_outfit_id;
                z.zombie.fake_dead = body.fake_dead;
                z.zombie.reanimated_player = !body.was_zombie;
                self.zombies.push(Box::new(z));
            }
        }
    }

    /// What the timed actions of player `p` asked of its
    /// `PathFindBehavior2` this frame ([`pz_lua_api::lua_paths`]).
    fn walk_as_asked(&mut self, p: &pz_lua_api::bind_character_sim::LuaGameCharacterRef, sim: &FrameSim) {
        use pz_lua_api::lua_paths::{self, Ask, Goal};
        use pz_pathfind::behavior::BehaviorResult;
        let mut chr = p.borrow_mut();
        let Some((asked, seats)) = lua_paths::take(chr.id) else { return };
        let me = PlayerFirearmSnapshot::from_character(&chr, sim.player_input(), sim);
        let IsoWorld { sprites, states_runtime, models, floor_world, zombies, pathfind, .. } = self;
        let Some(sprites) = sprites.as_mut() else { return };
        let id = chr.id;
        let done = with_states_for_player(sprites, states_runtime, models.as_mut(), sim, floor_world.as_ref(), Some(zombies), pathfind.as_mut(), me, |w| {
            // The doors that open to let it through.
            if let Some(square) = chr.path.current_square {
                use pz_characters::character::player::context::{have_this_key_id, DoorActor};
                let have_key = |key_id: i32| have_this_key_id(&chr.items.inventory, key_id);
                let doors = w.doors_to_open(&DoorActor { square, have_key: &have_key });
                chr.path.door_hook = Some(pz_characters::character::path_mover::DoorHook(Rc::new(move |d| doors.contains(&d))));
            }
            w.with_walk::<LuaItem, _>(&mut *chr, &*seats, |walk, chr, cx| {
                let mut result = BehaviorResult::Working;
                for ask in asked {
                    match ask {
                        Ask::Go(goal) => {
                            result = BehaviorResult::Working;
                            match goal {
                                Goal::Square(x, y, z) => walk.path_to_location(chr, cx.service, x, y, z),
                                Goal::Point(x, y, z) => walk.path_to_location_f(chr, cx.service, x, y, z),
                                Goal::Nearest(places) => drop(walk.path_to_nearest(chr, cx.service, &places)),
                                Goal::Seat { furniture, any_part } => walk.path_to_sit_on_furniture(chr, cx, furniture, any_part),
                                Goal::BesideVehicle(v) => {
                                    if !walk.path_to_vehicle_adjacent(chr, cx, v) {
                                        chr.set_path_find_progress(pz_pathfind::mover::PathFindProgress::Failed);
                                    }
                                }
                                Goal::VehicleArea(v, area) => walk.path_to_vehicle_area(chr, cx, v, &area),
                                Goal::VehicleSeat(v, seat) => walk.path_to_vehicle_seat(chr, cx, v, seat),
                            }
                        }
                        Ask::Walk => result = walk.update(chr, cx),
                        Ask::Cancel => walk.cancel(),
                        Ask::Forget => chr.set_path2(None),
                    }
                }
                (result, walk.goal_sit_on_furniture_object())
            })
        });
        chr.path.door_hook = None;
        // Without the path finder there is no way there.
        let (result, seat) = done.flatten().unwrap_or((BehaviorResult::Failed, None));
        lua_paths::answer(id, result, seat);
    }

    /// `ProcessObjects` through `MovingObjectUpdateScheduler.update`: each
    /// moving object's `preupdate`, `frameStep` and `update`, local players
    /// first, then the zombies, in list order, those whose turn it is
    /// ([`Self::share_out_turns`]).
    pub(crate) fn update_characters(&mut self, lua: &mut LuaManager, sim: &FrameSim) -> pz_characters::character::state::StateResult<()> {
        let input = sim.player_input();
        let sm = pz_lua_api::bind_registry::shared_script_manager();
        let chars = shared_characters();
        let player_sim = sim.player_context();
        if self.sprites.is_some() {
            self.share_out_turns(sim);
        }
        for (i, p) in local_players().into_iter().enumerate() {
            let Some(p) = p else { continue };
            // A dead player updates (`updateWhileDead`, the death states)
            // until `die()` made its corpse and took it off the world.
            if p.borrow().vars.died_body {
                continue;
            }
            pz_lua_api::bind_items::give_bare_hands(&p);
            pz_lua_api::bind_players::set_player_instance(Some(p.clone()));
            // `IsoPlayer.updateInternal1`: `UIManager.getMoodleUI(playerIndex)
            // .setCharacter(this)` for the local player.
            pz_lua_api::hud::set_moodles_character(i, Some(i));
            pz_lua_api::timed_actions::sync_flags(&p);
            let mut phase = pz_characters::character::player::PlayerUpdatePhase::Start;
            let mut u = pz_characters::character::player::PlayerUpdate::default();
            let mut first_phase = true;
            let mut died = false;
            loop {
                let from = sim.events.borrow().len();
                let prey = self.lend_prey();
                let r = {
                    // Reads the player.
                    let seated_env = self.vehicles_runtime.as_ref().and_then(|wv| wv.seated_vehicle_env(i));
                    let mut chr = p.borrow_mut();
                    if first_phase {
                        chr.preupdate_player();
                        chr.frame_step(input);
                    }
                    let active_player = PlayerFirearmSnapshot::from_character(&chr, input, sim);
                    let IsoWorld {
                        sprites,
                        states_runtime,
                        action_groups,
                        models,
                        floor_world,
                        regions,
                        heat_sources,
                        zombies,
                        hearths,
                        pathfind,
                        ..
                    } = self;
                    let Some(sprites) = sprites.as_mut() else {
                        drop(chr);
                        self.return_prey(prey);
                        return Ok(());
                    };
                    with_states_for_player(
                        sprites,
                        states_runtime,
                        models.as_mut(),
                        sim,
                        floor_world.as_ref(),
                        Some(zombies),
                        pathfind.as_mut(),
                        active_player,
                        |w| {
                            if first_phase {
                                fill_square_environment(
                                    &mut chr,
                                    w.cell,
                                    w.meta,
                                    Some(&*w.sprites),
                                    regions.as_ref(),
                                    Some(heat_sources),
                                    hearths,
                                    seated_env,
                                )?;
                            }
                            pz_lua_api::bind_states::with_state_registry(|reg| {
                                let chars = chars.borrow();
                                let mut cx = StateCx::new(&sm, &chars, &player_sim, w);
                                let step = chr.advance_player_update(
                                    phase,
                                    input,
                                    reg,
                                    action_groups,
                                    &mut u,
                                    &mut cx,
                                );
                                cx.state_result().map(|()| step)
                            })
                        },
                    )
                };
                self.return_prey(prey);
                first_phase = false;
                died |= died_since(sim, from);
                match r {
                    Some(Ok(Ok(step))) => {
                        // Prior events retain their relative order before the
                        // inline stop. No character/world/registry borrow is live.
                        fire_player_events(lua, &p, std::mem::take(&mut u.events));
                        self.fire_sim_events(lua, Some(&p), sim);
                        match step {
                            pz_characters::character::player::PlayerUpdateStep::StopActionQueue { reason, resume } => {
                                pz_lua_api::timed_actions::cancel(&mut lua.thread, &p, reason);
                                phase = resume;
                            }
                            pz_characters::character::player::PlayerUpdateStep::UpdateLos => {
                                if let Err(error) = self.update_player_los(&p, sim, &player_sim) {
                                    return self.finish_state_host_fault(
                                        lua, Some(&p), sim, std::mem::take(&mut u.events), error,
                                    );
                                }
                                self.fire_sim_events(lua, Some(&p), sim);
                                phase = pz_characters::character::player::PlayerUpdatePhase::AfterLos;
                            }
                            pz_characters::character::player::PlayerUpdateStep::TimedActions => {
                                note_pressed(&p, input);
                                pz_lua_api::timed_actions::update(&mut lua.thread, &p);
                                self.walk_as_asked(&p, sim);
                                let IsoWorld { sprites, states_runtime, models, floor_world, zombies, pathfind, .. } = self;
                                if let Some(sprites) = sprites.as_mut() {
                                    let models = LentModels::lend(models.as_mut());
                                    let result = with_states_characters_and_path(sprites, states_runtime, models, sim, floor_world.as_ref(), Some(zombies), pathfind.as_mut(), None, |w| {
                                        pz_lua_api::bind_states::with_state_registry(|_| {
                                            let chars = chars.borrow();
                                            let mut cx = StateCx::new(&sm, &chars, &player_sim, w);
                                            let result = p.borrow_mut().update_player_after_actions(&mut u, &mut cx);
                                            (cx.state_result(), result)
                                        })
                                    });
                                    match result {
                                        Some((Err(error), _)) => return self.finish_state_host_fault(
                                            lua, Some(&p), sim, std::mem::take(&mut u.events), error,
                                        ),
                                        Some((Ok(()), Err(error))) => self.log_update_error(format!("IsoPlayer.update: {error}")),
                                        _ => (),
                                    }
                                }
                                p.borrow_mut().grow_hair(&pz_lua_api::bind_appearance::shared_population().borrow(), sim);
                                fire_player_events(lua, &p, std::mem::take(&mut u.events));
                                break;
                            }
                            pz_characters::character::player::PlayerUpdateStep::Done => break,
                        }
                    }
                    Some(Err(error)) => {
                        return self.finish_state_host_fault(
                            lua,
                            Some(&p),
                            sim,
                            std::mem::take(&mut u.events),
                            error,
                        )
                    }
                    Some(Ok(Err(e))) => {
                        self.log_update_error(format!("IsoPlayer.update: {e}"));
                        break;
                    }
                    None => break,
                }
            }
            self.fire_sim_events(lua, Some(&p), sim);
            if died {
                self.player_becomes_corpse(lua, sim, &p);
            }
            // `IsoGameCharacter.updateTextObjects` queued the chat element's
            // lines; run them and their Lua events.
            if let Err(e) = pz_lua_api::chat::characters::flush_chat(&p) {
                self.log_update_error(format!("ChatElement: {e:?}"));
            }
            pz_lua_api::chat::fire_pending_events(&mut lua.thread);
        }
        input.write_back();
        if self.sprites.is_none() {
            return Ok(());
        }
        // Each zombie is out of the list while it updates; the others and
        // the lent players stay reachable by id.
        let turns = std::mem::take(&mut self.horde.turns_now);
        let mut go_on = Vec::with_capacity(turns.len());
        let players: Vec<LuaGameCharacterRef> = local_players().into_iter().flatten().collect();
        let lent = self.lend_players(&players);
        let IsoWorld {
            sprites,
            states_runtime,
            action_groups,
            zombies,
            models,
            floor_world,
            pathfind,
            regions,
            heat_sources,
            hearths,
            horde,
            zombie_sounds,
            ..
        } = self;
        let mut dying = Vec::new();
        let errors = sprites.as_mut().and_then(|sprites| with_states_characters_and_path(
            sprites,
            states_runtime,
            LentModels::lend(models.as_mut()),
            sim,
            floor_world.as_ref(),
            Some(zombies),
            pathfind.as_mut(),
            None,
            |w| {
                pz_lua_api::bind_states::with_state_registry(|reg| {
                    let chars = chars.borrow();
                    let mut errors = Vec::new();
                    let started = std::time::Instant::now();
                    for (i, &(id, share)) in turns.iter().enumerate() {
                        expect_turns(w, &turns, i);
                        let Some(mut z) = StateWorld::<LuaItem>::take_character(w, id) else { continue };
                        sim.set_share(share);
                        let from = sim.events.borrow().len();
                        let ran = crate::guard::one_of_many("un zombi", || {
                            z.preupdate_zombie();
                            fill_square_environment(
                                &mut z,
                                w.cell,
                                w.meta,
                                Some(&*w.sprites),
                                regions.as_ref(),
                                Some(heat_sources),
                                hearths,
                                None,
                            )?;
                            z.update_ballistics_target(sim, &mut *w);
                            let mut cx = StateCx::new(&sm, &chars, sim, &mut *w);
                            let result = z.update_zombie(reg, action_groups, &mut cx);
                            cx.state_result()?;
                            crate::zombie_turns::only_thought(&mut z);
                            Ok::<_, pz_characters::character::state::StateFailure>(result)
                        });
                        let zombie_id = z.id;
                        if z.turn.share > 0.0 {
                            go_on.push((id, z.turn.share));
                        }
                        crate::zombie_sounds::listen(sim, from, &mut z, &mut zombie_sounds.noises);
                        StateWorld::<LuaItem>::put_character(w, z);
                        let Some(result) = ran.transpose()? else { continue };
                        if died_since(sim, from) {
                            dying.push(zombie_id);
                        }
                        if let Err(e) = result {
                            errors.push(format!("IsoZombie.update: {e}"));
                        }
                    }
                    horde.took(started.elapsed());
                    Ok::<_, pz_characters::character::state::StateFailure>(errors)
                })
            },
        ));
        sim.set_share(1.0);
        self.return_players(&players, lent);
        self.horde.turns_now = go_on;
        match errors {
            Some(Ok(errors)) => {
                for e in errors {
                    self.log_update_error(e);
                }
            }
            Some(Err(error)) => {
                return self.finish_state_host_fault(lua, None, sim, Vec::new(), error)
            }
            None => (),
        }
        self.fire_sim_events(lua, None, sim);
        self.zombies_become_corpses(lua, sim, dying)
    }

    /// Pushes apart the characters about to be in the same place, near the
    /// players: the move of this frame takes them there, walls permitting.
    fn keep_apart(&mut self, sim: &FrameSim) {
        use crate::contacts::{push_apart, Body, Touch};
        use pz_characters::character::context::SimContext;
        use pz_characters::character::states::ids;
        use crate::zombie_turns::NEAR;
        let players: Vec<LuaGameCharacterRef> = local_players().into_iter().flatten().collect();
        let mut bodies = Vec::new();
        let mut who = Vec::new();
        let mut eyes = Vec::new();
        for (n, p) in players.iter().enumerate() {
            let p = p.borrow();
            eyes.push((p.vars.x, p.vars.y));
            if p.is_dead() || p.path.vehicle.is_some() || !p.path.collidable || p.vars.on_floor || p.is_ghost_mode(sim) || p.vars.no_clip {
                continue;
            }
            bodies.push(Body { x: p.vars.next_x, y: p.vars.next_y, level: p.vars.z.floor() as i32, radius: 0.3, weight: 3.0, turn: 1.0 });
            who.push(-1 - n as i32);
        }
        let standing = bodies.len();
        // SAFETY: plain values of each are read.
        let body = |_, z: *const LuaGameCharacter| unsafe {
            let v = &(*z).vars;
            if !eyes.iter().any(|e| (e.0 - v.x).abs() < NEAR && (e.1 - v.y).abs() < NEAR) {
                return None;
            }
            let z = &*z;
            if !z.is_zombie()
                || v.on_floor
                || v.crawling
                || z.is_dead()
                || !z.path.collidable
                || v.no_clip
                || [ids::CLIMB_OVER_FENCE, ids::CLIMB_THROUGH_WINDOW, ids::ZOMBIE_SITTING, ids::ZOMBIE_FALL_DOWN]
                    .iter()
                    .any(|s| z.is_current_state_id(*s))
            {
                return None;
            }
            // One that waits is in the way, but it moves when its turn comes.
            let (x, y) = if z.turn.share > 0.0 { (v.next_x, v.next_y) } else { (v.x, v.y) };
            Some(Body { x, y, level: v.z.floor() as i32, radius: z.zombie.width, weight: 1.0, turn: z.turn.share })
        };
        let near = self.horde.may_touch(&self.zombies, bodies.iter().map(|b| (b.x, b.y)));
        let mut found = Vec::new();
        // SAFETY: as `body` says.
        unsafe { pz_jobs::gather_some(&self.zombies, &near, LuaGameCharacter::BODY, &mut found, body) };
        for (i, body) in near.iter().zip(found).filter_map(|(i, b)| Some((*i, b?))) {
            bodies.push(body);
            who.push(i as i32);
        }
        if bodies.len() < 2 {
            return;
        }
        let IsoWorld { sprites, states_runtime, models, floor_world, .. } = self;
        let Some(sprites) = sprites.as_mut() else { return };
        let mut run_into: Vec<Touch> = Vec::new();
        let ticks = SimContext::thirty_fps_multiplier(sim);
        let pushes = with_states(sprites, states_runtime, models.as_mut(), sim, floor_world.as_ref(), |w| {
            push_apart(&bodies, ticks, |a, b| w.clear_step(a, b), |t| {
                if t.a < standing && t.b >= standing {
                    run_into.push(t);
                }
            })
        });
        let Some(pushes) = pushes else { return };
        for ((dx, dy), who) in pushes.into_iter().zip(&who) {
            if (dx, dy) == (0.0, 0.0) {
                continue;
            }
            let push = |c: &mut LuaGameCharacter| {
                c.vars.next_x += dx;
                c.vars.next_y += dy;
            };
            match usize::try_from(*who) {
                Ok(i) => push(&mut self.zombies[i]),
                Err(_) => push(&mut players[(-1 - who) as usize].borrow_mut()),
            }
        }
        for t in run_into {
            let zombie = &mut self.zombies[who[t.b] as usize];
            run_into_zombie(&mut players[(-1 - who[t.a]) as usize].borrow_mut(), zombie, sim);
        }
    }

    /// `MovingObjectUpdateScheduler.postupdate()`: `IsoPlayer.postupdate`
    /// and `IsoZombie.postupdate` (the move and its collisions, the action
    /// context).
    pub(crate) fn postupdate_characters(&mut self, lua: &mut LuaManager, sim: &FrameSim) -> pz_characters::character::state::StateResult<()> {
        let sm = pz_lua_api::bind_registry::shared_script_manager();
        let chars = shared_characters();
        // Each player's events go to Lua with that player (its state
        // changes here can kill it: `PlayerFallDownState.enter`).
        for p in local_players().into_iter().flatten().filter(|p| !p.borrow().vars.died_body) {
            let prey = self.lend_prey();
            let IsoWorld { sprites, states_runtime, models, floor_world, zombies, pathfind, .. } = self;
            let from = sim.events.borrow().len();
            // With the zombies: a blow begins here, and it is a stomp if one
            // of them is on the floor. And with the paths: what someone bumps
            // into depends on where they are going.
            let result = sprites.as_mut().and_then(|sprites| with_states_characters_and_path(sprites, states_runtime, LentModels::lend(models.as_mut()), sim, floor_world.as_ref(), Some(zombies), pathfind.as_mut(), None, |w| {
                let chars = chars.borrow();
                pz_lua_api::bind_players::set_player_instance(Some(p.clone()));
                let mut cx = StateCx::new(&sm, &chars, sim, &mut *w);
                p.borrow_mut().postupdate_player(&mut cx);
                cx.state_result()
            }));
            self.return_prey(prey);
            let died = died_since(sim, from);
            if let Some(Err(error)) = result {
                return self.finish_state_host_fault(lua, Some(&p), sim, Vec::new(), error);
            }
            self.fire_sim_events(lua, Some(&p), sim);
            if died {
                self.player_becomes_corpse(lua, sim, &p);
            }
        }
        if self.sprites.is_none() {
            return Ok(());
        }
        let mut dying = Vec::new();
        // The zombies count themselves on the player they chase.
        let turns = self.horde.turns_of(&self.zombies);
        let players: Vec<LuaGameCharacterRef> = local_players().into_iter().flatten().collect();
        let lent = self.lend_players(&players);
        let IsoWorld { sprites, states_runtime, zombies, models, floor_world, horde, zombie_sounds, pathfind, .. } = self;
        let result = sprites.as_mut().and_then(|sprites| with_states_characters_and_path(
            sprites,
            states_runtime,
            LentModels::lend(models.as_mut()),
            sim,
            floor_world.as_ref(),
            Some(zombies),
            pathfind.as_mut(),
            None,
            |w| {
                let chars = chars.borrow();
                let started = std::time::Instant::now();
                for (i, &(id, share)) in turns.iter().enumerate() {
                    expect_turns(w, &turns, i);
                    let Some(mut z) = StateWorld::<LuaItem>::take_character(w, id) else { continue };
                    sim.set_share(share);
                    let from = sim.events.borrow().len();
                    let state = crate::guard::one_of_many("mover a un zombi", || {
                        let mut cx = StateCx::new(&sm, &chars, sim, &mut *w);
                        z.postupdate_zombie(&mut cx);
                        cx.state_result()
                    });
                    z.turn.runs = z.zombie.speed_type == 1;
                    z.turn.still = z.vars.target.is_none()
                        && z.zombie.bonus_spot_time <= 0.0
                        && z.is_current_state_id(pz_characters::character::states::ids::ZOMBIE_IDLE);
                    let zombie_id = z.id;
                    crate::zombie_sounds::listen(sim, from, &mut z, &mut zombie_sounds.noises);
                    StateWorld::<LuaItem>::put_character(w, z);
                    state.transpose()?;
                    if died_since(sim, from) {
                        dying.push(zombie_id);
                    }
                }
                horde.took(started.elapsed());
                Ok::<_, pz_characters::character::state::StateFailure>(())
            },
        ));
        sim.set_share(1.0);
        self.return_players(&players, lent);
        if let Some(Err(error)) = result {
            return self.finish_state_host_fault(lua, None, sim, Vec::new(), error);
        }
        self.fire_sim_events(lua, None, sim);
        self.zombies_become_corpses(lua, sim, dying)
    }

    /// Moves the local players' characters to the end of
    /// [`IsoWorld::zombies`], so that the zombies and `updateLOS` reach them
    /// by id as they do through the cell's object list. Their cells hold
    /// stand-ins until [`Self::return_players`]; returns the players' ids.
    pub(crate) fn lend_players(&mut self, players: &[LuaGameCharacterRef]) -> Vec<i32> {
        let sm = pz_lua_api::bind_registry::shared_script_manager();
        let mut ids = Vec::with_capacity(players.len());
        for p in players {
            let mut c = self.player_stand_ins.pop().unwrap_or_else(|| {
                Box::new(LuaGameCharacter::new(&sm, pz_characters::character::CharacterKind::Zombie))
            });
            std::mem::swap(&mut *p.borrow_mut(), &mut *c);
            ids.push(c.id);
            self.zombies.push(c);
        }
        ids
    }

    /// Puts the players [`Self::lend_players`] lent back in their cells.
    pub(crate) fn return_players(&mut self, players: &[LuaGameCharacterRef], ids: Vec<i32>) {
        for (p, id) in players.iter().zip(ids).rev() {
            let Some(i) = self.zombies.iter().rposition(|c| c.id == id) else {
                self.log_update_error(format!("IsoPlayer {id} left the character list while it was lent"));
                continue;
            };
            let mut c = self.zombies.remove(i);
            std::mem::swap(&mut *p.borrow_mut(), &mut *c);
            self.player_stand_ins.push(c);
        }
    }

    /// `IsoPlayer.updateLOS()` for the local player `p`, with the local
    /// players lent to the character list.
    fn update_player_los(
        &mut self,
        p: &LuaGameCharacterRef,
        sim: &FrameSim,
        player_sim: &crate::sim::PlayerSim<'_>,
    ) -> pz_characters::character::state::StateResult<()> {
        let id = p.borrow().id;
        let players: Vec<LuaGameCharacterRef> = local_players().into_iter().flatten().collect();
        let sm = pz_lua_api::bind_registry::shared_script_manager();
        let chars = shared_characters();
        let prey = self.lend_prey();
        let lent = self.lend_players(&players);
        let IsoWorld { sprites, states_runtime, zombies, models, floor_world, .. } = self;
        let result = sprites.as_mut().and_then(|sprites| with_states_and_characters(
            sprites,
            states_runtime,
            models.as_mut(),
            sim,
            floor_world.as_ref(),
            Some(zombies),
            |w| {
                let chars = chars.borrow();
                let mut cx = StateCx::<LuaItem>::new(&sm, &chars, player_sim, w);
                let result = pz_characters::character::player::los::update_player_los(id, &mut cx);
                (cx.state_result(), result)
            },
        ));
        self.return_players(&players, lent);
        self.return_prey(prey);
        match result {
            Some((Err(error), _)) => return Err(error),
            Some((Ok(()), Err(e))) => self.log_update_error(format!("IsoPlayer.updateLOS: {e}")),
            _ => (),
        }
        Ok(())
    }

    /// `updateThread()`.
    fn update_thread(&mut self, sim: &FrameSim) -> pz_characters::character::state::StateResult<()> {
        // TODO(port): `updateBuildings` (`IsoBuilding.update`),
        // `AddCoopPlayer`,
        // `IsoPlayer.UpdateRemovedEmitters`.
        let (multiplier, wind_tick_final) = {
            let gt = sim.game_time.borrow();
            let mult = gt.get_multiplier(&pz_lua_api::bind_climate::LuaClimateContext::new());
            (mult, gt.climate.wind_tick_final)
        };
        self.states_runtime.update_door_hits(multiplier, &mut self.rand);
        self.render_effects.borrow_mut().update(
            multiplier,
            wind_tick_final,
            sim.calendar_millis,
            &mut self.rand,
        );
        self.update_dbs(sim)?;
        // TODO(port): `AnimalZones.updateVirtualAnimals`,
        // `AnimalTracksDefinitions.loadTracksDefinitions`.
        Ok(())
    }

    /// `updateDBs()`: `PlayerDB.updateMain()` when there is a `PlayerDB`.
    /// The exceptions it throws are logged; a port failure stops the frame.
    fn update_dbs(&mut self, sim: &FrameSim) -> pz_characters::character::state::StateResult<()> {
        let Some(db) = self.player_db.as_mut() else { return Ok(()) };
        if !db.update_main_due(pz_lua_api::player_db::current_time_millis()) {
            return Ok(());
        }
        // `savePlayersAsync()`. TODO(port): `VehiclesDB2.setForceSave()`
        // and `VehiclesDB2.updateMain()`: `VehiclesDB2` is not ported.
        use pz_characters::character::save::CharacterPersistenceError as E;
        match self.save_local_players(sim, "PlayerDB.savePlayersAsync") {
            Ok(()) => Ok(()),
            Err(E::Host(h)) => Err(h.into()),
            Err(E::Item(pz_inventory::item_texture::ItemPersistenceError::Host(h))) => Err(h.into()),
            Err(e) => {
                self.log_exception(format!("PlayerDB.updateMain: {e}"));
                Ok(())
            }
        }
    }

    /// `chr.getEmitter().playSound(name)` of a player or a zombie.
    fn character_sound(&mut self, actor: Option<&LuaGameCharacterRef>, id: i32, name: &str) {
        let player = actor
            .filter(|p| p.borrow().id == id)
            .cloned()
            .or_else(|| local_players().into_iter().flatten().find(|p| p.borrow().id == id));
        if let Some(player) = player {
            let event = SimEvent::PlaySound(name.into());
            if let Err(e) = pz_lua_api::bind_eat::apply_audio_event(&player, &event) {
                self.log_update_error(format!("playSound({name}): {e}"));
            }
            return;
        }
        if let Some(z) = self.zombies.iter().find(|z| z.id == id) {
            let at = [z.vars.x, z.vars.y, z.vars.z];
            pz_lua_api::bind_audio::sound_system().borrow_mut().play_world_clip(name, at, true);
            return;
        }
        if let Some(a) = live_animals::current().and_then(|live| live.by_id(id)) {
            let at = [a.borrow().vars.x, a.borrow().vars.y, a.borrow().vars.z];
            pz_lua_api::bind_audio::sound_system().borrow_mut().play_world_clip(name, at, true);
        }
    }

    /// What Lua hears of a thing that left its square while nothing of it
    /// could run.
    fn object_left_square(
        &mut self,
        lua: &mut LuaManager,
        square: (i32, i32, i32),
        object: &pz_world::IsoObjectRef,
        destroyed: bool,
    ) {
        let events = lua.events.clone();
        let thread = &mut lua.thread;
        let told = pz_lua_api::world_actions::object_left_square(square, object, destroyed, |name, args| {
            events.trigger(thread, name, args);
        });
        if let Err(e) = told {
            self.log_update_error(format!("OnTileRemoved: {e}"));
        }
    }

    /// `building.forceAwake()`.
    fn wake_sleepers(&mut self, building: pz_world::BuildingIdx) {
        for p in local_players().into_iter().flatten() {
            let at = {
                let p = p.borrow();
                if !p.asleep {
                    continue;
                }
                p.path.current_square
            };
            let inside = at.is_some_and(|(x, y, z)| {
                with_world(|w| {
                    let sq = w.cell.as_ref()?.get_grid_square(x, y, z)?;
                    let sq = sq.borrow();
                    sq.room_def(w.meta_grid.as_ref()?).and_then(|r| r.building)
                }) == Some(building)
            });
            if inside {
                p.borrow_mut().force_awake();
            }
        }
    }

    /// `OnWeaponHitThumpable(chr, weapon, object)`.
    fn thumpable_was_hit(
        &mut self,
        lua: &mut LuaManager,
        actor: Option<&LuaGameCharacterRef>,
        id: i32,
        (x, y, z): (i32, i32, i32),
        object: u32,
    ) {
        if lua.events.callbacks("OnWeaponHitThumpable") == 0 {
            return;
        }
        let object = with_world(|w| {
            let sq = w.cell.as_ref()?.get_grid_square(x, y, z)?;
            let sq = sq.borrow();
            let i = sq.object_index(object)?;
            Some(sq.objects[i].ref_handle())
        });
        let actor = actor.filter(|p| p.borrow().id == id);
        let held = actor.and_then(|p| p.borrow().items.primary_hand_item());
        let weapon = held.map(|i| pz_lua_api::bind_items::item_value(&i)).unwrap_or_default();
        let actor = actor.map_or(Value::Nil, character_value);
        let Some(object) = object else { return };
        match pz_lua_api::bind_world::square_queries::square_object_value(&object, (x, y, z)) {
            Ok(value) => {
                lua.trigger_event("OnWeaponHitThumpable", &[actor, weapon, value]);
            }
            Err(e) => self.log_update_error(format!("OnWeaponHitThumpable: {e}")),
        }
    }

    /// A fence that gives way: the ones who pushed it fall with it, the
    /// ones under it are knocked down.
    fn fence_fell(&mut self, (fx, fy, _): (i32, i32, i32), trip: &[i32], crush: &[i32]) {
        let fence = (fx as f32 + 0.5, fy as f32 + 0.5);
        // Whether someone looks at the fence.
        let faces = |x: f32, y: f32, (dx, dy): (f32, f32)| (fence.0 - x) * dx + (fence.1 - y) * dy >= 0.0;
        for z in &mut self.zombies {
            let (tripped, crushed) = (trip.contains(&z.id), crush.contains(&z.id));
            if !(tripped || crushed) || z.vars.on_floor || z.is_dead() {
                continue;
            }
            let looking = faces(z.vars.x, z.vars.y, (z.vars.forward_x, z.vars.forward_y));
            if !crushed && !looking {
                continue;
            }
            z.vars.on_floor = true;
            z.environment.fall_on_front = if crushed { !looking } else { true };
            z.vars.hit_reaction = "Floor".into();
        }
        for p in local_players().into_iter().flatten() {
            let mut p = p.borrow_mut();
            if !crush.contains(&p.id) || p.is_dead() || p.path.vehicle.is_some() {
                continue;
            }
            let looking = faces(p.vars.x, p.vars.y, (p.vars.forward_x, p.vars.forward_y));
            p.set_bump_type("stagger");
            p.set_var_bool("BumpDone", false);
            p.set_var_bool("BumpFall", true);
            p.set_var_str("BumpFallType", if looking { "pushedFront" } else { "pushedBehind" });
            p.report_event("wasBumped");
        }
    }

    fn interaction_noise(&mut self, lua: &mut LuaManager, request: pz_world_states::WorldSoundRequest, kind: NoiseKind) {
        let (source, receiver) = if let Some(id) = request.source {
            if let Some(player) = local_players().into_iter().flatten().find(|p| p.borrow().id == id) {
                let source = player.borrow().sound_source();
                (Some(source), Some(character_value(&player)))
            } else if let Some(zombie) = self.zombies.iter().find(|z| z.id == id) {
                // Real zombies currently have no persistent Lua userdata.
                (Some(zombie.sound_source()), None)
            } else {
                self.log_update_error(format!("WorldSoundManager.addSound: missing character {id}"));
                return;
            }
        } else {
            (None, Some(Value::Nil))
        };

        let request = request.with_source(source);
        let result = if let Some(receiver) = receiver {
            pz_lua_api::bind_zombie::emit_world_sound(&mut lua.thread, request, receiver, kind)
        } else {
            if lua.events.callbacks("OnWorldSound") > 0 {
                self.log_update_error("unsupported: OnWorldSound for a zombie without Lua userdata".into());
            }
            pz_lua_api::bind_zombie::register_world_sound(request, kind)
        };
        if let Err(error) = result {
            self.log_update_error(format!("WorldSoundManager.addSound: {error}"));
        }
    }

    /// The simulation's side effects for Lua (`LuaEventManager.triggerEvent`
    /// from inside the character code), with `chr` as the character.
    pub(crate) fn fire_sim_events(
        &mut self,
        lua: &mut LuaManager,
        chr: Option<&LuaGameCharacterRef>,
        sim: &FrameSim,
    ) {
        let who = chr.map(character_value).unwrap_or_default();
        for e in sim.take_events() {
            let cv = who.clone();
            if let Some(actor) = chr {
                match pz_lua_api::bind_eat::apply_audio_event(actor, &e) {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(error) => { eprintln!("ERROR: character audio: {error}"); continue; }
                }
            }
            match e {
                SimEvent::MusicIntensityEvent(id) => {
                    if let Some(p) = chr {
                        let p = p.borrow();
                        pz_lua_api::bind_audio::intensity_config().borrow()
                            .trigger(Some(id), &p.player.music_intensity_events);
                    }
                }
                SimEvent::AddSound { radius, volume } | SimEvent::SneezeCoughSound { radius, volume } => {
                    if let Some(actor) = chr {
                        let request = actor.borrow().world_sound_request(radius, volume, false);
                        self.interaction_noise(lua, request, NoiseKind::Once);
                    }
                }
                SimEvent::FootstepNoise(request) => self.interaction_noise(lua, request, NoiseKind::LocalFootstep),
                SimEvent::InteractionNoise(request) => self.interaction_noise(lua, request, NoiseKind::Once),
                SimEvent::PositionedSound { name, square: (x, y, z) } => {
                    pz_lua_api::bind_audio::sound_system().borrow_mut().play_world_clip(&name,
                        [x as f32 + 0.5, y as f32 + 0.5, z as f32], true);
                }
                SimEvent::RoomAlarm(room) => {
                    if let Err(error) = pz_lua_api::bind_world::power::trigger_room_alarm(room) {
                        self.log_update_error(format!("AmbientStreamManager.doAlarm: {error}"));
                    }
                }
                SimEvent::WindowToggled { actor, window } => {
                    let player = chr.filter(|p| p.borrow().id == actor).cloned()
                        .or_else(|| local_players().into_iter().flatten().find(|p| p.borrow().id == actor));
                    lua.trigger_event("OnContainerUpdate", &[]);
                    if let Some(player) = player {
                        if let Err(error) = pz_lua_api::bind_climb::window_music(&player, &window) {
                            self.log_update_error(format!("IsoWindow.ToggleWindow: {error}"));
                        }
                    }
                }
                SimEvent::ContainerUpdate => {
                    lua.trigger_event("OnContainerUpdate", &[]);
                }
                SimEvent::CharacterSound { chr: id, name } => self.character_sound(chr, id, &name),
                SimEvent::ObjectRemoved { square, object, destroyed } => {
                    self.object_left_square(lua, square, &object, destroyed);
                }
                SimEvent::ForceAwake(building) => self.wake_sleepers(building),
                SimEvent::WeaponHitThumpable { chr: id, square, object } => {
                    self.thumpable_was_hit(lua, chr, id, square, object);
                }
                SimEvent::FenceCollapsed { fence, trip, crush } => self.fence_fell(fence, &trip, &crush),
                SimEvent::GlobalObjectCall { system, method, square } => {
                    if let Err(e) = call_global_object(lua, system, method, square) {
                        self.log_update_error(format!("{system}.{method}: {e}"));
                    }
                }
                SimEvent::PlayerGetDamage { kind, amount } if chr.is_some() => {
                    lua.trigger_event(
                        "OnPlayerGetDamage",
                        &[cv.clone(), Value::str(kind), Value::Num(f64::from(amount))],
                    );
                }
                SimEvent::ForceStopAction if chr.is_some() => {
                    pz_lua_api::timed_actions::force_stop(chr.unwrap());
                }
                SimEvent::StopAllActionQueue if chr.is_some() => {
                    pz_lua_api::timed_actions::cancel(&mut lua.thread, chr.unwrap(), "");
                }
                // `IsoZombie.onKilled`: `OnZombieDead`, then `DoDeath` ->
                // `OnDeath` -> `OnCharacterDeath`, each with the killed
                // character (the rest of `DoDeath` is the character's, after
                // this event). The event does not name it in `chr` (a
                // player's swing raises it with the player as `chr`).
                SimEvent::Killed { victim, .. } => {
                    // `IsoZombie.onKilled`: `DoZombieInventory()` first. A
                    // player's `onKilled` raises its events itself
                    // (`SimEvent::CharacterDeath`, `SimEvent::PlayerDeath`).
                    let Some(z) = self.zombies.iter_mut().find(|z| z.id == victim) else {
                        continue;
                    };
                    if let Err(e) = pz_lua_api::zombie_inventory::do_zombie_inventory(&mut lua.thread, z) {
                        self.log_update_error(format!("IsoZombie.DoZombieInventory: {e}"));
                    }
                    pz_lua_api::zombies_at_hand::with(&mut self.zombies, || {
                        let Some(z) = pz_lua_api::zombies_at_hand::by_id(victim) else { return };
                        lua.trigger_event("OnZombieDead", std::slice::from_ref(&z));
                        lua.trigger_event("OnCharacterDeath", &[z]);
                    });
                }
                // `OnWeaponHitCharacter(wielder, target, weapon, damage)` and
                // `OnWeaponHitXp(wielder, weapon, target, damage, 1)`: the
                // second is what gives combat experience.
                SimEvent::WeaponHitCharacter { target, damage, .. } if chr.is_some() => {
                    let weapon = weapon_in_hands(chr.unwrap());
                    self.with_character_value(target, |target| {
                        lua.trigger_event("OnWeaponHitCharacter", &[cv, target, weapon, Value::Num(f64::from(damage))]);
                    });
                }
                SimEvent::WeaponHitTree if chr.is_some() => {
                    let weapon = weapon_in_hands(chr.unwrap());
                    lua.trigger_event("OnWeaponHitTree", &[cv, weapon]);
                }
                SimEvent::WeaponHitXp { target, damage } if chr.is_some() => {
                    let weapon = weapon_in_hands(chr.unwrap());
                    self.with_character_value(target, |target| {
                        let args = [cv, weapon, target, Value::Num(f64::from(damage)), Value::Num(1.0)];
                        lua.trigger_event("OnWeaponHitXp", &args);
                    });
                }
                SimEvent::SleepingEventWakeUp { fast_wakeup } if chr.is_some() => {
                    pz_lua_api::bind_character_sim::sleeping_event_wake_up_ui(chr.unwrap(), fast_wakeup);
                }
                // `chr.splatBloodFloorBig()`: a big floor splat under the
                // character, `Rand.Next(20)` drawn here (after the rest of
                // the character's update, not in its order).
                // TODO(port): characters other than zombies.
                SimEvent::CharacterSplatBloodFloorBig { chr } => {
                    let Some(z) = self.zombies.iter().find(|z| z.id == chr) else {
                        continue;
                    };
                    let (x, y, zz) = (z.vars.x, z.vars.y, z.vars.z);
                    let current = z.path.current_square;
                    if let Err(e) = self.splat_blood_floor_big(current, x, y, zz) {
                        self.log_update_error(format!("IsoGameCharacter.splatBloodFloorBig: {e:?}"));
                    }
                }
                // `IsoGameCharacter.OnDeath()` of a player.
                SimEvent::CharacterDeath if chr.is_some() => {
                    lua.trigger_event("OnCharacterDeath", std::slice::from_ref(&cv));
                }
                SimEvent::FadeIn(seconds) => {
                    pz_ui::with_ui(|m| m.fade(f64::from(seconds), false));
                }
                SimEvent::LevelPerk { perk, level, increased } if chr.is_some() => {
                    let pv = pz_lua_api::bind_skills::perk_value(Some(&perk));
                    lua.trigger_event(
                        "LevelPerk",
                        &[cv.clone(), pv, Value::Num(f64::from(level)), Value::Bool(increased)],
                    );
                }
                SimEvent::LogLevelPerk { perk, level } if chr.is_some() => {
                    let pv = pz_lua_api::bind_skills::perk_value(Some(&perk));
                    lua.trigger_event(
                        "LogLevelPerk",
                        &[cv.clone(), pv, Value::Num(f64::from(level)), Value::Bool(false)],
                    );
                }
                SimEvent::AddXp { perk, amount } if chr.is_some() => {
                    let pv = pz_lua_api::bind_skills::perk_value(Some(&perk));
                    lua.trigger_event(
                        "AddXP",
                        &[cv.clone(), pv, Value::Num(f64::from(amount))],
                    );
                }
                SimEvent::GainExperienceLevelSound => {
                    if let Some(actor) = chr {
                        let (x, y, z) = {
                            let c = actor.borrow();
                            (c.vars.x, c.vars.y, c.vars.z)
                        };
                        pz_lua_api::bind_audio::sound_system()
                            .borrow_mut()
                            .play_world_clip("GainExperienceLevel", [x, y, z], true);
                    }
                }
                SimEvent::MoodleWiggle(moodle) => {
                    let idx = chr
                        .map(|c| c.borrow().player.player_index.max(0) as usize)
                        .unwrap_or(0);
                    pz_lua_api::hud::wiggle_moodle(idx, &moodle.name);
                }
                SimEvent::ClothingUpdated if chr.is_some() => {
                    lua.trigger_event("OnClothingUpdated", std::slice::from_ref(&cv));
                }
                SimEvent::AiStateChange { current, previous } if chr.is_some() => {
                    let (cur_v, prev_v) = pz_lua_api::bind_states::with_state_registry(|reg| {
                        (
                            pz_lua_api::bind_states::state_value(
                                current.and_then(|id| reg.get(id.0)),
                            ),
                            pz_lua_api::bind_states::state_value(
                                previous.and_then(|id| reg.get(id.0)),
                            ),
                        )
                    });
                    lua.trigger_event("OnAIStateChange", &[cv.clone(), cur_v, prev_v]);
                }
                SimEvent::WorldSound { radius, volume } => {
                    if let Some(actor) = chr {
                        let ghost = actor.borrow().is_ghost_mode(sim);
                        if !ghost {
                            let request = actor.borrow().world_sound_request(radius, volume, false);
                            self.interaction_noise(lua, request, NoiseKind::Once);
                        }
                    }
                }
                // `addBlood`, `addHole`, `addHoleFromZombieAttacks`: the
                // stains and tears of a wound on the clothes.
                SimEvent::AddBlood { part, scratched, bitten, all_layers } => {
                    if let Some(actor) = chr {
                        let sm = pz_lua_api::bind_registry::shared_script_manager();
                        let part = usize::try_from(part).ok();
                        actor.borrow_mut().add_blood_part(&sm, sim, part, scratched, bitten, all_layers);
                    }
                }
                SimEvent::AddHole { part, all_layers } => {
                    if let (Some(actor), Ok(part)) = (chr, usize::try_from(part)) {
                        let sm = pz_lua_api::bind_registry::shared_script_manager();
                        actor.borrow_mut().add_hole_at(&sm, sim, part, all_layers);
                    }
                }
                SimEvent::AddHoleFromZombieAttacks { part, scratch_or_bite } => {
                    if let (Some(actor), Ok(part)) = (chr, usize::try_from(part)) {
                        let sm = pz_lua_api::bind_registry::shared_script_manager();
                        actor.borrow_mut().items.add_hole_from_zombie_attacks(&sm, sim, part, scratch_or_bite);
                    }
                }
                // `HaloTextHelper.addGoodText` / `addTextWithArrow`.
                SimEvent::Halo(note) => {
                    if let Some(actor) = chr {
                        pz_lua_api::bind_halo_text::simulation_note(actor, &note);
                    }
                }
                SimEvent::AddBloodSplat { kind } => {
                    if let Some(actor) = chr {
                        let (current, x, y, zz) = {
                            let c = actor.borrow();
                            (c.path.current_square, c.vars.x, c.vars.y, c.vars.z)
                        };
                        if let Err(e) = self.splat_blood_floor_kind(current, x, y, zz, kind) {
                            self.log_update_error(format!("IsoGameCharacter.splatBloodFloor: {e:?}"));
                        }
                    }
                }
                SimEvent::WeaponSwing if chr.is_some() => {
                    let wv = weapon_in_hands(chr.unwrap());
                    lua.trigger_event("OnWeaponSwing", &[cv.clone(), wv]);
                }
                SimEvent::WeaponSwingHitPoint if chr.is_some() => {
                    let wv = weapon_in_hands(chr.unwrap());
                    lua.trigger_event("OnWeaponSwingHitPoint", &[cv.clone(), wv]);
                }
                SimEvent::PlayerAttackFinished if chr.is_some() => {
                    let wv = weapon_in_hands(chr.unwrap());
                    lua.trigger_event("OnPlayerAttackFinished", &[cv.clone(), wv]);
                }
                SimEvent::SwingSound(name) => {
                    if let Some(actor) = chr {
                        let _ = pz_lua_api::bind_eat::apply_audio_event(
                            actor,
                            &SimEvent::PlaySound(name),
                        );
                    }
                }
                SimEvent::ItemFall(item) => {
                    let iv = pz_lua_api::bind_items::item_value(&item);
                    lua.trigger_event("onItemFall", &[iv]);
                }
                SimEvent::SetGameSpeed(speed) => {
                    pz_lua_api::hud::set_game_speed(speed);
                    if speed == 1 {
                        sim.game_time.borrow_mut().multiplier = 1.0;
                    }
                }
                SimEvent::CombatStatistic { name, value } => {
                    // StatisticType::Player (0), StatisticCategory::Combat (1).
                    self.statistics.increment(0, 1, name, value);
                }
                SimEvent::ReanimateTimer { chr: target_id, value } => {
                    if let Some(z) = self.zombies.iter_mut().find(|z| z.id == target_id) {
                        z.vars.reanimate_timer = value;
                    } else if let Some(p) = local_players()
                        .into_iter()
                        .flatten()
                        .find(|p| p.borrow().id == target_id)
                    {
                        p.borrow_mut().vars.reanimate_timer = value;
                    }
                }
                SimEvent::BloodSplatterSound { chr: target_id } => {
                    let pos = self
                        .zombies
                        .iter()
                        .find(|z| z.id == target_id)
                        .map(|z| [z.vars.x, z.vars.y, z.vars.z])
                        .or_else(|| {
                            local_players()
                                .into_iter()
                                .flatten()
                                .find(|p| p.borrow().id == target_id)
                                .map(|p| {
                                    let b = p.borrow();
                                    [b.vars.x, b.vars.y, b.vars.z]
                                })
                        });
                    if let Some(pos) = pos {
                        pz_lua_api::bind_audio::sound_system()
                            .borrow_mut()
                            .play_world_clip("BloodSplatter", pos, true);
                    }
                }
                SimEvent::BulletHitSound { chr: target_id, sound, hollow } => {
                    let pos = self
                        .zombies
                        .iter()
                        .find(|z| z.id == target_id)
                        .map(|z| [z.vars.x, z.vars.y, z.vars.z])
                        .or_else(|| {
                            local_players()
                                .into_iter()
                                .flatten()
                                .find(|p| p.borrow().id == target_id)
                                .map(|p| {
                                    let b = p.borrow();
                                    [b.vars.x, b.vars.y, b.vars.z]
                                })
                        });
                    if let Some(pos) = pos {
                        let ss = pz_lua_api::bind_audio::sound_system();
                        let mut ss = ss.borrow_mut();
                        ss.with_world_emitters(|pool, ctx| {
                            let em = pool.get_free();
                            let mut e = em.borrow_mut();
                            e.set_pos(pos[0], pos[1], pos[2]);
                            let h = e.play_sound_impl(
                                &sound,
                                pz_sound::emitter::ParentObject::None,
                                ctx,
                            );
                            let surface = if hollow { 1.0 } else { 0.0 };
                            e.set_parameter_value_by_name(h, "BulletHitSurface", surface, ctx);
                        });
                    }
                }
                SimEvent::Error(msg) => {
                    self.log_update_error(msg);
                }
                // The rest of `IsoPlayer.OnDeath()`: `forceAwake()`,
                // `OnPlayerDeath` for a local player (opens `ISPostDeathUI`),
                // and `PlayerDied` music once all players are dead.
                // TODO(port): leaving the vehicle, `removeSaveFile()`,
                // `getMoodles().Update()` and `getCell().setDrag(null, index)`.
                SimEvent::PlayerDeath { local } if chr.is_some() => {
                    chr.unwrap().borrow_mut().asleep = false;
                    if local {
                        lua.trigger_event("OnPlayerDeath", std::slice::from_ref(&cv));
                        let all_dead = local_players()
                            .iter()
                            .flatten()
                            .all(|p| p.borrow().is_dead());
                        if all_dead {
                            pz_lua_api::bind_audio::sound_system()
                                .borrow_mut()
                                .with(|m, _| m.set_music_state("PlayerDied"));
                        }
                    }
                }
                // `IsoGameCharacter.createFallingItem(item)`: drop a worn item
                // that fell off (e.g. helmet/hat on fall or head hit) onto the
                // solid floor beneath the character.
                SimEvent::FallingItem(item) => {
                    let pos = chr.map(|p| {
                        let c = p.borrow();
                        c.path.current_square.unwrap_or((
                            c.vars.x.floor() as i32,
                            c.vars.y.floor() as i32,
                            c.vars.z.floor() as i32,
                        ))
                    });
                    if let (Some((x, y, z)), Some(floor)) = (pos, self.floor_world.clone()) {
                        use pz_inventory::floor_drop::FloorWorld;
                        if let Ok(mut floor) = floor.try_borrow_mut() {
                            match floor.solid_floor_ref_at(x, y, z) {
                                Ok(Some(sq)) => {
                                    if let Err(e) =
                                        pz_inventory::floor_drop::drop_on_floor(&mut *floor, &sq, &item)
                                    {
                                        self.log_update_error(format!(
                                            "IsoGameCharacter.createFallingItem: {e:?}"
                                        ));
                                    }
                                }
                                Ok(None) => {}
                                Err(e) => self.log_update_error(format!(
                                    "IsoGameCharacter.createFallingItem: {e:?}"
                                )),
                            }
                        }
                    }
                }
                // `PersistentOutfits.instance.setFallenHat(chr, true)`.
                SimEvent::FallenHat => {
                    if let Some(p) = chr {
                        let mut c = p.borrow_mut();
                        c.zombie.persistent_outfit_id =
                            pz_characters::population::persistent_outfits::PersistentOutfits::with_fallen_hat(
                                c.zombie.persistent_outfit_id,
                                true,
                            );
                    }
                }
                // TODO(port): remaining visual/network `SimEvent`s (
                // Giblet, MuzzleFlash, BulletTracer, ReticleMode).
                _ => {}
            }
        }
    }

    /// Runs `f` with the Lua object of character `id`: a player, an animal,
    /// or a zombie put at hand for the call.
    fn with_character_value(&mut self, id: i32, f: impl FnOnce(Value)) {
        let player = local_players().into_iter().flatten().find(|p| p.try_borrow().is_ok_and(|p| p.id == id));
        let other = player.or_else(|| self.live_animals().and_then(|live| live.by_id(id)));
        if let Some(chr) = other {
            return f(character_value(&chr));
        }
        pz_lua_api::zombies_at_hand::with(&mut self.zombies, || {
            if let Some(z) = pz_lua_api::zombies_at_hand::by_id(id) {
                f(z);
            }
        });
    }

    /// `splatBloodFloorBig()` for a character at `(x, y, z)` on square
    /// `current`: `getCurrentSquare().getChunk().addBloodSplat(x, y, z,
    /// Rand.Next(20))`, nothing without a square or chunk. A kept splat
    /// goes to the renderer.
    fn splat_blood_floor_big(
        &mut self,
        current: Option<(i32, i32, i32)>,
        x: f32,
        y: f32,
        z: f32,
    ) -> HostResult<()> {
        let kind = pz_core::random::next(20);
        self.splat_blood_floor_kind(current, x, y, z, kind)
    }

    /// Adds a specific blood splat `kind` on `current`'s chunk and notifies the
    /// renderer when kept.
    fn splat_blood_floor_kind(
        &mut self,
        current: Option<(i32, i32, i32)>,
        x: f32,
        y: f32,
        z: f32,
        kind: i32,
    ) -> HostResult<()> {
        let Some((sx, sy, _)) = current else {
            return Ok(());
        };
        let (wx, wy) = (sx.div_euclid(8), sy.div_euclid(8));
        let Some(sprites) = self.sprites.clone() else {
            return Err(RuntimeHostError::Unsupported {
                operation: "actual splatBloodFloorBig sprite owner",
                kind: None,
            });
        };
        let world_age = {
            let time = pz_lua_api::bind_climate::shared_game_time();
            let time = time
                .try_borrow()
                .map_err(|_| RuntimeHostError::Borrowed("addBloodSplat GameTime"))?;
            time.world_age_hours()
        };
        let kept = pz_lua_api::bind_world::try_with_world(|w| {
            let Some(chunk) = w.cell.as_mut().and_then(|c| c.chunks.get_mut(&(wx, wy))) else {
                return Ok(None);
            };
            let sprites = sprites
                .try_borrow()
                .map_err(|_| RuntimeHostError::Borrowed("addBloodSplat sprite manager"))?;
            Ok(chunk
                .add_blood_splat(x, y, z, kind, world_age, |sq| sq.treat_as_solid_floor(&sprites))
                .map(|_| kind))
        })?;
        if let Some(kind) = kept {
            self.render_chunks.blood.push(crate::iso_world::BloodSplatAdded {
                wx,
                wy,
                x,
                y,
                z,
                kind,
                world_age: world_age as f32,
            });
        }
        Ok(())
    }

    /// The zombies Lua made since the last time join the others, and those
    /// it took off the world leave ([`pz_lua_api::lua_zombies`]).
    pub(crate) fn take_in_lua_zombies(&mut self) {
        let (made, gone) = pz_lua_api::lua_zombies::take();
        for cell in made {
            self.next_object_id = self.next_object_id.wrapping_add(1);
            self.zombies.extend(pz_lua_api::zombies_at_hand::adopt(&cell, self.next_object_id));
        }
        for id in gone {
            let Some(at) = self.zombies.iter().position(|z| z.id == id) else { continue };
            let mut z = self.zombies.remove(at);
            if let Some(mut bullet) = crate::world_vehicles::shared_bullet() {
                if let Some(mut target) = z.ballistics_target.take() {
                    target.release(z.id, Some(&mut bullet));
                }
            }
            z.clear_aggro_list();
            z.clear_path2();
        }
    }

    /// Runs `f`, which runs Lua, with the horde at hand and `self` out of
    /// reach: `getCell():getZombieList()` has everyone, and what `f` makes
    /// or removes is settled when it ends.
    pub(crate) fn with_zombies_at_hand<R>(world: Option<&mut Self>, f: impl FnOnce() -> R) -> R {
        let Some(world) = world else { return f() };
        let r = pz_lua_api::zombies_at_hand::with(&mut world.zombies, f);
        world.take_in_lua_zombies();
        r
    }

    /// `IsoGameCharacter.die()` for the zombies that raised it: `becomeCorpse()`
    /// (`new IsoDeadBody(zombie)`), which puts the corpse on its square and
    /// takes the zombie off the cell's zombie list (`removeFromWorld`). A
    /// zombie whose corpse cannot be made or placed stays in the world with
    /// its inventory.
    ///
    /// TODO(port): `dropHeldItems` (a zombie holding an item is reported
    /// as unsupported by [`GameCharacter::become_dead_body`]), the zombies
    /// near a player's corpse going to eat it, `invokeOnDiedListeners`.
    ///
    /// [`GameCharacter::become_dead_body`]: pz_characters::GameCharacter::become_dead_body
    pub(crate) fn zombies_become_corpses(
        &mut self,
        lua: &mut LuaManager,
        sim: &FrameSim,
        dying: Vec<i32>,
    ) -> pz_characters::character::state::StateResult<()> {
        if dying.is_empty() {
            return Ok(());
        }
        // `GameTime.getWorldAgeHours()`.
        let death_time = sim.world_age_hours as f32;
        let (placed, errors) = self.place_new_corpses(&dying, death_time);
        for e in errors {
            self.log_update_error(e);
        }
        if placed.is_empty() {
            return Ok(());
        }
        let sm = pz_lua_api::bind_registry::shared_script_manager();
        let chars = shared_characters();
        let IsoWorld {
            sprites,
            states_runtime,
            zombies,
            models,
            floor_world,
            ..
        } = self;
        let Some(states_sprites) = sprites.as_ref() else {
            return Ok(());
        };
        let result = with_states(
            states_sprites,
            states_runtime,
            models.as_mut(),
            sim,
            floor_world.as_ref(),
            |w| {
                let chars = chars.borrow();
                for (id, _) in &placed {
                    let Some(i) = zombies.iter().position(|z| z.id == *id) else {
                        continue;
                    };
                    // `chr.removeFromWorld()`: off the cell's zombie list.
                    let mut z = zombies.remove(i);
                    let mut cx = StateCx::new(&sm, &chars, sim, &mut *w);
                    z.zombie_remove_from_world(&mut cx);
                    cx.state_result()?;
                }
                Ok::<_, pz_characters::character::state::StateFailure>(())
            },
        );
        if let Some(Err(error)) = result {
            return self.finish_state_host_fault(lua, None, sim, Vec::new(), error);
        }
        for body in placed.iter().filter_map(|(_, body)| body.as_ref()) {
            // `IsoDeadBody(chr, false, true)`: both with the body.
            let body = pz_lua_api::bind_dead_body::dead_body_value(body);
            lua.trigger_event("OnContainerUpdate", std::slice::from_ref(&body));
            lua.trigger_event("OnDeadBodySpawn", &[body]);
        }
        Ok(())
    }

    /// The corpse side of `new IsoDeadBody(chr)` for each dying zombie
    /// ([`pz_characters::GameCharacter::become_dead_body`] with
    /// [`pz_world::square_mutation::MutationEnv::place_new_corpse`]).
    /// Returns the characters whose corpse is on its square with the corpse
    /// (none when only `CorpseCount` failed), and the errors. A dying
    /// character is a zombie or a local player.
    pub(crate) fn place_new_corpses(
        &mut self,
        dying: &[i32],
        death_time: f32,
    ) -> (Vec<(i32, Option<pz_world::save::visual::DeadBodyRef>)>, Vec<String>) {
        let num_players = pz_lua_api::bind_players::num_players();
        let mut players: Vec<LuaGameCharacterRef> = local_players().into_iter().flatten().collect();
        players.extend(live_animals::current().iter().flat_map(|l| l.list()));
        let IsoWorld {
            door_tables,
            sprites,
            rand,
            regions,
            render,
            zombies,
            models,
            flies_sound,
            ..
        } = self;
        let (Some(sprites), Some(doors)) = (sprites.as_ref(), door_tables.as_ref()) else {
            return (Vec::new(), vec!["IsoDeadBody: corpses require sprites and door tables".into()]);
        };
        let mut sprites = sprites.borrow_mut();
        let water = sprites.tables.flag.water;
        let mut no_regions = None;
        let mut regions_guard = regions.as_ref().map(|r| r.borrow_mut());
        let regions = match regions_guard.as_mut() {
            Some(r) => &mut **r,
            None => no_regions.get_or_insert_with(|| IsoRegions::new(0)),
        };
        with_world(|w| {
            let (Some(meta), Some(cell)) = (w.meta_grid.as_ref(), w.cell.as_mut()) else {
                return (Vec::new(), vec!["IsoDeadBody: corpses require the live cell".into()]);
            };
            let mut hooks = pz_world::square_mutation::NoMutationHooks;
            let mut path = pz_world::square_mutation::NoMutationHooks;
            let mut no_render = pz_world::square_mutation::NoMutationHooks;
            let mut render = render.borrow_mut();
            let mut inv = render.as_mut().map(|r| r.invalidation(water, num_players));
            let render: &mut dyn pz_world::square_mutation::RenderSquareHooks = match inv.as_mut() {
                Some(i) => i,
                None => &mut no_render,
            };
            let mut env = pz_world::square_mutation::MutationEnv {
                cell,
                meta,
                sprites: &mut sprites,
                regions,
                rand,
                doors,
                world: &mut hooks,
                pathfind: &mut path,
                render,
                num_players,
            };
            let mut placed = Vec::new();
            let mut errors = Vec::new();
            for id in dying {
                let mut player = players.iter().find(|p| p.borrow().id == *id).map(|p| p.borrow_mut());
                let z = match zombies.iter_mut().find(|z| z.id == *id) {
                    Some(z) => z,
                    None => match player.as_deref_mut() {
                        Some(p) => p,
                        None => continue,
                    },
                };
                let ragdoll_bones = models
                    .as_mut()
                    .and_then(|m| m.corpse_ragdoll_bones(*id, z.vars.ragdoll_fall));
                if let Some(mut bullet) = crate::world_vehicles::shared_bullet() {
                    if let Some(mut target) = z.ballistics_target.take() {
                        target.release(z.id, Some(&mut bullet));
                    }
                    if let Some(mut ctrl) = z.ballistics_controller.take() {
                        ctrl.release(z.id, Some(&mut bullet));
                        shared_characters()
                            .borrow()
                            .combat
                            .borrow_mut()
                            .controller_pool
                            .push(*ctrl);
                    }
                }
                let mut corpse = None;
                let result = z.become_dead_body(death_time, |mut body| {
                    if body.ragdoll.is_none() {
                        body.ragdoll = ragdoll_bones;
                    }
                    // `chr.getCurrentSquare()`, else `getGridSquare(x, y, z)`.
                    let pos = (
                        body.base.x.floor() as i32,
                        body.base.y.floor() as i32,
                        body.base.z.floor() as i32,
                    );
                    match env.place_new_corpse(pos, body) {
                        Ok(body) => {
                            if body.is_some() {
                                flies_sound.corpse_added(pos.0, pos.1, pos.2);
                            }
                            corpse = body;
                            corpse.is_some()
                        }
                        Err(e) => {
                            // Only `CorpseCount.corpseAdded` failed: the
                            // corpse is already on its square.
                            errors.push(format!("IsoDeadBody: {e:?}"));
                            true
                        }
                    }
                });
                match result {
                    Ok(true) => placed.push((*id, corpse)),
                    Ok(false) => errors.push(format!("IsoDeadBody: no loaded square for character {id}")),
                    Err(e) => errors.push(format!("IsoGameCharacter.becomeCorpse: {e}")),
                }
            }
            (placed, errors)
        })
    }

    /// `IsoGameCharacter.die()` for a local player that raised it:
    /// `becomeCorpse()` (`new IsoDeadBody(player)`) puts the corpse with the
    /// player's inventory on its square and takes the player off the world
    /// (it no longer updates or draws; `IsoPlayer.players` keeps it). Then
    /// `OnContainerUpdate` and `OnDeadBodySpawn` with the corpse.
    ///
    /// TODO(port): `removeSaveFile`, `removeFromSquare`, the zombies near
    /// the corpse going to eat it, `invokeOnDiedListeners`.
    pub(crate) fn player_becomes_corpse(&mut self, lua: &mut LuaManager, sim: &FrameSim, p: &LuaGameCharacterRef) {
        let id = p.borrow().id;
        let (placed, errors) = self.place_new_corpses(&[id], sim.world_age_hours as f32);
        for e in errors {
            self.log_update_error(e);
        }
        for body in placed.iter().filter_map(|(_, body)| body.as_ref()) {
            let body = pz_lua_api::bind_dead_body::dead_body_value(body);
            lua.trigger_event("OnContainerUpdate", std::slice::from_ref(&body));
            lua.trigger_event("OnDeadBodySpawn", &[body]);
        }
    }

    /// Flush only events already produced by the completed native prefix.
    /// Callers reach this after every character/world/sprite/state guard has
    /// ended, then return the original typed fault without another phase.
    pub(crate) fn finish_state_host_fault<T>(
        &mut self,
        lua: &mut LuaManager,
        character: Option<&LuaGameCharacterRef>,
        sim: &FrameSim,
        player_events: Vec<pz_characters::character::player::PlayerEvent>,
        error: pz_characters::character::state::StateFailure,
    ) -> pz_characters::character::state::StateResult<T> {
        if let Some(character) = character {
            fire_player_events(lua, character, player_events);
        }
        self.fire_sim_events(lua, character, sim);
        Err(error)
    }

    pub(crate) fn log_update_error(&mut self, e: String) {
        eprintln!("ERROR: {e}");
        if self.errors.len() < 100 {
            self.errors.push(e);
        }
    }

    /// `ModelManager.update` for a local player: its animations and what
    /// their events set off.
    #[allow(clippy::too_many_arguments)]
    fn animate_player(
        &mut self,
        lua: &mut LuaManager,
        sim: &FrameSim,
        p: &LuaGameCharacterRef,
        models: &mut crate::world_models::WorldModels,
        dt: f32,
        days: f32,
        ids: &mut Vec<i32>,
        errors: &mut Vec<String>,
    ) -> pz_characters::character::state::StateResult<()> {
        let sm = pz_lua_api::bind_registry::shared_script_manager();
        let chars = shared_characters();
        pz_lua_api::bind_players::set_player_instance(Some(p.clone()));
        let prepared = {
            let mut chr = p.borrow_mut();
            ids.push(chr.id);
            models.update_character_before_action_modifiers(&mut chr, dt, days)
        };
        let events = prepared.and_then(|()| {
            let initial = models.action_movement_modifiers(&p.borrow());
            let modifiers = initial
                .map(|m| pz_lua_api::timed_actions::movement_modifiers(&mut lua.thread, p, m));
            if let (Some(sprites), Some(wr)) =
                (self.sprites.as_ref(), self.ragdolls.as_mut())
            {
                let mut out = None;
                let ran = with_states_and_characters(
                    sprites,
                    &mut self.states_runtime,
                    None,
                    sim,
                    self.floor_world.as_ref(),
                    Some(&mut self.zombies),
                    |w| {
                        let chars = chars.borrow();
                        let cx = StateCx::new(&sm, &chars, sim, w);
                        out = Some(models.finish_character_update_with_ragdoll(
                            &mut p.borrow_mut(),
                            dt,
                            modifiers,
                            Some((wr, cx, sim.multiplier)),
                        ));
                    },
                );
                if ran.is_some() {
                    return out.unwrap();
                }
            }
            models.finish_character_update(&mut p.borrow_mut(), dt, modifiers)
        });
        match events {
            Ok(events) if !events.is_empty() => {
                for event in events {
                    let result = dispatch_player_animation_event(lua, p, &event, |lua| {
                        let prey = self.lend_prey();
                        let Some(sprites) = self.sprites.as_ref() else {
                            self.return_prey(prey);
                            return Ok(());
                        };
                        let mut pending_hit = None;
                        let result = with_states_and_characters(
                            sprites,
                            &mut self.states_runtime,
                            Some(&mut *models),
                            sim,
                            self.floor_world.as_ref(),
                            Some(&mut self.zombies),
                            |w| {
                                let chars = chars.borrow();
                                let mut cx = StateCx::new(&sm, &chars, sim, w);
                                cx.window_hit = Some(&mut pending_hit);
                                p.borrow_mut().on_anim_event(&event, &mut cx);
                                cx.state_result()
                            },
                        );
                        self.return_prey(prey);
                        result.unwrap_or(Ok(()))?;
                        let Some(sprites) = self.sprites.as_ref() else { return Ok(()) };
                        if let Some(target) = pending_hit {
                            let object = pz_lua_api::bind_world_object::object_value(&target.object)
                                .map_err(|e| pz_scripts::ScriptError::new(e.to_string()))?;
                            lua.trigger_event("OnWeaponHitThumpable", &[character_value(p), Value::Nil, object]);
                            with_states(sprites, &mut self.states_runtime, Some(&mut *models), sim,
                                self.floor_world.as_ref(), |world| {
                                    let mut actor = p.borrow_mut();
                                    world.finish_window_hit(&target, &pz_world_states::Thumper::of(&actor), actor.is_player());
                                    actor.finish_window_smash(&sm, &chars.borrow(), sim);
                                });
                        }
                        Ok(())
                    });
                    result?;
                }
            }
            Err(e) => errors.push(e),
            _ => {}
        }
        self.fire_sim_events(lua, Some(p), sim);
        Ok(())
    }

    /// The characters' files, read behind the loading screen
    /// ([`WorldModels::read_ahead`]).
    pub fn read_characters_ahead(&mut self, lua: &LuaManager, female: bool) {
        for group in ["player", "player-vehicle", "zombie", "zombie-crawler"] {
            self.action_groups.get(group);
        }
        let (game_dir, fs) = (&self.game_dir, &lua.fs);
        self.models
            .get_or_insert_with(|| WorldModels::new(game_dir, fs.clone(), pz_lua_api::bind_render::textures()))
            .read_ahead(female);
    }

    /// `ModelManager.update`: advance the live models after simulation,
    /// delivering animation events to the same character and state world.
    /// Asset resolution runs before borrowing the character registry.
    pub fn update_models(&mut self, lua: &mut LuaManager, sim: &FrameSim) -> pz_characters::character::state::StateResult<()> {
        let mut models = self.models.take().unwrap_or_else(|| {
            crate::world_models::WorldModels::new(
                &self.game_dir,
                lua.fs.clone(),
                pz_lua_api::bind_render::textures(),
            )
        });
        models.ensure_animal_definitions(lua.thread.globals());
        let dt = sim
            .game_time
            .borrow()
            .get_time_delta(&pz_lua_api::bind_climate::LuaClimateContext::new());
        let days = (sim.world_age_hours / 24.0) as f32;
        let sm = pz_lua_api::bind_registry::shared_script_manager();
        let chars = shared_characters();
        let mut ids = Vec::new();
        let mut errors = Vec::new();
        for p in local_players().into_iter().flatten().filter(|p| !p.borrow().vars.died_body) {
            // A fault here must not take every model with it.
            let done = crate::guard::part("animar al jugador", || {
                self.animate_player(lua, sim, &p, &mut models, dt, days, &mut ids, &mut errors)
            });
            match done {
                Some(Ok(())) => {}
                Some(Err(error)) => {
                    self.models = Some(models);
                    return self.finish_state_host_fault(lua, Some(&p), sim, Vec::new(), error);
                }
                None => self.call_back_lent(),
            }
        }
        let mut host_error = None;
        // A zombie's attack events reach its target player: the players are
        // lent to the list and each zombie is out of it for its events.
        let turns = self.horde.turns_of(&self.zombies);
        let everyone = self.horde.ids_of(&self.zombies);
        let players: Vec<LuaGameCharacterRef> = local_players().into_iter().flatten().collect();
        let lent = self.lend_players(&players);
        let mut dying = Vec::new();
        // The new ones, and what they cost: the population makes fewer at a
        // time the more it is.
        let mut new = rustc_hash::FxHashSet::default();
        let (mut new_time, mut new_models) = (std::time::Duration::ZERO, 0);
        for i in models.without_model(&everyone, ids.len()) {
            let Some(chr) = self.zombies.get_mut(i).filter(|c| !c.is_player()) else { continue };
            // `ModelManager.Add`: the zombie dresses before its body model
            // is built.
            new.insert(chr.id);
            let started = std::time::Instant::now();
            let dressed = crate::zombie_dress::dress_zombie(&lua.thread, chr);
            new_time += started.elapsed();
            if let Err(e) = dressed {
                errors.push(format!("ModelManager.dressInRandomOutfit: {e}"));
            }
        }
        ids.extend(everyone);
        // One view of the world for the whole horde: it finds a character by
        // its id, and making it costs a walk over all of them.
        let shared_models = RefCell::new(models);
        let IsoWorld { sprites, states_runtime, zombies, floor_world, ragdolls, horde, zombie_sounds, .. } = self;
        let ran = sprites.as_ref().and_then(|sprites| {
            with_states_characters_and_path(
                sprites,
                states_runtime,
                LentModels::Shared(&shared_models),
                sim,
                floor_world.as_ref(),
                Some(&mut *zombies),
                None,
                None,
                |w| {
                    // The new ones' models are made once: no part of what a
                    // turn costs.
                    let (all, new_before) = (std::time::Instant::now(), new_time);
                    for (i, &(id, share)) in turns.iter().enumerate() {
                        expect_turns(w, &turns, i);
                        let Some(mut chr) = StateWorld::<LuaItem>::take_character(w, id) else { continue };
                        sim.set_share(share);
                        let dt = dt * share;
                        let started = (!new.is_empty() && new.contains(&id)).then(std::time::Instant::now);
                        let state = crate::guard::one_of_many("animar a un zombi", || {
                            let updated = {
                                let mut models = shared_models.borrow_mut();
                                if models.walks_on(&chr, dt) {
                                    return Ok(());
                                }
                                let owed = models.time_owed(id);
                                let step = dt;
                                let dt = step + owed;
                                let done = models.update_character_before_action_modifiers(&mut chr, dt, days).and_then(|()| {
                                    let chars = chars.borrow();
                                    let ragdoll = ragdolls
                                        .as_mut()
                                        .map(|wr| (wr, StateCx::new(&sm, &chars, sim, &mut *w), sim.multiplier * share));
                                    models.finish_character_update_with_ragdoll(&mut chr, dt, None, ragdoll)
                                });
                                models.take_stride(&chr, step, owed);
                                done
                            };
                            if let Some(started) = started {
                                new_time += started.elapsed();
                                new_models += 1;
                            }
                            let mut state = Ok(());
                            match updated {
                                Ok(events) if !events.is_empty() => {
                                    let chars = chars.borrow();
                                    let from = sim.events.borrow().len();
                                    let mut cx = StateCx::new(&sm, &chars, sim, &mut *w);
                                    for event in events {
                                        chr.on_anim_event(&event, &mut cx);
                                        state = cx.state_result();
                                        if state.is_err() {
                                            break;
                                        }
                                    }
                                    // Its steps are here.
                                    crate::zombie_sounds::listen(sim, from, &mut chr, &mut zombie_sounds.noises);
                                    if died_since(sim, from) {
                                        dying.push(chr.id);
                                    }
                                }
                                Err(e) => errors.push(e),
                                _ => {}
                            }
                            state
                        });
                        StateWorld::<LuaItem>::put_character(w, chr);
                        state.transpose()?;
                    }
                    horde.took(all.elapsed().saturating_sub(new_time.saturating_sub(new_before)));
                    Ok::<_, pz_characters::character::state::StateFailure>(())
                },
            )
        });
        sim.set_share(1.0);
        let mut models = shared_models.into_inner();
        if let Some(p) = self.population.as_mut() {
            p.manager.dressed(new_models, new_time);
        }
        match ran {
            Some(Ok(())) => {}
            Some(Err(error)) => host_error = Some(error),
            // No cell loaded: the animations still advance.
            None => {
                for chr in zombies.iter_mut().filter(|c| !c.is_player() && c.turn.share > 0.0) {
                    if let Err(e) = models.update_character(chr, dt * chr.turn.share, days) {
                        errors.push(e);
                    }
                }
            }
        }
        self.return_players(&players, lent);
        if let Some(error) = host_error {
            self.models = Some(models);
            return self.finish_state_host_fault(lua, None, sim, Vec::new(), error);
        }
        self.fire_sim_events(lua, None, sim);
        if let Err(error) = self.animate_animals(lua, sim, &mut models, (dt, days), &mut ids) {
            self.models = Some(models);
            return Err(error);
        }
        models.retain_characters_with_ragdolls(ids, self.ragdolls.as_mut());
        self.models = Some(models);
        for e in errors {
            self.log_update_error(format!("ModelManager.update: {e}"));
        }
        self.zombies_become_corpses(lua, sim, dying)
    }

    /// `ExceptionLogger.logException(ex)` for an exception the original
    /// catches and logs, kept in [`IsoWorld::errors`].
    fn log_exception(&mut self, e: String) {
        pz_core::debug::log_exception(&pz_core::debug::LogThrowable::new(e.clone()), None);
        if self.errors.len() < 100 {
            self.errors.push(e);
        }
    }

    /// Runs `f` with the population manager, the population host over the
    /// real world (`pz_world_states::population_host`: the zombies' world
    /// is the `StatesWorldAdapter`, which is also the sitting checks) and
    /// this frame's inputs, with the list of all the real zombies if `horde`
    /// and it is time for the manager to have it. `None` without a
    /// population, streamer, sprites or cell.
    pub fn with_population<R>(&mut self, sim: &FrameSim, horde: bool, f: PopulationCall<'_, R>) -> Option<R> {
        let IsoWorld {
            population,
            streamer,
            sprites,
            zombies,
            next_object_id,
            rand,
            key_spawn_chance_d100,
            states_runtime,
            models,
            floor_world,
            zombie_places,
            ..
        } = self;
        let (Some(pop), Some(streamer), Some(sprites)) =
            (population.as_mut(), streamer.as_ref(), sprites.as_mut())
        else {
            return None;
        };
        let maps = pz_world_popman::player_chunk_maps(streamer);
        let sm = pz_lua_api::bind_registry::shared_script_manager();
        let chars = shared_characters();
        let mut sprites = sprites.borrow_mut();
        let water_flag = sprites.tables.flag.water;
        let movers = player_squares();
        let closing_windows = pz_lua_api::bind_players::closing_windows();
        with_world(|w| {
            let (Some(meta), Some(cell)) = (w.meta_grid.as_ref(), w.cell.as_mut()) else {
                return None;
            };
            // `isWaterSquare()`.
            let water = |world: &StatesWorldAdapter<'_>, (x, y, z): (i32, i32, i32)| {
                world.cell.get_grid_square(x, y, z).is_some_and(|sq| sq.borrow().has(water_flag))
            };
            let mut create = || create_survivor(&chars);
            let animation_time_delta = sim
                .game_time
                .borrow()
                .get_time_delta(&pz_lua_api::bind_climate::LuaClimateContext::new());
            let mut engine = EngineStates {
                geometry: Some(&w.geometry),
                sim: Some(sim),
                closing_windows,
                rand: StandardRand,
                movers,
                models: LentModels::lend(models.as_mut()),
                animation_time_delta,
                floor_world: floor_world.clone(),
                bullet: crate::world_vehicles::shared_bullet(),
                player_firearms: Vec::new(),
                animals: live_animals::current(),
            };
            let mut adapter = StatesWorldAdapter::new(
                cell,
                meta,
                &mut sprites,
                ThumpSettings { trigger_house_alarm: engine.zombie_triggers_house_alarm(), ..Default::default() },
                states_runtime,
                &mut engine,
            );
            let mut ops = RealZombies {
                sm: &sm,
                chars: &chars,
                ctx: sim,
                world: &mut adapter,
                zombies,
                next_id: next_object_id,
                create_survivor: &mut create,
                water: &water,
                key_spawn_chance_d100: *key_spawn_chance_d100,
                building_keys: Vec::new(),
                removed: Vec::new(),
                places: std::mem::take(zombie_places),
            };
            let infos = (horde && pop.wants_real_zombies()).then(|| ops.infos());
            let frame = PopulationFrame {
                multiplier: sim.multiplier,
                world_age_hours: sim.world_age_hours,
                chunk_maps: &maps,
                real_zombies: infos.as_deref(),
            };
            let r = {
                let mut host = pz_world_states::population_host(rand, &mut ops);
                f(pop, &mut host, &frame)
            };
            // `VirtualZombieManager.checkAndSpawnZombieForBuildingKey`.
            let building_keys = std::mem::take(&mut ops.building_keys);
            *zombie_places = std::mem::take(&mut ops.places);
            drop(ops);
            spawn_building_keys_for_zombies(cell, meta, zombies, &building_keys, rand);
            Some(r)
        })
    }
}

/// `VirtualZombieManager.checkAndSpawnZombieForBuildingKey`: for each zombie
/// whose `trySpawnBuildingKey` roll succeeded, if its current square is in a
/// building with a valid `key_id` (`!= -1`), queue a random house key
/// (`Base.Key1`..`Base.Key5`) with that `key_id` in `items_to_spawn_at_death`.
fn spawn_building_keys_for_zombies(
    cell: &IsoCell,
    meta: &IsoMetaGrid,
    zombies: &mut [Box<LuaGameCharacter>],
    ids: &[i32],
    rand: &mut StandardRand,
) {
    const HOUSE_KEYS: [&str; 5] = [
        "Base.Key1",
        "Base.Key2",
        "Base.Key3",
        "Base.Key4",
        "Base.Key5",
    ];
    for &id in ids {
        let Some(z) = zombies.iter_mut().find(|z| z.id == id) else {
            continue;
        };
        let (x, y, z_lvl) = z.path.current_square.unwrap_or((
            z.vars.x.floor() as i32,
            z.vars.y.floor() as i32,
            z.vars.z.floor() as i32,
        ));
        let Some(sq) = cell.get_grid_square(x, y, z_lvl) else {
            continue;
        };
        let key_id = sq
            .try_borrow()
            .ok()
            .and_then(|s| s.room_def(meta))
            .and_then(|r| r.building)
            .and_then(|b| meta.building_defs.get(b.0 as usize))
            .map(|b| b.key_id)
            .unwrap_or(-1);
        if key_id == -1 {
            continue;
        }
        let key_type = HOUSE_KEYS[(rand.next(HOUSE_KEYS.len() as i32).rem_euclid(5)) as usize];
        let Some(key_ref) = pz_lua_api::bind_items::create_item(key_type, 1.0) else {
            continue;
        };
        let mut key = key_ref.borrow().clone();
        key.set_key_id(key_id, &pz_inventory::env::NoItemEnv);
        if !z
            .zombie
            .items_to_spawn_at_death
            .iter()
            .any(|i| i.id == key.id)
        {
            z.zombie.items_to_spawn_at_death.push(key);
        }
    }
}

impl IsoWorld {

    /// `ZombiePopulationManager.instance.updateMain()` (with
    /// `MapCollisionData.updateMain` and the in-line `MCDThread` pass).
    /// `Err` is the exception it threw, already logged: the original's
    /// `UpdateStuff` catches it around the population and pathfinder
    /// block, so the caller skips the rest of that block.
    pub fn update_population(&mut self, sim: &FrameSim) -> Result<(), String> {
        let pending = with_world(|w| std::mem::take(&mut w.population_sounds));
        if let Some(population) = self.population.as_mut() {
            for (sound, hearing) in pending {
                population.manager.add_world_sound(sound.x, sound.y, sound.radius, sound.volume,
                    sound.source_is_zombie, sound.stress_zombies, hearing);
            }
        }
        let r = self.with_population(sim, true, &mut |pop, host, frame| pop.update(host, frame));
        if let Some(Err(e)) = r {
            self.log_exception(e.clone());
            return Err(e);
        }
        Ok(())
    }

    /// `MapCollisionData.instance.startGame()` (`IngameState.enter`, which
    /// logs what it throws).
    pub fn start_population(&mut self, sim: &FrameSim) {
        let r = self.with_population(sim, true, &mut |pop, host, frame| pop.start_game(host, frame));
        if let Some(Err(e)) = r {
            self.log_exception(e);
        }
    }

    /// `WorldSoundManager.instance.update()` over the local players' chunk
    /// maps.
    pub fn update_world_sounds(&mut self, hearing: i32) {
        let Some(s) = self.streamer.as_ref() else {
            return;
        };
        let half = s.width / 2;
        let mut active = Vec::new();
        for n in 0..s.num_players() {
            let m = s.chunk_map(n);
            if m.ignore || pz_lua_api::bind_players::player(n).is_none() {
                continue;
            }
            for x in m.world_x - half..=m.world_x + half {
                for y in m.world_y - half..=m.world_y + half {
                    active.push((x, y));
                }
            }
        }
        let sounds = pz_lua_api::bind_zombie::shared_world_sounds();
        struct WorldSoundEffects;
        impl pz_world_sound::SoundEffects for WorldSoundEffects {
            fn add_fish_noise(&mut self, x: i32, y: i32, radius: i32) {
                pz_lua_api::bind_fish_school::add_sound_noise(x, y, radius);
            }
        }
        with_world(|w| {
            let Some(cell) = w.cell.as_ref() else { return };
            // TODO(port): the remaining `SoundEffects` (`OnWorldSound`,
            // the population's world sounds).
            let mut fx = WorldSoundEffects;
            let a = pz_world_sound::WorldSoundAdapter::new(cell, hearing, &mut fx);
            sounds.borrow_mut().update(&a, active);
        });
    }

    /// `IsoFireManager.Update()`. `Err` is the exception a burn threw
    /// (logged here: `UpdateStuff` catches and logs it, then goes on).
    /// `Meta.instance.dealWithSquareSeen` + `Meta.instance.update`: drain newly
    /// seen squares reported by lighting and update explored rooms, visited
    /// buildings, and zone `hour_last_seen` timestamps.
    pub fn update_meta(&mut self, sim: &FrameSim) {
        let squares = self
            .render
            .borrow_mut()
            .as_mut()
            .map(|r| r.take_first_seen())
            .unwrap_or_default();
        if squares.is_empty() {
            return;
        }
        let world_age_hours = sim.game_time.borrow().world_age_hours() as i32;
        with_world(|w| {
            let Some(meta) = w.meta_grid.as_mut() else {
                return;
            };
            deal_with_squares_seen(meta, w.cell.as_ref(), &squares, world_age_hours);
        });
    }

    pub fn update_fire(
        &mut self,
        lua: &mut LuaManager,
        sim: &FrameSim,
        settings: pz_world::fire::FireSettings,
    ) -> Result<(), String> {
        if self.fire_flags.is_none() {
            let Some(sprites) = self.sprites.as_ref() else {
                return Ok(());
            };
            let flags = pz_world::fire::manager::FireFlags::resolve(&sprites.borrow().tables);
            match flags {
                Ok(f) => self.fire_flags = Some(f),
                Err(e) => {
                    self.log_update_error(format!("IsoFireManager: {e}"));
                    return Ok(());
                }
            }
        }
        if self.door_tables.is_none() {
            match pz_classfile::Jar::open(self.game_dir.join("projectzomboid.jar"))
                .map_err(|e| e.to_string())
                .and_then(|j| pz_world::square_mutation::DoorTables::from_jar(&j))
            {
                Ok(d) => self.door_tables = Some(Rc::new(d)),
                Err(e) => {
                    self.log_update_error(format!("IsoDoor tables: {e}"));
                    return Ok(());
                }
            }
        }
        let g = sim.game_time.borrow();
        let ctx = pz_lua_api::bind_climate::LuaClimateContext::new();
        let frame = pz_world::fire::FireFrame {
            multiplied_seconds: g.multiplied_seconds_since_last_update(&ctx),
            thirty_fps: g.get_thirty_fps_multiplier(&ctx),
            now_millis: sim.calendar_millis,
        };
        drop(g);
        let num_players = pz_lua_api::bind_players::num_players();
        let scripts = pz_lua_api::bind_registry::shared_script_manager();
        let listeners: Vec<[f32; 3]> = local_players()
            .into_iter()
            .flatten()
            .filter_map(|p| {
                let p = p.try_borrow().ok()?;
                if p.has_trait(&scripts, "DEAF").unwrap_or(false) {
                    return None;
                }
                Some([p.vars.x, p.vars.y, p.vars.z * 3.0])
            })
            .collect();
        let IsoWorld {
            fire,
            fire_sounds,
            heat_sources,
            fire_flags,
            door_tables,
            sprites,
            rand,
            regions,
            render,
            pathfind,
            ..
        } = self;
        let (Some(sprites), Some(flags), Some(doors)) =
            (sprites.as_mut(), *fire_flags, door_tables.as_ref())
        else {
            return Ok(());
        };
        let mut sprites = sprites.borrow_mut();
        let water = sprites.tables.flag.water;
        let mut no_regions = None;
        let mut regions_guard = regions.as_ref().map(|r| r.borrow_mut());
        let regions = match regions_guard.as_mut() {
            Some(r) => &mut **r,
            None => no_regions.get_or_insert_with(|| IsoRegions::new(0)),
        };
        // The pathfinder hears of the changed squares once the fire update
        // has let go of the sprites (`PathfindNative.squareChanged` builds
        // its tasks from the cell as it is then).
        let mut pf = QueuedPathfind::default();
        let (r, deferred) = with_world(|w| {
            let (Some(meta), Some(cell)) = (w.meta_grid.as_ref(), w.cell.as_mut()) else {
                return (Ok(()), crate::world_fire::FireDeferredEffects::default());
            };
            let mut no_hooks = pz_world::square_mutation::NoMutationHooks;
            let mut no_render = pz_world::square_mutation::NoMutationHooks;
            let mut render = render.borrow_mut();
            let mut inv = render.as_mut().map(|r| r.invalidation(water, num_players));
            let render: &mut dyn pz_world::square_mutation::RenderSquareHooks = match inv.as_mut() {
                Some(i) => i,
                None => &mut no_render,
            };
            let mutation = pz_world::fire::manager::FireMutation {
                regions,
                doors,
                world: &mut no_hooks,
                pathfind: &mut pf,
                render,
                num_players,
            };
            let mut hooks = crate::world_fire::EngineFireHooks {
                sounds: fire_sounds,
                heat_sources,
                object_names: &w.object_names,
                listeners,
                deferred: crate::world_fire::FireDeferredEffects::default(),
            };
            let mut fw = pz_world::fire::FireWorld {
                cell,
                meta,
                sprites: &mut *sprites,
                mutation,
                flags,
                settings,
                hooks: &mut hooks,
            };
            let res = fire.update(&mut fw, rand, frame);
            (res, hooks.deferred)
        });
        if !deferred.light_ops.is_empty() {
            if let Ok(mut guard) = render.try_borrow_mut() {
                if let Some(wr) = guard.as_mut() {
                    for op in deferred.light_ops {
                        match op {
                            crate::world_fire::FireLightOp::Updated(fr, fire_state) => {
                                wr.fire_lights.updated(&mut wr.lighting, fr, &fire_state);
                            }
                            crate::world_fire::FireLightOp::Removed(fr) => {
                                wr.fire_lights.removed(&mut wr.lighting, fr);
                            }
                        }
                    }
                }
            }
        }
        if let Some(h) = pathfind.as_mut() {
            pf.apply(h, &sprites);
        }
        drop(sprites);
        drop(regions_guard);
        for (x, y, z, radius, volume) in deferred.world_sounds {
            let req = pz_world_states::WorldSoundRequest {
                source: None,
                x,
                y,
                z,
                radius,
                volume,
                stress_humans: false,
                zombie_ignore_dist: 0.0,
                stress_mod: 1.0,
            };
            self.interaction_noise(lua, req, NoiseKind::Once);
        }
        for (name, x, y, z) in deferred.play_sounds {
            pz_lua_api::bind_audio::sound_system()
                .borrow_mut()
                .play_world_clip(&name, [x as f32 + 0.5, y as f32 + 0.5, z as f32], true);
        }
        for (name, x, y, z) in deferred.lua_events {
            let arg = if name == "OnNewFire" {
                let fire_obj = with_world(|w| {
                    w.cell
                        .as_ref()
                        .and_then(|c| c.get_grid_square(x, y, z))
                        .and_then(|sq| {
                            let s = sq.try_borrow().ok()?;
                            s.objects
                                .iter()
                                .find(|o| {
                                    o.try_borrow().is_ok_and(|b| {
                                        matches!(b.kind, pz_world::objects::ObjectKind::Fire(_))
                                    })
                                })
                                .map(|o| o.ref_handle())
                        })
                });
                fire_obj
                    .and_then(|o| {
                        pz_lua_api::bind_world::square_queries::square_object_value(&o, (x, y, z))
                            .ok()
                    })
                    .unwrap_or_else(|| pz_lua_api::bind_world::square_value(x, y, z))
            } else {
                pz_lua_api::bind_world::square_value(x, y, z)
            };
            lua.trigger_event(&name, &[arg]);
        }
        if let Err(e) = &r {
            self.log_exception(e.clone());
        }
        r
    }

    /// Advances all loaded `IsoFireplace` and `IsoBarbecue` objects: fuel
    /// burn/smoulder, attached flame/smoke/log states, fireplace lighting,
    /// `IsoHeatSource`s, and looped audio emitters.
    pub fn update_hearths(&mut self, sim: &FrameSim) {
        let Some(sprites_rc) = self.sprites.as_ref() else {
            return;
        };
        let Ok(sprites) = sprites_rc.try_borrow() else {
            return;
        };
        let (world_age_hours, dt) = {
            let g = sim.game_time.borrow();
            let ctx = pz_lua_api::bind_climate::LuaClimateContext::new();
            (
                g.world_age_hours(),
                g.multiplied_seconds_since_last_update(&ctx) * 60.0,
            )
        };
        let mut render_guard = self.render.try_borrow_mut().ok();
        let render = render_guard.as_deref_mut().and_then(|r| r.as_mut());
        pz_lua_api::bind_world::with_world(|w| {
            if let Some(cell) = w.cell.as_ref() {
                self.hearths
                    .update(cell, &sprites, render, world_age_hours, dt);
            }
        });
    }

    /// Removes all fireplace lights and stops all looping hearth audio emitters.
    pub fn reset_hearths(&mut self) {
        let mut render_guard = self.render.try_borrow_mut().ok();
        let render = render_guard.as_deref_mut().and_then(|r| r.as_mut());
        self.hearths.reset(render);
    }

    /// `PolygonalMap2.instance.updateMain()` (`PathfindNative.updateMain`):
    /// the pathfinding thread's pass, then the finished requests handed to
    /// their characters.
    pub fn update_pathfinding(&mut self) {
        let IsoWorld {
            pathfind, zombies, ..
        } = self;
        let Some(h) = pathfind.as_mut() else { return };
        h.update_thread();
        let mut movers = Movers { zombies };
        h.update_main(
            &crate::world_vehicles::PathfindVehicles,
            &pz_pathfind::behavior::hooks::NoSeating,
            &mut movers,
        );
    }

    /// Takes the streamer's events and runs the world's side of each
    /// chunk that was handed off (`doLoadGridsquare`: the population, the
    /// pathfinder, the renderer) or left the world (`removeFromWorld`).
    pub fn hand_off_events(&mut self) {
        for (path, e) in self.files.as_ref().map(|f| f.take_errors()).unwrap_or_default() {
            self.log_update_error(format!("saving {}: {e}", path.display()));
        }
        let Some(events) = self.streamer.as_mut().map(|s| s.take_events()) else {
            return;
        };
        for e in events {
            if !matches!(e, StreamEvent::Unloaded { .. } | StreamEvent::Removed { .. }) {
                self.zombie_places.forget();
            }
            match e {
                StreamEvent::Served { wx, wy, source } => {
                    if let Some(wv) = self.vehicles_runtime.as_mut() {
                        wv.note_chunk_served(wx, wy, &source);
                    }
                }
                StreamEvent::HandedOff { wx, wy } => self.chunk_added(wx, wy),
                StreamEvent::GenAnimalsPath { wx, wy } => self.animals_gen_path(wx, wy),
                StreamEvent::VehiclesToMeta { ids, .. } => {
                    if let Some(wv) = self.vehicles_runtime.as_mut() {
                        wv.vehicles_to_meta(&ids);
                    }
                }
                StreamEvent::Unloaded { wx, wy } | StreamEvent::Removed { wx, wy } => {
                    if !self.zombie_places.is_noted() {
                        self.zombie_places.note(&self.zombies);
                    }
                    self.chunk_removed(wx, wy)
                }
                StreamEvent::SaveFailed { wx, wy, error } => {
                    self.log_update_error(format!("IsoChunk.Save {wx},{wy}: {error}"));
                }
                StreamEvent::HotSave => self.hot_saved.wanted = true,
                // TODO(port): the vehicle events.
                _ => {}
            }
        }
        self.zombie_places.forget();
        let due = |last: Option<std::time::Instant>, every| last.is_none_or(|at| at.elapsed() >= every);
        if self.hot_saved.wanted && due(self.hot_saved.at, HOT_SAVE_EVERY) {
            let now = Some(std::time::Instant::now());
            let map_too = due(self.hot_saved.map_at, HOT_SAVE_MAP_EVERY);
            let map_at = if map_too { now } else { self.hot_saved.map_at };
            self.hot_saved = crate::iso_world::HotSaved { at: now, map_at, wanted: false };
            self.hot_save_ancillary(map_too);
        }
    }

    /// `ChunkSaveWorker.HotsaveAncilliarySystems` for `StreamEvent::HotSave`:
    /// write `map_meta.bin`, `map_zone.bin`, `map_animals.bin`, queued meta
    /// cells, `map_t.bin`, then `PlayerDB.savePlayers()` when allowed.
    fn hot_save_ancillary(&mut self, map_too: bool) {
        let core = pz_lua_api::bind_core::shared_core();
        let no_save = core.borrow().is_no_save();
        let gt = pz_lua_api::bind_climate::shared_game_time();
        let IsoWorld {
            save_dir,
            meta_world,
            spawned_zones,
            uuids,
            files,
            ..
        } = self;
        let result = with_world(|w| {
            let Some(meta) = w.meta_grid.as_mut() else {
                return None;
            };
            let gt = gt.borrow();
            let core = core.borrow();
            let mut hs = pz_lua_api::world_save::HotSave {
                map_too,
                save_dir,
                no_save,
                meta,
                meta_world,
                spawned_zones,
                uuids,
                game_time: &gt,
                core: &core,
                files: files.as_deref(),
            };
            Some(pz_lua_api::world_save::hot_save_ancillary_actual(&mut hs))
        });
        match result {
            Some(Ok(errors)) => {
                for e in errors {
                    self.log_update_error(format!("HotSave: {e}"));
                }
            }
            Some(Err(e)) => {
                self.log_update_error(format!("HotSave: {e:?}"));
                return;
            }
            None => return,
        }
        if !no_save && self.player_db.as_ref().is_some_and(|db| db.can_save_players) {
            let sim = FrameSim::capture();
            if let Err(e) = self.save_local_players(&sim, "HotSave.PlayerDB.savePlayers") {
                self.log_update_error(format!("HotSave PlayerDB.savePlayers: {e}"));
            }
        }
    }

    /// `IsoChunk.doLoadGridsquare` for a chunk that entered the cell.
    fn chunk_added(&mut self, wx: i32, wy: i32) {
        let IsoWorld {
            population,
            sprites,
            pathfind,
            chunk_load_id,
            erosion,
            flies_sound,
            ..
        } = self;
        let Some(sp) = sprites.as_ref() else { return };
        *chunk_load_id = chunk_load_id.wrapping_add(1);
        let load_id = *chunk_load_id;
        with_world(|w| {
            let (Some(cell), Some(meta)) = (w.cell.as_mut(), w.meta_grid.as_ref()) else {
                return;
            };
            if let Some(chunk) = cell.chunks.get_mut(&(wx, wy)) {
                pz_world::dead_body::corpse_count::chunk_loaded(chunk);
                let mut corpse_positions = Vec::new();
                for z in chunk.min_level..=chunk.max_level {
                    for y in 0..8 {
                        for x in 0..8 {
                            let Some(sq) = chunk.get_grid_square(x, y, z) else {
                                continue;
                            };
                            let n = sq.try_borrow().map(|s| s.static_moving.len()).unwrap_or(0);
                            if n > 0 {
                                corpse_positions.push((wx * 8 + x, wy * 8 + y, z, n));
                            }
                        }
                    }
                }
                for (x, y, z, n) in corpse_positions {
                    for _ in 0..n {
                        let _ = pz_world::dead_body::corpse_count::corpse_added(
                            cell, meta, x, y, z,
                        );
                    }
                }
            }
            if let Some(p) = population.as_mut() {
                p.add_chunk_to_world(cell, meta, &sp.borrow(), wx, wy);
            }
            if let Some(h) = pathfind.as_mut() {
                add_chunk_to_pathfinder(h, cell, meta, &sp.borrow(), wx, wy, load_id);
            }
            if let (Some(er), Some(chunk)) = (erosion.as_ref(), cell.chunks.get_mut(&(wx, wy))) {
                er.borrow_mut().chunk_loaded(chunk);
            }
        });
        flies_sound.chunk_loaded(wx, wy);
        if let Some(wv) = self.vehicles_runtime.as_mut() {
            wv.note_chunk_handed_off(wx, wy);
        }
        self.add_reanimated_players_to_chunk(wx, wy);
        self.animals_chunk_added(wx, wy);
        self.render_chunks.added.push((wx, wy));
    }

    /// `ReanimatedPlayers.addReanimatedPlayersToChunk`: moves any tracked
    /// reanimated player whose square lies in chunk `(wx, wy)` into the
    /// cell's live zombie list.
    pub(crate) fn add_reanimated_players_to_chunk(&mut self, wx: i32, wy: i32) {
        if self.reanimated_players.is_empty() {
            return;
        }
        let size = pz_world::chunk::CHUNK_WIDTH;
        let mut remaining = Vec::with_capacity(self.reanimated_players.len());
        for z in self.reanimated_players.drain(..) {
            let cx = pz_world::java::fastfloor(z.vars.x).div_euclid(size);
            let cy = pz_world::java::fastfloor(z.vars.y).div_euclid(size);
            if (cx, cy) == (wx, wy) {
                self.zombies.push(z);
            } else {
                remaining.push(z);
            }
        }
        self.reanimated_players = remaining;
    }

    /// `ReanimatedPlayers.removeReanimatedPlayerFromWorld`: moves live
    /// reanimated players in an unloading chunk `(wx, wy)` back to
    /// [`Self::reanimated_players`] before population unload runs.
    pub(crate) fn remove_reanimated_players_from_chunk(&mut self, wx: i32, wy: i32) {
        if self.zombie_places.is_noted() && !self.zombie_places.reanimated_player {
            return;
        }
        self.zombie_places.forget();
        let size = pz_world::chunk::CHUNK_WIDTH;
        let mut keep = Vec::with_capacity(self.zombies.len());
        for z in self.zombies.drain(..) {
            let cx = pz_world::java::fastfloor(z.vars.x).div_euclid(size);
            let cy = pz_world::java::fastfloor(z.vars.y).div_euclid(size);
            if z.zombie.reanimated_player && !z.is_dead() && (cx, cy) == (wx, wy) {
                if !self.reanimated_players.iter().any(|r| r.id == z.id) {
                    self.reanimated_players.push(z);
                }
            } else {
                keep.push(z);
            }
        }
        self.zombies = keep;
    }

    /// `IsoChunk.removeFromWorld` for a chunk that left the cell.
    fn chunk_removed(&mut self, wx: i32, wy: i32) {
        // The stream reports this after the chunk has detached. Retire the
        // matching manager references outside the world borrow.
        let retired = with_world(|w| {
            let mut retired = w.cell.as_ref().map(|c| c.process_objects.borrow_mut().unload_chunk(wx, wy)).unwrap_or_default();
            retired.extend(w.hutches.extract_if(.., |object| {
                object.borrow().square_slot().is_some_and(|sq| {
                    let sq = sq.borrow();
                    let size = pz_world::chunk::CHUNK_WIDTH;
                    sq.x.div_euclid(size) == wx && sq.y.div_euclid(size) == wy
                })
            }));
            retired
        });
        // Unregister chunk radios/TVs while `retired` still keeps objects alive
        // so `clean_sounds_and_emitter` and `remove_light` run cleanly before
        // dropping the chunk's objects.
        self.unregister_radio_chunk(wx, wy);
        drop(retired);
        pz_lua_api::bind_process_items::remove_chunk_items(wx, wy);
        if let Some(h) = self.pathfind.as_mut() {
            h.service_mut().remove_chunk_from_world(wx, wy);
        }
        self.remove_reanimated_players_from_chunk(wx, wy);
        self.animals_chunk_removed(wx, wy);
        let sim = FrameSim::capture();
        {
            let mut hooks = EngineFliesHooks {
                sim: &sim,
                emitters: &mut self.flies_emitters,
                next_id: &mut self.next_flies_emitter,
                zombie_counts: None,
            };
            self.flies_sound.chunk_removed_from_world(wx, wy, &mut hooks);
        }
        // TODO(port): `in_room` needs the chunk's rooms, which are gone
        // once the streamer reports the unload: every zombie counts as
        // outside.
        self.with_population(&sim, false, &mut |pop, host, _| {
            let cz = host.zombies.chunk_zombies(wx, wy, &|_| false);
            pop.remove_chunk_from_world(host, wx, wy, &cz);
        });
        if let Some(er) = self.erosion.as_ref() {
            er.borrow_mut().chunk_unloaded(wx, wy);
        }
        if let Some(wv) = self.vehicles_runtime.as_mut() {
            wv.chunk_removed(wx, wy);
        }
        self.render_chunks.removed.push((wx, wy));
    }

    /// `FliesSound.instance.update()` for the current frame.
    pub fn update_flies_sound(
        &mut self,
        sim: &dyn pz_characters::character::context::SimContext,
        decaying_corpse_health_impact: i32,
        zombie_health_impact: bool,
    ) {
        use pz_world::dead_body::flies_sound::{FliesEnv, FliesPlayer};
        let scripts = pz_lua_api::bind_registry::shared_script_manager();
        let players: [Option<FliesPlayer>; MAX_PLAYERS] = std::array::from_fn(|i| {
            let p = pz_lua_api::bind_players::player(i)?;
            let chr = p.try_borrow().ok()?;
            let xi = chr.vars.x.floor() as i32;
            let yi = chr.vars.y.floor() as i32;
            let zi = chr.vars.z.floor() as i32;
            let deaf = chr.has_trait(&scripts, "DEAF").unwrap_or(false);
            let sq_pos = chr.path.current_square.unwrap_or((xi, yi, zi));
            drop(chr);
            let square = with_world(|w| {
                w.cell
                    .as_ref()
                    .and_then(|cell| cell.get_grid_square(sq_pos.0, sq_pos.1, sq_pos.2))
            });
            Some(FliesPlayer {
                index: i,
                xi,
                yi,
                zi,
                square,
                deaf,
            })
        });
        drop(scripts);

        let zombie_counts = zombie_health_impact.then(|| {
            let mut counts = std::collections::HashMap::<(i32, i32, i32), i32>::new();
            for z in &self.zombies {
                if !z.is_dead() {
                    let key = (
                        z.vars.x.floor() as i32,
                        z.vars.y.floor() as i32,
                        z.vars.z.floor() as i32,
                    );
                    *counts.entry(key).or_insert(0) += 1;
                }
            }
            counts
        });

        let num_players = pz_lua_api::bind_players::num_players().max(0) as usize;
        let env = FliesEnv {
            decaying_corpse_health_impact,
            zombie_health_impact,
            food_sickness_decrease: sim.zomboid_globals().food_sickness_decrease,
            thirty_fps_multiplier: sim.thirty_fps_multiplier(),
            num_players,
        };
        let water_flag = self
            .sprites
            .as_ref()
            .map(|s| s.borrow().tables.flag.water);
        let mut world = EngineFliesWorld {
            render: &self.render,
            water_flag,
            num_players: num_players as i32,
            hooks: EngineFliesHooks {
                sim,
                emitters: &mut self.flies_emitters,
                next_id: &mut self.next_flies_emitter,
                zombie_counts,
            },
        };
        if let Err(e) = self.flies_sound.update(&mut world, &players, &env) {
            self.log_update_error(format!("FliesSound.update: {e:?}"));
        }
    }
}

struct EngineFliesHooks<'a> {
    sim: &'a dyn pz_characters::character::context::SimContext,
    emitters: &'a mut std::collections::HashMap<
        pz_world::dead_body::flies_sound::EmitterId,
        pz_sound::world_emitters::EmitterRef,
    >,
    next_id: &'a mut pz_world::dead_body::flies_sound::EmitterId,
    zombie_counts: Option<std::collections::HashMap<(i32, i32, i32), i32>>,
}

impl pz_world::dead_body::flies_sound::FliesSoundHooks for EngineFliesHooks<'_> {
    fn sickness_from_corpses_rate(&self, corpse_count: i32) -> f32 {
        pz_characters::character::GameCharacter::<LuaItem>::sickness_from_corpses_rate(
            self.sim,
            corpse_count,
        )
    }

    fn zombie_count(&self, x: i32, y: i32, z: i32) -> i32 {
        self.zombie_counts
            .as_ref()
            .and_then(|m| m.get(&(x, y, z)).copied())
            .unwrap_or(0)
    }

    fn get_free_emitter(
        &mut self,
        x: f32,
        y: f32,
        z: f32,
    ) -> pz_world::dead_body::flies_sound::EmitterId {
        *self.next_id = self.next_id.wrapping_add(1);
        let id = *self.next_id;
        let emitter = pz_lua_api::bind_audio::sound_system()
            .borrow_mut()
            .with_world_emitters(|we, _| {
                let e = we.get_free();
                e.borrow_mut().set_pos(x, y, z);
                e
            });
        self.emitters.insert(id, emitter);
        id
    }

    fn play_sound_looped_impl(
        &mut self,
        emitter: pz_world::dead_body::flies_sound::EmitterId,
        name: &str,
    ) {
        let Some(e) = self.emitters.get(&emitter).cloned() else {
            return;
        };
        pz_lua_api::bind_audio::sound_system()
            .borrow_mut()
            .with_world_emitters(|_, ctx| {
                e.borrow_mut().play_sound_looped_impl(name, ctx);
            });
    }

    fn set_volume_all(
        &mut self,
        emitter: pz_world::dead_body::flies_sound::EmitterId,
        volume: f32,
    ) {
        if let Some(e) = self.emitters.get(&emitter) {
            e.borrow_mut().set_volume_all(volume);
        }
    }

    fn set_pos(
        &mut self,
        emitter: pz_world::dead_body::flies_sound::EmitterId,
        x: f32,
        y: f32,
        z: f32,
    ) {
        if let Some(e) = self.emitters.get(&emitter) {
            e.borrow_mut().set_pos(x, y, z);
        }
    }

    fn stop_all(&mut self, emitter: pz_world::dead_body::flies_sound::EmitterId) {
        let Some(e) = self.emitters.remove(&emitter) else {
            return;
        };
        pz_lua_api::bind_audio::sound_system()
            .borrow_mut()
            .with_world_emitters(|_, ctx| {
                e.borrow_mut().stop_all(ctx);
            });
    }
}

struct EngineFliesWorld<'a> {
    render: &'a Rc<RefCell<Option<crate::world_render::WorldRender>>>,
    water_flag: Option<pz_world::sprite::IsoFlagType>,
    num_players: i32,
    hooks: EngineFliesHooks<'a>,
}

impl pz_world::dead_body::flies_sound::FliesWorld for EngineFliesWorld<'_> {
    fn building(
        &self,
        square: &pz_world::SquareRef,
    ) -> HostResult<Option<pz_world::defs::BuildingIdx>> {
        let sq = square
            .try_borrow()
            .map_err(|_| RuntimeHostError::Borrowed("FliesSound building square"))?;
        Ok(with_world(|w| {
            w.meta_grid
                .as_ref()
                .and_then(|meta| sq.room_def(meta))
                .and_then(|room| room.building)
        }))
    }

    fn has_chunk(&self, wx: i32, wy: i32) -> HostResult<bool> {
        Ok(with_world(|w| {
            w.cell
                .as_ref()
                .is_some_and(|cell| cell.chunks.contains_key(&(wx, wy)))
        }))
    }

    fn corpse_count(
        &self,
        wx: i32,
        wy: i32,
        z: i32,
        building: Option<pz_world::defs::BuildingIdx>,
        zombie_health_impact: bool,
    ) -> HostResult<i32> {
        let zombie_lookup = |x: i32, y: i32, z: i32| {
            pz_world::dead_body::flies_sound::FliesSoundHooks::zombie_count(&self.hooks, x, y, z)
        };
        with_world(|w| {
            let (Some(cell), Some(meta)) = (w.cell.as_ref(), w.meta_grid.as_ref()) else {
                return Ok(0);
            };
            pz_world::dead_body::corpse_count::get_corpse_count(
                cell,
                meta,
                wx,
                wy,
                z,
                building,
                &|| Ok(pz_world::dead_body::corpse_count::INITIAL_MAX_CORPSE_COUNT),
                zombie_health_impact.then_some(&zombie_lookup as &dyn Fn(i32, i32, i32) -> i32),
            )
        })
    }

    fn corpse_squares(
        &self,
        wx: i32,
        wy: i32,
        z: i32,
        building: Option<pz_world::defs::BuildingIdx>,
    ) -> HostResult<Vec<pz_world::SquareRef>> {
        with_world(|w| {
            let (Some(cell), Some(meta)) = (w.cell.as_ref(), w.meta_grid.as_ref()) else {
                return Ok(Vec::new());
            };
            let Some(chunk) = cell.chunks.get(&(wx, wy)) else {
                return Ok(Vec::new());
            };
            let mut squares = Vec::new();
            for y in 0..8 {
                for x in 0..8 {
                    let Some(square) = chunk.get_grid_square(x, y, z) else {
                        continue;
                    };
                    let selected = {
                        let sq = square
                            .try_borrow()
                            .map_err(|_| RuntimeHostError::Borrowed("FliesSound corpse square"))?;
                        !sq.static_moving.is_empty()
                            && sq.room_def(meta).and_then(|r| r.building) == building
                    };
                    if selected {
                        squares.push(square);
                    }
                }
            }
            Ok(squares)
        })
    }

    fn set_has_flies(&mut self, square: &pz_world::SquareRef, flies: bool) -> HostResult<()> {
        let mut no_render = pz_world::square_mutation::NoMutationHooks;
        let mut render = self
            .render
            .try_borrow_mut()
            .map_err(|_| RuntimeHostError::Borrowed("FliesSound renderer"))?;
        let mut inv = match (render.as_mut(), self.water_flag) {
            (Some(r), Some(water)) => Some(r.invalidation(water, self.num_players)),
            _ => None,
        };
        let hooks: &mut dyn pz_world::square_mutation::RenderSquareHooks = match inv.as_mut() {
            Some(i) => i,
            None => &mut no_render,
        };
        pz_world::dead_body::flies_sound::set_has_flies(square, hooks, flies)
    }

    fn hooks(&mut self) -> &mut dyn pz_world::dead_body::flies_sound::FliesSoundHooks {
        &mut self.hooks
    }
}

/// The parts of the character's `CharacterEnvironment` the world answers
/// from `getCurrentSquare()`, refreshed before its update. TODO(port): the
/// building toxicity, can-see, and the vehicle.
pub(crate) fn fill_square_environment(
    chr: &mut LuaGameCharacter,
    cell: &IsoCell,
    meta: &IsoMetaGrid,
    sprites: Option<&IsoSpriteManager>,
    regions: Option<&Rc<RefCell<pz_world::isoregion::IsoRegions>>>,
    heat_sources: Option<&crate::world_fire::HeatSourceRegistry>,
    hearths: &crate::world_hearths::WorldHearths,
    seated_vehicle: Option<crate::world_vehicles::SeatedVehicleEnv>,
) -> HostResult<()> {
    let cur = chr.path.current_square;
    let sq_owner = cur.and_then(|(x, y, z)| cell.get_grid_square(x, y, z));
    let sq = sq_owner.as_ref().map(|s| s.try_borrow()).transpose()
        .map_err(|_| RuntimeHostError::Borrowed("character square"))?;
    let regions = regions.map(|r| r.try_borrow()).transpose().map_err(|_| RuntimeHostError::Borrowed("IsoRegions"))?;
    let inside = sq.as_ref().is_some_and(|s| s.room_def(meta).is_some() ||
        regions.as_deref().and_then(|r| s.player_room_size(r)).is_some());
    let size = match &sq {
        Some(square) if chr.is_player() && inside => square.room_size(cell, Some(meta), regions.as_deref())?,
        _ => -1,
    };
    let e = &mut chr.environment;
    e.has_current_square = sq.is_some();
    e.on_last_square = cur.is_some() && cur == chr.vars.last_square;
    e.square_in_room = inside;
    e.room_size = size;
    e.square_have_roof = sq.as_ref().is_some_and(|s| s.have_roof);
    e.square_z = sq.as_ref().map_or(0, |s| s.z);
    e.square_has_chunk = sq.is_some();
    e.square_building = sq
        .as_ref()
        .and_then(|s| s.room_def(meta))
        .and_then(|r| r.building)
        .map(|b| b.0 as u64);
    e.square_room = sq
        .as_ref()
        .filter(|s| s.room_id != -1)
        .map(|s| s.room_id as u64);
    // The rest is what frightens, warms or carries: nothing to a zombie.
    if chr.is_zombie() {
        return Ok(());
    }
    let stress = cur.map_or(0.0, |(x, y, z)| {
        pz_lua_api::bind_zombie::shared_world_sounds()
            .borrow()
            .get_stress_from_sounds(x, y, z)
    });
    let heat = match (cur, heat_sources) {
        (Some((x, y, z)), Some(reg)) if !reg.is_empty() => {
            reg.query_for_square(x, y, z, cell, meta, sprites, regions.as_deref())
        }
        _ => Vec::new(),
    };
    let e = &mut chr.environment;
    e.square_can_see = cur.is_some_and(|(x, y, z)| {
        pz_lua_api::bind_world::square_queries::square_vis(0, x, y, z) & 2 != 0
    });
    e.stress_from_sounds = stress;
    e.heat_sources = heat;
    if let Some((x, y, z)) = cur {
        e.heat_sources.extend(hearths.heat_sources_for(x, y, z));
    }
    if let Some(sv) = seated_vehicle {
        e.in_vehicle = true;
        e.vehicle_has_roof = sv.has_roof;
        e.vehicle_windshield_destroyed = sv.windshield_destroyed;
        e.vehicle_speed_kmh = sv.speed_kmh;
        e.vehicle_inside_temperature = sv.inside_temperature;
    } else {
        e.in_vehicle = false;
        e.vehicle_has_roof = false;
        e.vehicle_windshield_destroyed = false;
        e.vehicle_speed_kmh = 0.0;
        e.vehicle_inside_temperature = 0.0;
    }
    Ok(())
}

/// Live [`pz_pathfind::square_bits::SquareBitsHooks`] wired to loaded
/// barricades (`pz_world::ObjectHooks`), campfire/farming global objects,
/// `BentFences`, and `SafeHouse` rectangles.
pub(crate) struct EngineBitsHooks<'a> {
    objects: pz_world::ObjectHooks<'a>,
    sprites: &'a IsoSpriteManager,
}

impl<'a> EngineBitsHooks<'a> {
    pub(crate) fn new(cell: &'a IsoCell, sprites: &'a IsoSpriteManager) -> Self {
        Self {
            objects: pz_world::ObjectHooks::new(cell, sprites),
            sprites,
        }
    }

    fn sprite_name<'b>(&'b self, obj: &'b pz_world::IsoObject) -> Option<&'b str> {
        if let Some(idx) = obj.sprite.tile_projection() {
            let n = self.sprites.sprites[idx].name();
            if !n.is_empty() {
                return Some(n);
            }
        }
        if let Some(pz_world::objects::SpriteName::Str(s)) = &obj.sprite_name {
            if !s.is_empty() {
                return Some(s.as_str());
            }
        }
        None
    }
}

fn lit_campfire_at((x, y, z): (i32, i32, i32)) -> bool {
    global_object_at("campfire", x, y, z)
        .is_some_and(|o| matches!(o.mod_data.get_str("isLit"), pz_kahlua::Value::Bool(true)))
}

/// Calls `method` on the Lua side of the global object of `system` there.
fn call_global_object(
    lua: &mut LuaManager,
    system: &str,
    method: &str,
    (x, y, z): (i32, i32, i32),
) -> Result<(), String> {
    use pz_kahlua::Value;
    use pz_lua_api::global_objects::{system_by_name, Side};
    let Some(sys) = system_by_name(Side::Server, system) else { return Ok(()) };
    // The Lua system keeps an object of its own with the methods.
    let class = match system {
        "farming" => "SFarmingSystem",
        "campfire" => "SCampfireSystem",
        _ => return Ok(()),
    };
    if !matches!(sys.get_object_at(x, y, z), Ok(Some(_))) {
        return Ok(());
    }
    let Value::Table(class) = lua.thread.globals().get_str(class) else { return Ok(()) };
    let instance = class.get_str("instance");
    if matches!(instance, Value::Nil) {
        return Ok(());
    }
    let find = lua.thread.table_get(&instance, &Value::str("getLuaObjectAt")).map_err(|e| format!("{e:?}"))?;
    let at = [instance, Value::Num(f64::from(x)), Value::Num(f64::from(y)), Value::Num(f64::from(z))];
    let object = lua.thread.call1(&find, &at).map_err(|e| format!("{e:?}"))?;
    if matches!(object, Value::Nil) {
        return Ok(());
    }
    let method = lua.thread.table_get(&object, &Value::str(method)).map_err(|e| format!("{e:?}"))?;
    if !matches!(method, Value::Nil) {
        lua.thread.call1(&method, &[object]).map_err(|e| format!("{e:?}"))?;
    }
    Ok(())
}

fn global_object_at(
    name: &str,
    x: i32,
    y: i32,
    z: i32,
) -> Option<Rc<pz_lua_api::global_objects::GlobalObject>> {
    use pz_lua_api::global_objects::{none_near, system_by_name, Side};
    for side in [Side::Client, Side::Server] {
        if none_near(side, x, y) {
            continue;
        }
        if let Some(sys) = system_by_name(side, name) {
            if let Ok(Some(obj)) = sys.get_object_at(x, y, z) {
                return Some(obj);
            }
        }
    }
    None
}

impl pz_pathfind::square_bits::SquareBitsHooks for EngineBitsHooks<'_> {
    fn is_barricaded(&self, sq: &pz_world::IsoGridSquare, obj: &pz_world::IsoObject) -> bool {
        self.objects.object_barricaded(sq, obj)
    }

    fn has_lit_campfire(&self, sq: &pz_world::IsoGridSquare) -> bool {
        if lit_campfire_at((sq.x, sq.y, sq.z)) {
            return true;
        }
        sq.objects.iter().any(|slot| {
            slot.owner_slot().try_borrow().is_ok_and(|o| {
                matches!(o.kind, pz_world::ObjectKind::Fire(ref f) if f.perm && !f.smoke)
            })
        })
    }

    fn has_farming_plant(&self, sq: &pz_world::IsoGridSquare) -> bool {
        global_object_at("farming", sq.x, sq.y, sq.z).is_some()
    }

    fn bent_fences_enabled(&self) -> bool {
        pz_lua_api::bind_bent_fences::shared_bent_fences()
            .try_borrow()
            .is_ok_and(|bf| bf.is_enabled())
    }

    fn is_unbent_object(&self, _sq: &pz_world::IsoGridSquare, obj: &pz_world::IsoObject) -> bool {
        let Some(name) = self.sprite_name(obj) else {
            return false;
        };
        pz_lua_api::bind_bent_fences::shared_bent_fences()
            .try_borrow()
            .is_ok_and(|bf| bf.is_unbent_tile(name))
    }

    fn in_safehouse(&self, sq: &pz_world::IsoGridSquare) -> bool {
        pz_lua_api::bind_safehouse::is_in_safehouse(sq.x, sq.y)
    }
}

/// `PathfindNative.addChunkToWorld(chunk)`.
fn add_chunk_to_pathfinder(
    h: &mut pz_pathfind::host::PathHost,
    cell: &IsoCell,
    meta: &IsoMetaGrid,
    sprites: &IsoSpriteManager,
    wx: i32,
    wy: i32,
    load_id: i16,
) {
    let Some(chunk) = cell.chunks.get(&(wx, wy)) else {
        return;
    };
    let hooks = EngineBitsHooks::new(cell, sprites);
    match pz_pathfind::square_bits::SquareBits::new(sprites, meta, cell, &hooks) {
        Ok(bits) => h.service_mut().add_chunk_to_world(chunk, load_id, &bits),
        Err(e) => eprintln!("ERROR: PathfindNative.addChunkToWorld: {e}"),
    }
}

/// `PathfindSquareHooks` that queue the square and chunk changes of a
/// mutation for the pathfinder, applied after it with
/// [`QueuedPathfind::apply`].
#[derive(Default)]
pub(crate) struct QueuedPathfind {
    squares: Vec<(i32, i32, i32)>,
    chunks: Vec<(i32, i32)>,
}

impl pz_world::square_mutation::PathfindSquareHooks for QueuedPathfind {
    fn square_changed(&mut self, _cell: &IsoCell, sq: (i32, i32, i32)) {
        self.squares.push(sq);
    }
    // TODO(port): `map_collision_square_changed` (the population's
    // `MapCollisionData.squareChanged`).
    fn add_chunk_to_world(&mut self, _cell: &IsoCell, wx: i32, wy: i32) {
        self.chunks.push((wx, wy));
    }
}

impl QueuedPathfind {
    /// `PathfindNative.squareChanged` / `addChunkToWorld` for what was
    /// queued, in order.
    pub(crate) fn apply(self, h: &mut pz_pathfind::host::PathHost, sprites: &IsoSpriteManager) {
        if self.squares.is_empty() && self.chunks.is_empty() {
            return;
        }
        with_world(|w| {
            let (Some(meta), Some(cell)) = (w.meta_grid.as_ref(), w.cell.as_ref()) else {
                return;
            };
            let bits_hooks = EngineBitsHooks::new(cell, sprites);
            let mut m = pz_pathfind::mutation_hooks::PathfindMutationHooks {
                service: h.service_mut(),
                sprites,
                meta,
                bits_hooks: &bits_hooks,
            };
            for sq in self.squares {
                m.square_changed(cell, sq);
            }
            for (wx, wy) in self.chunks {
                m.add_chunk_to_world(cell, wx, wy);
            }
        });
    }
}

/// The characters a finished path request goes to.
struct Movers<'a> {
    zombies: &'a mut pz_characters::CharacterList<LuaItem>,
}

impl pz_pathfind::host::MoverAccess for Movers<'_> {
    fn with_mover(
        &mut self,
        id: pz_pathfind::host::CharacterId,
        f: &mut dyn FnMut(&mut dyn pz_pathfind::mover::PathMover),
    ) {
        if let Some(z) = self.zombies.iter_mut().find(|z| z.id == id) {
            f(&mut **z);
            return;
        }
        for p in local_players().into_iter().flatten() {
            if p.borrow().id == id {
                if let Ok(mut c) = p.try_borrow_mut() {
                    f(&mut *c);
                }
                return;
            }
        }
    }
}

/// A local player's `PlayerUpdate` events to Lua.
fn fire_player_events(
    lua: &mut LuaManager,
    p: &LuaGameCharacterRef,
    events: Vec<pz_characters::character::player::PlayerEvent>,
) {
    use pz_characters::character::player::PlayerEvent;
    let pv = character_value(p);
    for e in events {
        match e {
            PlayerEvent::LuaEvent(name) => {
                lua.trigger_event(name, std::slice::from_ref(&pv));
            }
            PlayerEvent::UpdateSoundListener { position, count_rooms } => {
                if count_rooms {
                    let count = with_world(|w| w.meta_grid.as_ref().map_or(0, |m|
                        m.count_nearby_buildings_rooms(position[0], position[1])));
                    p.borrow_mut().player.num_nearby_buildings_rooms = count as f32;
                }
                let p = p.borrow();
                let slots = pz_lua_api::bind_players::num_players().min(p.player.player_index);
                let index = (0..slots).filter(|&i| pz_lua_api::bind_players::player(i as usize).is_some()).count();
                let scripts = pz_lua_api::bind_registry::shared_script_manager();
                let deaf = p.has_trait(&scripts, "DEAF").unwrap_or(false);
                pz_lua_api::bind_audio::sound_system().borrow_mut()
                    .update_player_listener(index as i32, position, deaf);
            }
            PlayerEvent::UpdateMusic { inside, now_ms, panic } => {
                let p = p.borrow();
                let events = &p.player.music_intensity_events;
                if inside {
                    pz_lua_api::bind_audio::intensity_config().borrow().trigger(Some("InsideBuilding"), events);
                }
                events.update_at(now_ms);
                let levels = &p.player.music_threat_levels;
                levels.update_from_player(&p, panic);
                pz_lua_api::bind_audio::threat_config().borrow().update_levels(levels);
            }
            PlayerEvent::ContextKey { millis } => {
                lua.trigger_event("OnContextKey", &[pv.clone(), Value::Num(millis)]);
            }
            PlayerEvent::PressWalkTo => {
                lua.trigger_event(
                    "OnPressWalkTo",
                    &[Value::from(0), Value::from(0), Value::from(0)],
                );
            }
            PlayerEvent::StopActionQueue(reason) => {
                pz_lua_api::timed_actions::cancel(&mut lua.thread, p, reason);
            }
            PlayerEvent::ContextualAction(action) => {
                if let Err(e) = pz_lua_api::contextual_action::perform(lua, p, &action) {
                    (lua.thread.log)(&format!("IsoPlayer.performContextualAction: {e}"));
                }
            }
            // TODO(port): reload/rack, the reticle mode, dirt and the
            // cursor.
            _ => {}
        }
    }
}

/// The engine saves chunks and population between the borrow-scoped file
/// phases below. Lua events run directly between those scopes, while
/// their live world, `Core` and `GameTime` remain accessible.
/// Callback capturing `SavefileThumbnail.create(player)` pixels during save.
pub type ThumbnailCapture<'a> =
    &'a mut dyn FnMut(usize) -> Option<pz_core::thumbnail::Thumbnail>;

#[derive(Default)]
struct QuitSaveHooks<'a> {
    capture: Option<ThumbnailCapture<'a>>,
}

impl pz_lua_api::world_save::SaveGameHooks for QuitSaveHooks<'_> {
    /// Already done after `OnSave` by [`IsoWorld::save_on_quit`], before
    /// the cell's files (the streamer borrows the same live meta grid).
    fn save_chunks(&mut self, _meta: &IsoMetaGrid) {}

    fn capture_thumbnail(&mut self, player: usize) -> Option<pz_core::thumbnail::Thumbnail> {
        self.capture.as_mut().and_then(|f| f(player))
    }
}

/// `f` with the save's view of the world. The live meta grid is lent only
/// for one file phase: no reference to it, `GameTime` or `Core` crosses
/// either Lua event.
fn with_save_game<R>(
    world: &mut IsoWorld,
    sandbox: &[u8],
    can_save_players: bool,
    reanimated: Option<&[Vec<u8>]>,
    f: impl FnOnce(&mut pz_lua_api::world_save::SaveGame<'_>) -> R,
) -> Option<R> {
    let gt = pz_lua_api::bind_climate::shared_game_time();
    let core = pz_lua_api::bind_core::shared_core();
    with_world(|w| {
        let has_cell = w.cell.is_some();
        let meta = w.meta_grid.as_mut()?;
        let (gt, core) = (gt.borrow(), core.borrow());
        let world_gen_params = world.world_gen_params.borrow();
        let players: Vec<bool> = local_players().iter().map(Option::is_some).collect();
        let mut g = pz_lua_api::world_save::SaveGame {
            save_dir: &world.save_dir,
            no_save: core.is_no_save(),
            has_cell,
            game_map: Some(&core.game_map),
            sandbox,
            game_time: &gt,
            core: &core,
            meta,
            meta_world: &world.meta_world,
            spawned_zones: &world.spawned_zones,
            uuids: &mut world.uuids,
            players: world.player_db.as_mut(),
            can_save_players,
            reanimated,
            world_gen: &world_gen_params,
            instance_tracker: &world.instance_tracker,
            cache_dir: Some(&world.cache_dir),
            meta_tracker: &world.meta_tracker.borrow(),
            statistics: &world.statistics,
            local_players: &players,
            on_game_thread: true,
        };
        Some(f(&mut g))
    })
}

impl IsoWorld {
    /// `IngameState.updateInternal` on `Core.exiting`: the local players'
    /// rows, `GameWindow.save(true)` and `OnPostSave`
    /// (`world_save::save_on_quit`).
    ///
    /// Each file phase releases the singletons before Lua runs. `OnSave`
    /// observes the live world after the prelude and before the chunks,
    /// cell and population, so its changes reach the saved files.
    pub fn save_on_quit(&mut self, lua: &mut LuaManager) -> pz_characters::character::save::CharacterPersistenceResult<()> {
        self.save_on_quit_with_thumbnail(lua, None)
    }

    pub fn save_on_quit_with_thumbnail(
        &mut self,
        lua: &mut LuaManager,
        thumbnail: Option<ThumbnailCapture<'_>>,
    ) -> pz_characters::character::save::CharacterPersistenceResult<()> {
        self.save_quit_phases(lua, false, thumbnail)
    }

    /// The first post-save block of `GameWindow.exit` checks the current
    /// cell after saving. App.close performs the second, independent check.
    /// Ordinary IngameState quit retains its existing unconditional callback.
    pub(crate) fn save_on_window_close(&mut self, lua: &mut LuaManager) -> pz_characters::character::save::CharacterPersistenceResult<()> {
        self.save_on_window_close_with_thumbnail(lua, None)
    }

    pub(crate) fn save_on_window_close_with_thumbnail(
        &mut self,
        lua: &mut LuaManager,
        thumbnail: Option<ThumbnailCapture<'_>>,
    ) -> pz_characters::character::save::CharacterPersistenceResult<()> {
        self.save_quit_phases(lua, true, thumbnail)
    }

    fn save_quit_phases(
        &mut self,
        lua: &mut LuaManager,
        require_current_cell: bool,
        thumbnail: Option<ThumbnailCapture<'_>>,
    ) -> pz_characters::character::save::CharacterPersistenceResult<()> {
        let sim = FrameSim::capture();
        let sandbox = self.sandbox_save_bytes(lua);
        // `PlayerDB.saveLocalPlayersForce()`, then `canSavePlayers = false`.
        self.save_local_players(&sim, "PlayerDB.saveLocalPlayersForce")?;
        if let Some(db) = self.player_db.as_mut() {
            db.can_save_players = false;
        }
        // Queue active virtual vehicles onto the streamer before saving chunks.
        self.save_virtual_vehicles();
        // `ObjectIDManager.checkForSaveDataFile(true)` & `ImportantAreaManager.saveDataFile()`.
        let no_save = pz_lua_api::bind_core::shared_core().borrow().is_no_save();
        if let Err(e) = self
            .object_ids
            .save_file(&self.save_dir, crate::iso_world::WORLD_VERSION, true, no_save)
        {
            self.log_update_error(format!("ObjectIDManager.save: {e}"));
        }
        if let Err(e) =
            self.important_areas
                .save_file(&self.save_dir, crate::iso_world::WORLD_VERSION, no_save)
        {
            self.log_update_error(format!("ImportantAreaManager.save: {e}"));
        }
        // `saveLocalPlayersForce` above already queued them.
        let mut report = self.game_window_save(lua, &sandbox, false, thumbnail)?;
        // Ordinary quitting keeps its callback even when saving is disabled
        // or the prelude threw. Window close rereads currentCell at this
        // separate native block. The WORLD borrow ends before callbacks run.
        if !require_current_cell || with_world(|w| w.cell.is_some()) {
            lua.trigger_event("OnPostSave", &[]);
        }
        for e in report.errors.drain(..) {
            self.log_update_error(e);
        }
        Ok(())
    }

    /// `PlayerDB.savePlayersAsync()` with the streamer's store: each local
    /// player's row (`PlayerData.set`: `IsoPlayer.save`), a new id for a
    /// player without one, then the row. A player whose save throws is
    /// logged and skipped; a port failure is returned.
    fn save_local_players(&mut self, sim: &FrameSim, what: &str) -> pz_characters::character::save::CharacterPersistenceResult<()> {
        let mut rows: Vec<(usize, pz_lua_api::player_db::PlayerData)> = Vec::new();
        {
            let sm = pz_lua_api::bind_registry::shared_script_manager();
            let chars = shared_characters();
            let mut errors = Vec::new();
            if let Some(tables) = self.save_tables.as_ref() {
                for (n, p) in local_players().iter().enumerate() {
                    let Some(p) = p else { continue };
                    let items: &dyn pz_inventory::env::ItemEnv = self.items.as_ref().ok_or(
                        pz_inventory::floor_drop::RuntimeHostError::Unsupported {
                            operation: "actual player save item environment", kind: None,
                        })?;
                    let env = pz_characters::character::save::SaveEnv { items, tables };
                    let r = pz_lua_api::world_save::local_player_data_ref(
                        p,
                        self.player_sql_ids[n],
                        &sm,
                        &chars,
                        sim,
                        &env,
                    );
                    match r {
                        Ok(d) => rows.push((n, d)),
                        Err(e) => {
                            if e.is_host_fault() { return Err(e); }
                            errors.push(format!("{what}: IsoPlayer.save: {e}"));
                        }
                    }
                }
            }
            for e in errors {
                self.log_exception(e);
            }
        }
        let mut data: Vec<pz_lua_api::player_db::PlayerData> =
            rows.iter().map(|(_, d)| d.clone()).collect();
        if let Some(db) = self.player_db.as_mut() {
            for player in &mut data {
                db.save_player(player);
            }
        }
        // A new player keeps the id its first save gave it.
        for ((n, _), d) in rows.iter().zip(&data) {
            self.player_sql_ids[*n] = d.sql_id;
        }
        Ok(())
    }

    /// `GameWindow.save(doCharacter)` during play: the Lua `save` global
    /// and `SleepingEvent.wakeUp`, run after the update that asked for it
    /// ([`pz_lua_api::bind_game_window::take_save_request`]).
    /// `doCharacter` reaches only `IsoCell.save`, which does not read it.
    /// `IsoCell.save` asks `PlayerDB.savePlayers()` with
    /// `canSavePlayers`, which the world start sets.
    pub fn save_during_play(&mut self, lua: &mut LuaManager) -> pz_characters::character::save::CharacterPersistenceResult<()> {
        self.save_during_play_with_thumbnail(lua, None)
    }

    pub fn save_during_play_with_thumbnail(
        &mut self,
        lua: &mut LuaManager,
        thumbnail: Option<ThumbnailCapture<'_>>,
    ) -> pz_characters::character::save::CharacterPersistenceResult<()> {
        let sandbox = self.sandbox_save_bytes(lua);
        let can_save_players = self.player_db.as_ref().is_some_and(|db| db.can_save_players);
        let mut report = self.game_window_save(lua, &sandbox, can_save_players, thumbnail)?;
        // `GlobalObject.save` and `wakeUp` log what `GameWindow.save` throws.
        for e in report.errors.drain(..) {
            self.log_update_error(e);
        }
        Ok(())
    }

    /// `map_sand.bin`'s bytes (`SandboxOptions.save`).
    fn sandbox_save_bytes(&self, lua: &mut LuaManager) -> Vec<u8> {
        let world_version = pz_classfile::Jar::open(self.game_dir.join("projectzomboid.jar"))
            .ok()
            .and_then(|j| pz_sandbox::save_bin::world_version(&j).ok())
            .unwrap_or(crate::iso_world::WORLD_VERSION);
        crate::iso_world::sandbox(lua)
            .map(|sb| sb.borrow().save_bin(world_version, &self.preset))
            .unwrap_or_default()
    }

    /// `ReanimatedPlayers.saveReanimatedPlayers`: encodes every tracked
    /// reanimated player plus any live reanimated player in `self.zombies`
    /// for `reanimated.bin`. Returns `None` if save tables/items are absent
    /// or serialization throws (logged).
    pub(crate) fn reanimated_players_to_save(&mut self, sim: &FrameSim) -> Option<Vec<Vec<u8>>> {
        let (Some(tables), Some(items)) = (self.save_tables.as_ref(), self.items.as_ref()) else {
            return None;
        };
        let sm = pz_lua_api::bind_registry::shared_script_manager();
        let chars = shared_characters();
        let chars_ref = chars.borrow();
        let env = pz_characters::character::save::SaveEnv { items, tables };
        let sprites = self.sprites.clone();
        let on_stairs = |z: &LuaGameCharacter| {
            let Some(sp) = sprites.as_ref() else { return false };
            let Ok(sp) = sp.try_borrow() else { return false };
            let (x, y, z_lvl) = (
                pz_world::java::fastfloor(z.vars.x),
                pz_world::java::fastfloor(z.vars.y),
                pz_world::java::fastfloor(z.vars.z),
            );
            with_world(|w| {
                w.cell
                    .as_ref()
                    .and_then(|c| c.get_grid_square(x, y, z_lvl))
                    .is_some_and(|sq| sq.borrow().has_stairs(&sp))
            })
        };
        match pz_characters::character::save::reanimated_players_to_save(
            &sm,
            &chars_ref,
            sim,
            &env,
            &mut self.reanimated_players,
            &mut self.zombies,
            &on_stairs,
        ) {
            Ok(records) => Some(records),
            Err(e) => {
                drop(chars_ref);
                self.log_exception(format!("ReanimatedPlayers.saveReanimatedPlayers: {e}"));
                None
            }
        }
    }

    /// `GameWindow.save`: the files before `OnSave`, the event, the cell,
    /// the population and the rest (`world_save`).
    fn game_window_save(
        &mut self,
        lua: &mut LuaManager,
        sandbox: &[u8],
        can_save_players: bool,
        thumbnail: Option<ThumbnailCapture<'_>>,
    ) -> pz_characters::character::save::CharacterPersistenceResult<pz_lua_api::world_save::SaveReport> {
        use pz_lua_api::world_save::{
            save_game_before_event, save_game_cell_actual as save_game_cell, save_game_finish, SaveReport,
        };
        if let Some(stash) = pz_lua_api::bind_stash::snapshot_state() {
            self.meta_world.stash = Some(stash);
        }
        if let Some(rds) = pz_lua_api::bind_randomized_world::snapshot_unique_rds_spawned() {
            self.meta_world.unique_rds_spawned = rds;
        }
        // The hot saves before this one hold older versions of its files.
        self.wait_for_files();
        let report = match with_save_game(self, sandbox, can_save_players, None, |g| save_game_before_event(g)) {
            Some(Ok(mut report)) => {
                if report.saved {
                    lua.trigger_event("OnSave", &[]);
                    self.with_stream(|s, cell, ctx| {
                        s.wait_for_saves(ctx);
                        s.save_chunk_maps(cell, ctx);
                    });
                    self.hand_off_events();
                    self.wait_for_files();
                    let sim = FrameSim::capture();
                    let reanimated = self.reanimated_players_to_save(&sim);
                    let mut hooks = QuitSaveHooks { capture: thumbnail };
                    match with_save_game(self, sandbox, can_save_players, reanimated.as_deref(), |g| save_game_cell(g,&mut hooks,&mut report)) {
                        Some(Ok(()))=>{},
                        Some(Err(error))=>return Err(error.into()),
                        None=>return Err(pz_inventory::floor_drop::RuntimeHostError::InvalidHostState("actual save world disappeared after OnSave").into()),
                    }
                    let waiting = self.with_population(&sim, false, &mut |pop, host, _| {
                        let made = pop.manager.create_incoming(host, None);
                        pop.save(&host.zombies.infos());
                        made
                    });
                    if let Some(Err(e)) = waiting {
                        self.log_exception(e);
                    }
                    self.save_animals(&sim);
                    self.update_regions(None);
                    // `WorldMapVisited.SaveAll()`: explored areas reach disk
                    // before `IngameState.exit` runs `WorldMap.Reset()`.
                    pz_lua_api::worldmap::visited::save_all();
                    pz_lua_api::worldmap::symbols::save_all();
                    // `ZomboidRadio.getInstance().Save()`, right after
                    // `MapCollisionData.save()` and `SGlobalObjects.save()`.
                    self.save_radio();
                    let no_save = pz_lua_api::bind_core::shared_core().borrow().is_no_save();
                    if let Err(e) =
                        pz_lua_api::bind_global_moddata::save_file(&self.save_dir, no_save)
                    {
                        report.errors.push(e);
                    }
                    with_save_game(self, sandbox, can_save_players, None, |g| {
                        save_game_finish(g, &mut hooks, &mut report)
                    });
                }
                report
            }
            Some(Err(e)) => {
                eprintln!("ERROR: GameWindow.save: {e}");
                SaveReport {
                    saved: true,
                    errors: vec![format!("GameWindow.save: {e}")],
                    ..Default::default()
                }
            }
            None => SaveReport::default(),
        };
        // `IsoCell.save`'s `PlayerDB.savePlayers()`.
        if report.force_save_players {
            if let Some(db) = self.player_db.as_mut() {
                db.save_players();
            }
        }
        Ok(report)
    }

    /// Until what was saved in background is in the disk.
    fn wait_for_files(&mut self) {
        let Some(files) = self.files.as_ref() else { return };
        files.flush();
        for (path, e) in files.take_errors() {
            self.log_update_error(format!("saving {}: {e}", path.display()));
        }
    }

    /// The stops of `IngameState.exit`: `WorldStreamer.stop` (the queued
    /// saves, then every chunk's `removeFromWorld`),
    /// `ZombiePopulationManager.stop`, the pathfinder, then
    /// `PlayerDB.close` and `VehiclesDB2.Reset` (`world_save::close_stores`).
    pub fn stop(&mut self) {
        self.house_alarms.stop();
        self.zombie_sounds.stop();
        self.object_sounds.stop();
        self.fire_sounds.stop_all();
        self.heat_sources.clear();
        if !self.flies_emitters.is_empty() {
            let emitters: Vec<_> = self.flies_emitters.drain().map(|(_, e)| e).collect();
            pz_lua_api::bind_audio::sound_system()
                .borrow_mut()
                .with_world_emitters(|_, ctx| {
                    for e in emitters {
                        e.borrow_mut().stop_all(ctx);
                    }
                });
        }
        self.flies_sound.reset();
        pz_lua_api::bind_audio::sound_system().borrow_mut()
            .with(|_, ctx| self.ambient_parameters.stop(ctx));
        // Invalidate the installed provider before teardown can run actions;
        // retained old service handles fail their distinct session token.
        let retired_floor = pz_lua_api::bind_character_sim::reset_floor_world();
        pz_lua_api::bind_tile_overlays::install_overlay_invalidator(None);
        let old_engine_floor = self.floor_world.take();
        self.floor_session = None;
        let mut retired = pz_entity::RetiredComponents::new();
        retired.push_payload(Box::new((retired_floor, old_engine_floor)));
        pz_inventory::component_host::retire_components(retired);
        self.with_stream(|s, cell, ctx| s.stop(cell, ctx));
        self.hand_off_events();
        self.wait_for_files();
        // TODO(port): `LightingThread.stop`, `AnimalPopulationManager.stop`,
        // `AnimalInstanceManager.stop`, `IsoPuddles.freeHMTextureBuffer`.
        if let Some(p) = self.population.as_mut() {
            p.stop();
        }
        self.pathfind = None;
        let pending = self
            .streamer
            .as_mut()
            .map(|s| s.take_vehicle_queue())
            .unwrap_or_default();
        let r = pz_lua_api::world_save::close_stores(
            self.player_db.as_mut(),
            &mut self.vehicles,
            pending,
        );
        for (_, e) in r.errors {
            self.log_update_error(format!("VehiclesDB2.Reset: {e}"));
        }
        self.clear_regions();
        self.reanimated_players.clear();
        // IngameState.exit retires both global-object registries. Native
        // close also takes this path without rebuilding the Lua environment.
        pz_lua_api::global_objects::reset_single_player_packets();
        for side in [
            pz_lua_api::global_objects::Side::Client,
            pz_lua_api::global_objects::Side::Server,
        ] {
            pz_lua_api::global_objects::reset(side);
        }
        pz_lua_api::global_objects_save::set_save_dir(None);
        pz_lua_api::bind_fish_school::reset();
    }

    /// `MapCollisionData.instance.updateGameState()` (`GameWindow.logic`).
    pub fn update_game_state(&mut self, no_save: bool, paused: bool) {
        if let Some(p) = self.population.as_mut() {
            p.update_game_state(no_save, paused);
        }
    }
}

#[cfg(test)]
mod quit_save_tests {
    use super::*;
    use pz_core::core::Core;
    use pz_core::game_time::GameTime;
    use pz_kahlua::NativeFunction;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    struct Fixture {
        dir: PathBuf,
        old_core: Rc<RefCell<Core>>,
        old_time: Rc<RefCell<GameTime>>,
        old_world: pz_lua_api::bind_world::WorldState,
    }

    impl Fixture {
        fn new(no_save: bool, mode: &str, has_cell: bool) -> (Self, IsoWorld, LuaManager) {
            let dir = std::env::temp_dir().join(format!(
                "pz-engine-quit-save-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let old_core = pz_lua_api::bind_core::shared_core();
            let old_time = pz_lua_api::bind_climate::shared_game_time();
            let old_world = with_world(std::mem::take);
            let mut core = Core::default();
            core.set_no_save(no_save);
            let initializers = [("SANDBOX", "Sandbox"), ("TUTORIAL", "Tutorial"), ("TEST_LAST_STAND", "LastStand")]
                .map(|(field, id)| pz_classfile::StaticInit {
                    class: "zombie/core/GameMode".into(),
                    field: field.into(),
                    value: pz_classfile::Value::Call {
                        class: "zombie/core/GameMode".into(),
                        name: "registerBase".into(),
                        descriptor: "(Ljava/lang/String;)Lzombie/core/GameMode;".into(),
                        args: vec![pz_classfile::Value::Str(id.into())],
                    },
                });
            let modes = Rc::new(pz_scripts::native_game_modes::NativeGameModeStatics::from_class_initializers(&initializers).unwrap());
            core.install_game_mode_statics(modes).unwrap();
            core.set_game_mode(mode).unwrap();
            pz_lua_api::bind_core::install_core(Rc::new(RefCell::new(core)));
            pz_lua_api::bind_climate::install_game_time(Rc::new(RefCell::new(GameTime::default())));
            pz_lua_api::bind_players::reset();
            pz_lua_api::bind_world::set_meta_grid(Some(IsoMetaGrid::with_bounds(0, 0, 1, 1)));
            pz_lua_api::bind_world::set_cell(has_cell.then(IsoCell::default));
            let fs = Rc::new(RefCell::new(pz_fs::GameFs::new(&dir)));
            fs.borrow_mut().set_cache_dir(&dir);
            let lua = LuaManager::init(fs).unwrap();
            let world = IsoWorld::new(&dir, &dir, dir.clone());
            (
                Fixture {
                    dir,
                    old_core,
                    old_time,
                    old_world,
                },
                world,
                lua,
            )
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            with_world(|w| *w = std::mem::take(&mut self.old_world));
            pz_lua_api::bind_core::install_core(self.old_core.clone());
            pz_lua_api::bind_climate::install_game_time(self.old_time.clone());
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn run_lua(lua: &mut LuaManager, source: &str) {
        // `assert` is defined by the installed game's stdlib.lua, which
        // this synthetic fixture deliberately does not contain.
        let source = format!(
            "local function check(c) if not c then error('save check failed') end end\n{source}"
        );
        let f = pz_kahlua::stdlib::load_string(
            &source,
            Some("quit-save-test"),
            lua.thread.globals().clone(),
        )
        .unwrap();
        lua.thread.pcall(&f, &[]).unwrap();
    }

    #[test]
    fn queued_simulation_stop_cancels_the_actual_action_once_before_its_tick() {
        let (_fixture, mut world, mut lua) = Fixture::new(true, "Sandbox", false);
        let sm = pz_lua_api::bind_registry::shared_script_manager();
        let character = Rc::new(RefCell::new(LuaGameCharacter::new(
            &sm,
            pz_characters::CharacterKind::Player,
        )));
        lua.thread
            .globals()
            .set_str("player", character_value(&character));
        run_lua(
            &mut lua,
            r#"
            stopped=0; updated=0
            T={}; T.__index=T
            function T:isValid() return true end
            function T:waitToStart() return false end
            function T:start() end
            function T:update() updated=updated+1 end
            function T:stop()
                stopped=stopped+1
                check(player:getCharacterActions():contains(self.action))
                player:setIsFarming(false)
            end
            a=setmetatable({maxTime=100,character=player},T)
            a.action=LuaTimedActionNew.new(a,player)
            player:setIsFarming(true)
            player:StartAction(a.action)
        "#,
        );
        let sim = FrameSim::capture();
        sim.events.borrow_mut().push(SimEvent::StopAllActionQueue);
        world.fire_sim_events(&mut lua, Some(&character), &sim);
        pz_lua_api::timed_actions::update(&mut lua.thread, &character);
        world.fire_sim_events(&mut lua, Some(&character), &sim);
        run_lua(&mut lua, "check(stopped==1 and updated==0 and not player:isFarming() and player:getCharacterActions():isEmpty())");
    }

    struct HostFaultState;
    impl pz_characters::character::state::State<LuaItem> for HostFaultState {
        fn id(&self) -> pz_characters::character::state::StateId {
            pz_characters::character::state::StateId("tests.EngineWorldItemHostFault")
        }
        fn anim_event(
            &self,
            _: &mut LuaGameCharacter,
            cx: &mut pz_characters::character::state::StateCx<'_, LuaItem>,
            _: &pz_anim::AnimEventRecord,
        ) {
            cx.ctx.event(SimEvent::ContainerUpdate);
            cx.record_host_error(pz_inventory::floor_drop::RuntimeHostError::Borrowed(
                "engine actual-state fixture",
            ));
        }
    }
    static HOST_FAULT_STATE: HostFaultState = HostFaultState;

    #[test]
    fn actual_state_host_fault_prevents_queued_lua_animation_callback_and_retains_type() {
        let (_fixture, mut world, mut lua) = Fixture::new(true, "Sandbox", false);
        let sm = pz_lua_api::bind_registry::shared_script_manager();
        let chars = shared_characters();
        let character = Rc::new(RefCell::new(LuaGameCharacter::new(
            &sm,
            pz_characters::CharacterKind::Player,
        )));
        lua.thread
            .globals()
            .set_str("player", character_value(&character));
        run_lua(
            &mut lua,
            r#"
            animationCallbacks=0; completedPrefixCallbacks=0
            Events.OnContainerUpdate.Add(function() completedPrefixCallbacks=completedPrefixCallbacks+1 end)
            T={}; T.__index=T
            function T:isValid() return true end
            function T:waitToStart() return false end
            function T:start() end
            function T:animEvent(name,param) animationCallbacks=animationCallbacks+1 end
            a=setmetatable({maxTime=100,character=player},T)
            a.action=LuaTimedActionNew.new(a,player)
            player:StartAction(a.action)
        "#,
        );
        let sim = FrameSim::capture();
        let mut state_world = pz_characters::character::state::NullWorld;
        {
            let chars = chars.borrow();
            let mut cx = StateCx::new(&sm, &chars, &sim, &mut state_world);
            character
                .borrow_mut()
                .change_state(Some(&HOST_FAULT_STATE), &mut cx);
        }
        let event = pz_anim::AnimEventRecord {
            state_name: None,
            layer_depth: 0,
            track: None,
            event: Rc::new(pz_anim::AnimEvent::named(
                "EngineHostFault",
                pz_anim::AnimEventTime::Percentage,
                0.5,
            )),
        };
        let error = dispatch_player_animation_event(&mut lua, &character, &event, |_| {
            let chars = chars.borrow();
            let mut cx = StateCx::new(&sm, &chars, &sim, &mut state_world);
            character.borrow_mut().on_anim_event(&event, &mut cx);
            cx.state_result()
        })
        .unwrap_err();
        let error = world
            .finish_state_host_fault::<()>(&mut lua, Some(&character), &sim, Vec::new(), error)
            .unwrap_err();
        assert_eq!(
            lua.thread
                .globals()
                .get_str("completedPrefixCallbacks")
                .as_num(),
            Some(1.0)
        );
        assert!(sim.take_events().is_empty());
        assert_eq!(
            error.host().cloned().expect("original Host domain"),
            pz_inventory::floor_drop::RuntimeHostError::Borrowed("engine actual-state fixture")
        );
        assert_eq!(
            lua.thread.globals().get_str("animationCallbacks").as_num(),
            Some(0.0)
        );
        // The same genuine queued action callback is live when the state
        // phase succeeds; no API/callback replacement manufactured the zero.
        dispatch_player_animation_event(&mut lua, &character, &event, |_| Ok(())).unwrap();
        assert_eq!(
            lua.thread.globals().get_str("animationCallbacks").as_num(),
            Some(1.0)
        );
    }

    #[test]
    fn on_save_has_live_unborrowed_owners_and_its_mutations_are_saved() {
        let (fixture, mut world, mut lua) = Fixture::new(false, "Sandbox", true);
        let dir = fixture.dir.clone();
        lua.thread.globals().set_str(
            "checkSaveBoundary",
            Value::Native(NativeFunction::new("checkSaveBoundary", move |_| {
                assert!(dir.join("map_ver.bin").is_file());
                assert!(dir.join("statistics.bin").is_file());
                assert!(!dir.join("map.bin").exists());
                assert!(!dir.join("map_t.bin").exists());
                Ok(0)
            })),
        );
        run_lua(
            &mut lua,
            r#"
            saveCount, postSaveCount = 0, 0
            Events.OnSave.Add(function()
                checkSaveBoundary()
                check(getWorld():getCell() ~= nil)
                check(getWorld():getMetaGrid() ~= nil)
                getGameTime():setTimeOfDay(17.25)
                getCore():setPoisonousBerry("Invented.SaveBerry")
                saveCount = saveCount + 1
            end)
            Events.OnPostSave.Add(function()
                check(getGameTime():getTimeOfDay() == 17.25)
                postSaveCount = postSaveCount + 1
            end)
        "#,
        );
        world.save_on_quit(&mut lua).unwrap();
        assert_eq!(
            lua.thread.globals().get_str("saveCount").as_num(),
            Some(1.0)
        );
        assert_eq!(
            lua.thread.globals().get_str("postSaveCount").as_num(),
            Some(1.0)
        );
        let mut loaded_time = GameTime::default();
        let mut loaded_core = Core::default();
        pz_core::game_time_save::load_map_t_file(
            &mut loaded_time,
            &mut loaded_core,
            &fixture.dir,
            -1,
        )
        .unwrap();
        assert_eq!(loaded_time.time_of_day, 17.25);
        assert_eq!(
            loaded_core.get_poisonous_berry().as_deref(),
            Some("Invented.SaveBerry")
        );
    }

    #[test]
    fn skipped_and_failed_quit_saves_only_deliver_on_post_save() {
        for (no_save, mode, has_cell, fail_prefix) in [
            (true, "Sandbox", true, false),
            (false, "Tutorial", true, false),
            (false, "Sandbox", false, false),
            (false, "Sandbox", true, true),
        ] {
            let (fixture, mut world, mut lua) = Fixture::new(no_save, mode, has_cell);
            if fail_prefix {
                std::fs::create_dir(fixture.dir.join("map_ver.bin")).unwrap();
            }
            run_lua(
                &mut lua,
                r#"
                saveCount, postSaveCount = 0, 0
                Events.OnSave.Add(function() saveCount = saveCount + 1 end)
                Events.OnPostSave.Add(function() postSaveCount = postSaveCount + 1 end)
            "#,
            );
            world.save_on_quit(&mut lua).unwrap();
            assert_eq!(
                lua.thread.globals().get_str("saveCount").as_num(),
                Some(0.0),
                "{no_save} {mode} {has_cell} {fail_prefix}"
            );
            assert_eq!(
                lua.thread.globals().get_str("postSaveCount").as_num(),
                Some(1.0)
            );
            assert!(!fixture.dir.join("map.bin").exists());
            assert!(!fixture.dir.join("map_t.bin").exists());
            assert_eq!(
                world
                    .errors
                    .iter()
                    .any(|e| e.starts_with("GameWindow.save:")),
                fail_prefix
            );
        }
    }

    #[test]
    fn save_on_quit_with_thumbnail_writes_thumb_png() {
        let (fixture, mut world, mut lua) = Fixture::new(false, "Sandbox", true);
        let sm = pz_lua_api::bind_registry::shared_script_manager();
        let player = Rc::new(RefCell::new(LuaGameCharacter::new(
            &sm,
            pz_characters::character::CharacterKind::Player,
        )));
        pz_lua_api::bind_players::set_player(0, Some(player));
        struct ClearPlayer;
        impl Drop for ClearPlayer {
            fn drop(&mut self) {
                pz_lua_api::bind_players::set_player(0, None);
            }
        }
        let _clear = ClearPlayer;
        let mut called = None;
        let mut capture = |player: usize| {
            called = Some(player);
            Some(pz_core::thumbnail::Thumbnail {
                width: 2,
                height: 2,
                rgba: vec![255; 2 * 2 * 4],
            })
        };
        world
            .save_on_quit_with_thumbnail(&mut lua, Some(&mut capture))
            .unwrap();
        assert_eq!(called, Some(0));
        let thumb = std::fs::read(fixture.dir.join("thumb.png")).expect("thumb.png written");
        assert!(thumb.starts_with(b"\x89PNG\r\n\x1a\n"));
    }

    #[test]
    fn fire_sim_events_dispatches_xp_clothing_combat_stats_reanimate_and_errors() {
        let (_fixture, mut world, mut lua) = Fixture::new(true, "Sandbox", false);
        run_lua(
            &mut lua,
            r#"
            clothingCount, itemFallCount, speedHits = 0, 0, 0
            Events.OnClothingUpdated.Add(function(chr)
                if chr ~= nil then clothingCount = clothingCount + 1 end
            end)
            Events.onItemFall.Add(function(it)
                if it ~= nil then itemFallCount = itemFallCount + 1 end
            end)
        "#,
        );
        let sm = pz_lua_api::bind_registry::shared_script_manager();
        let player = Rc::new(RefCell::new(LuaGameCharacter::new(
            &sm,
            pz_characters::character::CharacterKind::Player,
        )));
        player.borrow_mut().id = 101;
        let mut z = LuaGameCharacter::new(&sm, pz_characters::character::CharacterKind::Zombie);
        z.id = 202;
        world.zombies.push(Box::new(z));

        let template =
            pz_inventory::ItemTemplate::new(pz_inventory::ItemClass::Normal, "Base", "Hat");
        let hat = Rc::new(RefCell::new(pz_inventory::InventoryItem::create(
            Rc::new(template),
            1,
        )));

        let sim = FrameSim::capture();
        sim.game_time.borrow_mut().multiplier = 4.0;
        {
            let mut ev = sim.events.borrow_mut();
            ev.push(SimEvent::ClothingUpdated);
            ev.push(SimEvent::ItemFall(hat));
            ev.push(SimEvent::CombatStatistic {
                name: "ZombiesKilled",
                value: 2.0,
            });
            ev.push(SimEvent::ReanimateTimer {
                chr: 202,
                value: 45.0,
            });
            ev.push(SimEvent::SetGameSpeed(1));
            ev.push(SimEvent::Error("synthetic sim error".into()));
        }
        world.fire_sim_events(&mut lua, Some(&player), &sim);

        assert_eq!(
            lua.thread.globals().get_str("clothingCount").as_num(),
            Some(1.0)
        );
        assert_eq!(
            lua.thread.globals().get_str("itemFallCount").as_num(),
            Some(1.0)
        );
        assert_eq!(world.statistics.get("ZombiesKilled"), Some(2.0));
        assert_eq!(world.zombies[0].vars.reanimate_timer, 45.0);
        assert_eq!(sim.game_time.borrow().multiplier, 1.0);
        assert!(world
            .errors
            .iter()
            .any(|e| e == "synthetic sim error"));
    }

    #[test]
    fn reanimated_players_chunk_handoff_moves_between_tracked_and_cell() {
        let (_fixture, mut world, _lua) = Fixture::new(false, "Sandbox", true);
        let sm = pz_lua_api::bind_registry::shared_script_manager();
        let mut z = LuaGameCharacter::new(&sm, pz_characters::CharacterKind::Zombie);
        z.id = 77;
        z.zombie.reanimated_player = true;
        z.vars.x = 18.5; // chunk (2, 3) for CHUNK_WIDTH = 8
        z.vars.y = 26.5;
        world.reanimated_players.push(Box::new(z));

        // Unrelated chunk leaves it tracked.
        world.add_reanimated_players_to_chunk(0, 0);
        assert_eq!(world.reanimated_players.len(), 1);
        assert!(world.zombies.is_empty());

        // Matching chunk moves it into the live cell zombie list.
        world.add_reanimated_players_to_chunk(2, 3);
        assert!(world.reanimated_players.is_empty());
        assert_eq!(world.zombies.len(), 1);
        assert_eq!(world.zombies[0].id, 77);

        // Unloading that chunk moves the live reanimated player back to tracked.
        world.remove_reanimated_players_from_chunk(2, 3);
        assert!(world.zombies.is_empty());
        assert_eq!(world.reanimated_players.len(), 1);
        assert_eq!(world.reanimated_players[0].id, 77);
    }

    #[test]
    fn update_dead_bodies_reanimates_due_corpse_into_live_zombie() {
        let (fixture, mut world, mut lua) = Fixture::new(true, "Sandbox", true);
        let mut body = pz_world::save::visual::IsoDeadBody::for_tests(5.5, 6.5, 0.0);
        body.death_time = 1.0;
        body.reanimate_time = 2.5;
        body.was_zombie = false;
        body.female = true;
        body.crawling = true;
        body.persistent_outfit_id = 77;
        with_world(|w| {
            let cell = w.cell.as_mut().unwrap();
            let mut chunk = pz_world::IsoChunk::new(0, 0);
            let mut sq = pz_world::IsoGridSquare::new(5, 6, 0);
            sq.push_corpse(Rc::new(RefCell::new(body)));
            chunk.set_square(5, 6, 0, Some(sq.into()));
            cell.chunks.insert((0, 0), chunk);
        });
        let mut sim = FrameSim::capture();
        sim.world_age_hours = 3.0;
        assert!(world.zombies.is_empty());
        world.update_dead_bodies(&mut lua, &sim);
        assert_eq!(world.zombies.len(), 1);
        let z = &world.zombies[0];
        assert!((z.vars.x - 5.5).abs() < 1e-4 && (z.vars.y - 6.5).abs() < 1e-4);
        assert!(z.zombie.reanimated_player);
        assert!(z.zombie.female);
        assert!(z.vars.crawling);
        assert_eq!(z.zombie.persistent_outfit_id, 77);
        assert!(with_world(|w| w
            .cell
            .as_ref()
            .unwrap()
            .get_grid_square(5, 6, 0)
            .unwrap()
            .borrow()
            .static_moving
            .is_empty()));
        drop(fixture);
    }

    #[test]
    fn hot_save_ancillary_writes_meta_and_time_files() {
        let (fixture, mut world, _lua) = Fixture::new(false, "Sandbox", true);
        world.hot_save_ancillary(true);
        assert!(world.errors.is_empty(), "errors: {:?}", world.errors);
        assert!(fixture.dir.join("map_meta.bin").exists());
        assert!(fixture.dir.join("map_zone.bin").exists());
        assert!(fixture.dir.join("map_animals.bin").exists());
        assert!(fixture.dir.join("map_t.bin").exists());
    }

    #[test]
    fn player_death_event_forces_awake_and_triggers_lua() {
        let (_fixture, mut world, mut lua) = Fixture::new(true, "Sandbox", false);
        let sm = pz_lua_api::bind_registry::shared_script_manager();
        let chr = Rc::new(RefCell::new(LuaGameCharacter::new(
            &sm,
            pz_characters::CharacterKind::Player,
        )));
        chr.borrow_mut().asleep = true;
        run_lua(
            &mut lua,
            r#"
            deathCount = 0
            Events.OnPlayerDeath.Add(function() deathCount = deathCount + 1 end)
        "#,
        );
        let sim = FrameSim::capture();
        sim.events
            .borrow_mut()
            .push(SimEvent::PlayerDeath { local: true });
        world.fire_sim_events(&mut lua, Some(&chr), &sim);
        assert!(!chr.borrow().asleep);
        assert_eq!(
            lua.thread.globals().get_str("deathCount").as_num(),
            Some(1.0)
        );
    }

    #[test]
    fn all_players_asleep_and_flies_sound_update_and_unload() {
        use pz_characters::character::context::SimContext;
        use pz_world::save::visual::{CorpseVisual, HumanVisual, IsoDeadBody, MovingBase};
        use pz_world::{IsoChunk, IsoGridSquare};

        struct Cleanup;
        impl Drop for Cleanup {
            fn drop(&mut self) {
                pz_lua_api::bind_players::reset();
                pz_lua_api::bind_climate::set_all_players_asleep(false);
                with_world(|w| {
                    w.cell = None;
                    w.meta_grid = None;
                });
                pz_inventory::component_host::drain_retired_components();
            }
        }
        let _cleanup = Cleanup;

        let sm = pz_lua_api::bind_registry::shared_script_manager();
        let p0 = Rc::new(RefCell::new(LuaGameCharacter::new(
            &sm,
            pz_characters::character::CharacterKind::Player,
        )));
        let p1 = Rc::new(RefCell::new(LuaGameCharacter::new(
            &sm,
            pz_characters::character::CharacterKind::Player,
        )));
        assert!(!pz_lua_api::bind_players::all_players_asleep());
        pz_lua_api::bind_players::set_num_players(2);
        pz_lua_api::bind_players::set_player(0, Some(p0.clone()));
        pz_lua_api::bind_players::set_player(1, Some(p1.clone()));
        p0.borrow_mut().asleep = true;
        assert!(!pz_lua_api::bind_players::all_players_asleep());
        assert!(!FrameSim::capture().all_players_asleep());
        p1.borrow_mut().asleep = true;
        assert!(pz_lua_api::bind_players::all_players_asleep());
        assert!(FrameSim::capture().all_players_asleep());
        pz_lua_api::bind_climate::set_all_players_asleep(true);
        assert!(pz_lua_api::bind_climate::climate_settings().all_players_asleep);

        // Set up a 1-chunk world with 21 corpses (rows y=0..3, x=0..7) so
        // sickness_from_corpses_rate(21) = 16 * 0.07 * d > d = food_sickness_decrease.
        let mut cell = IsoCell::default();
        let mut chunk = IsoChunk::new(0, 0);
        for y in 0..8 {
            for x in 0..8 {
                chunk.set_square(x, y, 0, Some(IsoGridSquare::new(x, y, 0).into()));
            }
        }
        for y in 0..3 {
            for x in 0..7 {
                let sq = chunk.get_grid_square(x, y, 0).unwrap();
                sq.borrow_mut().push_corpse(Rc::new(RefCell::new(IsoDeadBody {
                    base: MovingBase {
                        offset_x: 0.0,
                        offset_y: 0.0,
                        x: x as f32,
                        y: y as f32,
                        z: 0.0,
                        dir: 0,
                        mod_data: None,
                    },
                    female: false,
                    was_zombie: true,
                    animal: None,
                    object_id: (-1, 4),
                    persistent_outfit_id: 0,
                    desc: None,
                    visual: CorpseVisual::Human(Box::new(HumanVisual::new(4))),
                    container: None,
                    worn_items: Vec::new(),
                    attached_items: Vec::new(),
                    death_time: 0.0,
                    reanimate_time: -1.0,
                    fall_on_front: false,
                    killed_by_fall: false,
                    was_skeleton: false,
                    angle: 0.0,
                    zombie_rot_stage_at_death: 1,
                    animal_rot_stage_at_death: 0,
                    rotten_texture: String::new(),
                    skel_inv_icon: String::new(),
                    crawling: false,
                    fake_dead: false,
                    ragdoll: None,
                    burn_timer: 0.0,
                    runtime: None,
                })));
            }
        }
        cell.chunks.insert((0, 0), chunk);
        let mut meta = IsoMetaGrid::blank(0, 0, 0, 0);
        meta.create_cell(0, 0);
        with_world(|w| {
            w.cell = Some(cell);
            w.meta_grid = Some(meta);
        });

        pz_lua_api::bind_players::set_num_players(1);
        pz_lua_api::bind_players::set_player(1, None);
        {
            let mut chr = p0.borrow_mut();
            chr.vars.x = 2.5;
            chr.vars.y = 2.5;
            chr.vars.z = 0.0;
            chr.path.current_square = Some((2, 2, 0));
        }

        let temp = std::env::temp_dir().join(format!(
            "pz-flies-sound-{}",
            std::process::id(),
        ));
        let mut world = IsoWorld::new(&temp, &temp, temp.clone());
        world.sprites = Some(Rc::new(RefCell::new(IsoSpriteManager::new(
            pz_world::sprite::test_tables(),
        ))));
        world.chunk_added(0, 0);

        struct FliesSim {
            inner: FrameSim,
            globals: pz_characters::character::ZomboidGlobals,
        }
        impl SimContext for FliesSim {
            fn zomboid_globals(&self) -> &pz_characters::character::ZomboidGlobals {
                &self.globals
            }
            fn thirty_fps_multiplier(&self) -> f32 {
                self.inner.thirty_fps_multiplier()
            }
        }
        let inner = FrameSim::capture();
        let mut globals = inner.zomboid_globals().clone();
        globals.food_sickness_decrease = 0.0015;
        let sim = FliesSim { inner, globals };
        world.update_flies_sound(&sim, 3, false);
        assert!(world.errors.is_empty(), "errors: {:?}", world.errors);
        assert_eq!(world.flies_emitters.len(), 1);
        let middle_has_flies = with_world(|w| {
            w.cell
                .as_ref()
                .and_then(|c| c.get_grid_square(3, 1, 0))
                .is_some_and(|sq| sq.borrow().has_flies)
        });
        assert!(middle_has_flies, "expected middle corpse square (3,1,0) to have flies");

        world.chunk_removed(0, 0);
        assert!(world.flies_emitters.is_empty());
    }

    #[test]
    fn engine_bits_hooks_reports_campfire_farming_bent_fences_and_safehouse() {
        use pz_pathfind::square_bits::SquareBitsHooks;
        use pz_world::objects::{IsoObject, ObjectKind, SpriteName};
        use pz_world::{IsoCell, IsoChunk, IsoGridSquare, IsoSpriteManager};
        use pz_world_states::{BentFences, FenceTileDef};

        pz_lua_api::bind_safehouse::install_safehouses(vec![[10, 20, 5, 5]]);
        let mut bf = BentFences::new(2, 1.0);
        let stages = vec![
            (0, vec!["fencing_01_8".to_string()]),
            (1, vec!["fencing_01_9".to_string()]),
        ];
        bf.add_fence_tiles(
            1,
            &[FenceTileDef {
                dir: Some(pz_world::IsoDirections::N),
                health: 100,
                stages: Some(stages),
                collapsed: None,
                debris: None,
                collapsed_offset: 0,
                collapsed_size_x: 0,
                collapsed_size_y: 0,
                do_smash: false,
            }],
        );
        *pz_lua_api::bind_bent_fences::shared_bent_fences().borrow_mut() = Rc::new(bf);

        let sprites = IsoSpriteManager::new(pz_world::sprite::test_tables());
        let mut cell = IsoCell::default();
        let mut chunk = IsoChunk::new(1, 2);
        let mut sq = IsoGridSquare::new(11, 21, 0);
        sq.objects
            .push(IsoObject::new(1, ObjectKind::Fire(pz_world::fire::IsoFire::permanent()), None).into());
        let mut unbent = IsoObject::new(2, ObjectKind::Object, None);
        unbent.sprite_name = Some(SpriteName::Str("fencing_01_8".to_string()));
        let mut bent = IsoObject::new(3, ObjectKind::Object, None);
        bent.sprite_name = Some(SpriteName::Str("fencing_01_9".to_string()));
        chunk.set_square(3, 5, 0, Some(sq.into()));
        cell.chunks.insert((1, 2), chunk);

        let sq_ref = cell.get_grid_square(11, 21, 0).unwrap();
        let sq_b = sq_ref.borrow();
        let hooks = super::EngineBitsHooks::new(&cell, &sprites);
        assert!(hooks.has_lit_campfire(&sq_b));
        assert!(hooks.in_safehouse(&sq_b));
        assert!(hooks.bent_fences_enabled());
        assert!(hooks.is_unbent_object(&sq_b, &unbent));
        assert!(!hooks.is_unbent_object(&sq_b, &bent));

        let outside = IsoGridSquare::new(50, 50, 0);
        assert!(!hooks.in_safehouse(&outside));
        assert!(!hooks.has_lit_campfire(&outside));

        pz_lua_api::bind_safehouse::install_safehouses(Vec::new());
        *pz_lua_api::bind_bent_fences::shared_bent_fences().borrow_mut() = Rc::default();
    }
}

/// Apply `Meta.dealWithSquareSeen` / `Meta.update` to a batch of newly seen
/// tile coordinates: mark their `RoomDef` explored, mark their `BuildingDef`
/// seen and visited, and stamp `hour_last_seen` on overlapping meta zones.
pub(crate) fn deal_with_squares_seen(
    meta: &mut pz_world::IsoMetaGrid,
    cell: Option<&pz_world::IsoCell>,
    squares: &[(i32, i32, i32)],
    world_age_hours: i32,
) {
    for &(x, y, z) in squares {
        let room_idx = meta
            .get_chunk_data_from_tile(x, y)
            .and_then(|c| c.get_room_at(&meta.room_defs, x, y, z))
            .or_else(|| {
                let sq = cell?.get_grid_square(x, y, z)?;
                let rid = sq.borrow().room_id;
                if rid < 0 {
                    return None;
                }
                meta.get_cell_data(x.div_euclid(256), y.div_euclid(256))?
                    .rooms
                    .get(&rid)
                    .copied()
            });
        if let Some(ridx) = room_idx {
            let room = &mut meta.room_defs[ridx.0 as usize];
            room.explored = true;
            if let Some(bidx) = room.building {
                let b = &mut meta.building_defs[bidx.0 as usize];
                b.seen = true;
                b.has_been_visited = true;
            }
        }
        for zid in meta.get_zones_at(x, y, z) {
            meta.zone_mut(zid).hour_last_seen = world_age_hours;
        }
    }
}

#[cfg(test)]
mod meta_seen_tests {
    use super::*;
    use pz_world::{BuildingDef, GameRand, IsoMetaGrid, RoomDef, RoomRect};

    struct ZeroRand;
    impl GameRand for ZeroRand {
        fn next(&mut self, _: i32) -> i32 {
            0
        }
    }

    #[test]
    fn deal_with_squares_seen_marks_rooms_buildings_and_zones() {
        let mut meta = IsoMetaGrid::blank(0, 0, 1, 1);
        meta.create_cell(0, 0);

        let mut room = RoomDef::new(7, "hall".into());
        room.level = 0;
        room.rects.push(RoomRect::new(16, 16, 6, 6));
        room.CalculateBounds();

        let building = BuildingDef::new(&mut ZeroRand);
        let bidx = meta
            .add_building(0, 0, building, vec![room], Vec::new())
            .expect("building added");

        let zid = meta.register_zone("Town", "TownZone", 10, 10, 0, 20, 20);
        assert_eq!(meta.zone(zid).hour_last_seen, 0);

        deal_with_squares_seen(&mut meta, None, &[(18, 18, 0)], 42);

        let bdef = &meta.building_defs[bidx.0 as usize];
        assert!(meta.room_defs[bdef.rooms[0].0 as usize].explored);
        assert!(bdef.seen);
        assert!(bdef.has_been_visited);
        assert_eq!(meta.zone(zid).hour_last_seen, 42);
    }
}

