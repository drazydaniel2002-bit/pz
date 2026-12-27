//! Bullet physics (`pz-bullet`), runtime vehicles (`pz-vehicles`), and
//! vehicle rendering/lighting (`pz-vehicle-render`) integration for `pz-engine`.
//!
//! Owns the world's single [`PzBullet`] physics instance (installed into
//! [`pz_vehicles::physics::Bullet`]), wires [`VehicleWorld`], [`VehicleEvents`],
//! [`ItemFactory`], `VehiclesDB2` (`VehicleIds`, [`RuntimeVehicleSaver`],
//! [`VirtualVehicleMeta`], [`VirtualVehicleManager`]), chunk vehicle spawning
//! (`IsoChunk.AddVehicles` via [`ChunkSpawner`]) and loaded-vehicle adoption,
//! chunk static physics (`ChunkPhysics`), pathfinding integration
//! ([`PathfindVehicles`]), per-vehicle [`LightbarWorldLights`] and headlight
//! torches ([`cell_torches`]), and per-vehicle [`VehicleModelSet`] rendering
//! into [`FrameObjects::moving`].

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

use pz_bullet::PzBullet;
use pz_fs::GameFs;
use pz_inventory::template::ItemTemplate;
use pz_inventory::InventoryItem;
use pz_iso_render::models::{interpolate_light, ModelCamera};
use pz_iso_render::objects::FrameObjects;
use pz_kahlua::Value;
use pz_lua_api::bind_characters::LuaItem;
use pz_lua_api::bind_vehicles::seats::SeatedCharacter;
use pz_lua_api::bind_world::{look_at_world, with_world};
use pz_lua_api::LuaManager;
use pz_model::assets::MediaIndex;
use pz_render::{Texture, TextureManager};
use pz_scripts::objects::items::Item as ScriptItem;
use pz_scripts::objects::vehicles::VehicleScript;
use pz_scripts::script_type::ScriptType;
use pz_scripts::ScriptManager;
use pz_sound::emitter::ParentObject;
use pz_vehicle_render::lights::{cell_torches as render_cell_torches, LightbarWorldLights};
use pz_vehicle_render::models::{MediaVehicleModels, ModelCache, VehicleModelSet};
use pz_vehicle_render::render::{render_vehicle_object, SquareLight, VehicleFrame};
use pz_vehicles::cell_link;
use pz_vehicles::chunk_physics::ChunkPhysics;
use pz_vehicles::env::{
    self, GameTimeState, ItemFactory, LightbarState, SandboxVehicle, SquareInfo, VehicleEvents,
    VehicleWorld,
};
use pz_vehicles::physics::{Bullet, JavaCallbacks, NoPhysics, PhysicsResult, VehiclePhysics};
use pz_vehicles::save::from_save;
use pz_vehicles::spawn::{CellSpawnWorld, ChunkSpawner, SpawnOptions};
use pz_vehicles::surround::{SurroundTarget, SurroundZombie};
use pz_vehicles::vehicles_db::RuntimeVehicleSaver;
use pz_vehicles::virtual_vehicle::{self, VirtualVehicleMeta};
use pz_vehicles::{manager, vehicle_type, world_sim, BaseVehicle, PartRef, VehicleRef};
use pz_world::save::vehicles_db::{self, VehicleIds};
use pz_world::save::SaveCtx;
use pz_world::streamer::{ChunkSource, ChunkStreamer};
use pz_world::IsoSpriteManager;
use pz_world_render::{WorldLighting, WorldView};

use crate::iso_world::{opt_bool, opt_f64, opt_int, IsoWorld};
use crate::sim::FrameSim;
use crate::world_update::local_players;
use crate::world_render::WorldRender;

pz_vehicles::pathfind_adapter!(pz_pathfind);

/// Default vehicle shadow texture path (`BaseVehicle.getShadowTexture`).
const DEFAULT_SHADOW_TEXTURE: &str = "media/vehicleShadow.png";

/// Shared handle to the single world [`PzBullet`] instance (`WorldSimulation`),
/// implementing both [`VehiclePhysics`] (for `pz-vehicles`) and
/// [`pz_characters::character::firearm::PhysicsWorld`] (for `StateWorld::physics`).
#[derive(Clone)]
pub struct SharedBullet(pub Rc<RefCell<PzBullet>>);

thread_local! {
    static SHARED_BULLET: RefCell<Option<SharedBullet>> = const { RefCell::new(None) };
}

/// Returns the active world's shared Bullet handle, if initialized.
pub fn shared_bullet() -> Option<SharedBullet> {
    SHARED_BULLET.with(|b| b.borrow().clone())
}

impl SharedBullet {
    pub fn new() -> Self {
        Self(Rc::new(RefCell::new(PzBullet::new())))
    }
}

impl VehiclePhysics for SharedBullet {
    fn init_world(
        &mut self,
        min_cell_x: i32,
        min_cell_y: i32,
        max_cell_x: i32,
        max_cell_y: i32,
        offset_x: i32,
        offset_y: i32,
        is_server: bool,
    ) -> PhysicsResult<()> {
        self.0.borrow_mut().init_world(
            min_cell_x,
            min_cell_y,
            max_cell_x,
            max_cell_y,
            offset_x,
            offset_y,
            is_server,
        )
    }
    fn destroy_world(&mut self) {
        self.0.borrow_mut().destroy_world()
    }
    fn activate_chunk_map(
        &mut self,
        player_index: i32,
        wx: i32,
        wy: i32,
        chunk_grid_width: i32,
    ) -> PhysicsResult<()> {
        self.0
            .borrow_mut()
            .activate_chunk_map(player_index, wx, wy, chunk_grid_width)
    }
    fn deactivate_chunk_map(&mut self, player_index: i32) -> PhysicsResult<()> {
        self.0.borrow_mut().deactivate_chunk_map(player_index)
    }
    fn scroll_chunk_map(&mut self, player_index: i32, dir: i32) -> PhysicsResult<()> {
        self.0.borrow_mut().scroll_chunk_map(player_index, dir)
    }
    fn set_chunk_min_max_level(
        &mut self,
        wx: i32,
        wy: i32,
        min_level: i32,
        max_level: i32,
    ) -> PhysicsResult<()> {
        self.0
            .borrow_mut()
            .set_chunk_min_max_level(wx, wy, min_level, max_level)
    }
    fn to_bullet(&mut self, buf: &[u8]) {
        self.0.borrow_mut().to_bullet(buf)
    }
    fn define_vehicle_script(&mut self, full_name: &str, params: &[f32]) -> PhysicsResult<()> {
        self.0.borrow_mut().define_vehicle_script(full_name, params)
    }
    fn define_vehicle_physics_mesh(
        &mut self,
        full_name: &str,
        shape_index: i32,
        points: &[f32],
    ) -> PhysicsResult<()> {
        self.0
            .borrow_mut()
            .define_vehicle_physics_mesh(full_name, shape_index, points)
    }
    fn add_vehicle(
        &mut self,
        id: i32,
        x: f32,
        y: f32,
        z: f32,
        qx: f32,
        qy: f32,
        qz: f32,
        qw: f32,
        script_name: &str,
    ) -> PhysicsResult<()> {
        self.0
            .borrow_mut()
            .add_vehicle(id, x, y, z, qx, qy, qz, qw, script_name)
    }
    fn remove_vehicle(&mut self, id: i32) -> PhysicsResult<()> {
        self.0.borrow_mut().remove_vehicle(id)
    }
    fn control_vehicle(
        &mut self,
        id: i32,
        engine_force: f32,
        braking_force: f32,
        steering: f32,
    ) -> PhysicsResult<()> {
        self.0
            .borrow_mut()
            .control_vehicle(id, engine_force, braking_force, steering)
    }
    fn set_vehicle_active(&mut self, id: i32, active: bool) -> PhysicsResult<()> {
        self.0.borrow_mut().set_vehicle_active(id, active)
    }
    fn set_vehicle_static(&mut self, id: i32, is_static: bool) -> PhysicsResult<i32> {
        self.0.borrow_mut().set_vehicle_static(id, is_static)
    }
    fn apply_central_force_to_vehicle(
        &mut self,
        id: i32,
        x: f32,
        y: f32,
        z: f32,
    ) -> PhysicsResult<()> {
        self.0
            .borrow_mut()
            .apply_central_force_to_vehicle(id, x, y, z)
    }
    fn apply_torque_to_vehicle(&mut self, id: i32, x: f32, y: f32, z: f32) -> PhysicsResult<()> {
        self.0.borrow_mut().apply_torque_to_vehicle(id, x, y, z)
    }
    fn teleport_vehicle(
        &mut self,
        id: i32,
        x: f32,
        y: f32,
        z: f32,
        qx: f32,
        qy: f32,
        qz: f32,
        qw: f32,
    ) -> PhysicsResult<()> {
        self.0
            .borrow_mut()
            .teleport_vehicle(id, x, y, z, qx, qy, qz, qw)
    }
    fn set_tire_inflation(
        &mut self,
        id: i32,
        wheel_index: i32,
        inflation: f32,
    ) -> PhysicsResult<()> {
        self.0
            .borrow_mut()
            .set_tire_inflation(id, wheel_index, inflation)
    }
    fn set_tire_removed(&mut self, id: i32, wheel_index: i32, removed: bool) -> PhysicsResult<()> {
        self.0
            .borrow_mut()
            .set_tire_removed(id, wheel_index, removed)
    }
    fn step_simulation(
        &mut self,
        time_step: f32,
        max_sub_steps: i32,
        fixed_time_step: f32,
        cb: &mut dyn JavaCallbacks,
    ) -> PhysicsResult<()> {
        self.0
            .borrow_mut()
            .step_simulation(time_step, max_sub_steps, fixed_time_step, cb)
    }
    fn get_vehicle_count(&mut self) -> PhysicsResult<i32> {
        self.0.borrow_mut().get_vehicle_count()
    }
    fn get_vehicle_physics(&mut self, offset: i32, out: &mut [f32]) -> PhysicsResult<i32> {
        self.0.borrow_mut().get_vehicle_physics(offset, out)
    }
    fn get_own_vehicle_physics(&mut self, id: i32, out: &mut [f32]) -> PhysicsResult<i32> {
        self.0.borrow_mut().get_own_vehicle_physics(id, out)
    }
    fn set_own_vehicle_physics(
        &mut self,
        id: i32,
        params: &mut [f32],
        force: bool,
    ) -> PhysicsResult<i32> {
        self.0
            .borrow_mut()
            .set_own_vehicle_physics(id, params, force)
    }
    fn set_vehicle_params(&mut self, id: i32, params: &mut [f32]) -> PhysicsResult<i32> {
        self.0.borrow_mut().set_vehicle_params(id, params)
    }
    fn set_vehicle_mass(&mut self, id: i32, mass: f32) -> PhysicsResult<i32> {
        self.0.borrow_mut().set_vehicle_mass(id, mass)
    }
    fn get_object_physics(&mut self, out: &mut [f32]) -> PhysicsResult<i32> {
        self.0.borrow_mut().get_object_physics(out)
    }
    fn set_vehicle_velocity_multiplier(
        &mut self,
        id: i32,
        max_speed: f32,
        multiplier: f32,
    ) -> PhysicsResult<()> {
        self.0
            .borrow_mut()
            .set_vehicle_velocity_multiplier(id, max_speed, multiplier)
    }
    fn add_6dof_constraint(&mut self, id_a: i32, id_b: i32, p: &[f32; 18]) -> PhysicsResult<i32> {
        self.0.borrow_mut().add_6dof_constraint(id_a, id_b, p)
    }
    fn add_rope_constraint(
        &mut self,
        id_a: i32,
        id_b: i32,
        ax: f32,
        ay: f32,
        az: f32,
        bx: f32,
        by: f32,
        bz: f32,
        max_distance: f32,
    ) -> PhysicsResult<i32> {
        self.0
            .borrow_mut()
            .add_rope_constraint(id_a, id_b, ax, ay, az, bx, by, bz, max_distance)
    }
    fn set_constraint_erp(&mut self, constraint_id: i32, erp: f32, axis: i32) -> PhysicsResult<()> {
        self.0
            .borrow_mut()
            .set_constraint_erp(constraint_id, erp, axis)
    }
    fn remove_constraint(&mut self, constraint_id: i32) -> PhysicsResult<()> {
        self.0.borrow_mut().remove_constraint(constraint_id)
    }
}

impl pz_characters::character::firearm::PhysicsWorld for SharedBullet {
    fn frame_no(&self) -> i32 {
        world_sim::state().bullet_frame_no as i32
    }
    fn update_ballistics(&mut self, id: i32, x: f32, y: f32, z: f32) {
        self.0.borrow_mut().update_ballistics(id, x, y, z)
    }
    fn update_ballistics_aim_reticle_position(&mut self, id: i32, x: f32, y: f32, z: f32) {
        self.0
            .borrow_mut()
            .update_ballistics_aim_reticle_position(id, x, y, z)
    }
    fn update_ballistics_muzzle_aim_direction(&mut self, id: i32, x: f32, y: f32, z: f32) {
        self.0
            .borrow_mut()
            .update_ballistics_muzzle_aim_direction(id, x, y, z)
    }
    fn update_ballistics_aim_reticle_quaternion(
        &mut self,
        id: i32,
        x: f32,
        y: f32,
        z: f32,
        w: f32,
    ) {
        self.0
            .borrow_mut()
            .update_ballistics_aim_reticle_quaternion(id, x, y, z, w)
    }
    fn set_ballistics_size(&mut self, id: i32, size: f32) {
        self.0.borrow_mut().set_ballistics_size(id, size)
    }
    fn set_ballistics_color(&mut self, id: i32, r: f32, g: f32, b: f32) {
        self.0.borrow_mut().set_ballistics_color(id, r, g, b)
    }
    fn set_ballistics_range(&mut self, id: i32, range: f32) {
        self.0.borrow_mut().set_ballistics_range(id, range)
    }
    fn get_ballistics_targets(&mut self, id: i32, range: f32, count: i32, out: &mut [f32]) -> i32 {
        self.0
            .borrow_mut()
            .get_ballistics_targets(id, range, count, out)
            .unwrap_or(0)
    }
    fn get_ballistics_targets_spread_data(
        &mut self,
        id: i32,
        range: f32,
        spread: f32,
        weight_center: f32,
        count: i32,
        max: i32,
        out: &mut [f32],
    ) -> i32 {
        self.0
            .borrow_mut()
            .get_ballistics_targets_spread_data(id, range, spread, weight_center, count, max, out)
            .unwrap_or(0)
    }
    fn get_ballistics_camera_targets(
        &mut self,
        id: i32,
        range: f32,
        count: i32,
        parts: bool,
        out: &mut [f32],
    ) -> i32 {
        self.0
            .borrow_mut()
            .get_ballistics_camera_targets(id, range, count, parts, out)
            .unwrap_or(0)
    }
    fn remove_ballistics(&mut self, id: i32) {
        let _ = self.0.borrow_mut().remove_ballistics(id);
    }
    fn add_ballistics_target(&mut self, id: i32) -> i32 {
        self.0.borrow_mut().add_ballistics_target(id).unwrap_or(0)
    }
    fn remove_ballistics_target(&mut self, id: i32) -> i32 {
        self.0.borrow_mut().remove_ballistics_target(id)
    }
    fn set_ballistics_target_axis(&mut self, id: i32, x: f32, y: f32, z: f32) {
        self.0.borrow_mut().set_ballistics_target_axis(id, x, y, z)
    }
    fn update_ballistics_target(
        &mut self,
        id: i32,
        x: f32,
        y: f32,
        z: f32,
        qx: f32,
        qy: f32,
        qz: f32,
        qw: f32,
        b: bool,
    ) {
        let _ = self
            .0
            .borrow_mut()
            .update_ballistics_target(id, x, y, z, qx, qy, qz, qw, b);
    }
    fn update_ballistics_target_skeleton(&mut self, id: i32, count: i32, data: &[f32]) {
        self.0
            .borrow_mut()
            .update_ballistics_target_skeleton(id, count, data)
    }
    fn set_ballistics_target_adjusting_shape_scale(&mut self, x: f32, y: f32, z: f32) {
        self.0
            .borrow_mut()
            .set_ballistics_target_adjusting_shape_scale(x, y, z)
    }
}

/// Something a vehicle did that the world answers to once the vehicles
/// have moved.
pub(crate) enum VehicleNews {
    /// A noise for the zombies.
    Noise { vehicle: i16, radius: i32 },
    /// `damageObjects(damage)`.
    DamageObjects { vehicle: i16, damage: f32 },
    /// Who sits there is hurt in a crash.
    Injury { vehicle: i16, seat: i32, damage: f32 },
    /// `playPartAnim(part, animId)`.
    PartAnim { vehicle: i16, part: String, anim: String },
    /// `UIManager.getSpeedControls().SetCurrentGameSpeed(1)`.
    NormalSpeed,
    /// `OnContainerUpdate`: the containers of the vehicles in reach are
    /// others.
    ContainersChanged,
    /// `randomizeContainers()`: nobody has filled its containers yet.
    FillContainers { vehicle: i16 },
}

/// Shared mutable state accessed by [`EngineVehicleEvents`] and drained on the
/// main loop outside vehicle borrows.
struct VehicleEventsState {
    pending_db_removes: Vec<i32>,
    news: Vec<VehicleNews>,
    /// The vehicles with containers to fill, in the order they appeared.
    to_fill: std::collections::VecDeque<i16>,
    lightbars: HashMap<usize, (Weak<BaseVehicle>, LightbarWorldLights)>,
    render: Rc<RefCell<Option<WorldRender>>>,
}

impl VehicleEventsState {
    fn new(render: Rc<RefCell<Option<WorldRender>>>) -> Self {
        Self {
            pending_db_removes: Vec::new(),
            news: Vec::new(),
            to_fill: Default::default(),
            lightbars: HashMap::new(),
            render,
        }
    }

    fn clear_all_lights(&mut self) {
        if let Ok(mut r) = self.render.try_borrow_mut() {
            if let Some(wr) = r.as_mut() {
                for (_, (_, mut lb)) in self.lightbars.drain() {
                    lb.remove(&mut wr.lighting);
                }
                return;
            }
        }
        self.lightbars.clear();
    }

    fn prune_stale_lights(&mut self, live: &HashSet<usize>) {
        let mut stale = Vec::new();
        for (&k, (weak, _)) in &self.lightbars {
            if !live.contains(&k) || weak.strong_count() == 0 {
                stale.push(k);
            }
        }
        if stale.is_empty() {
            return;
        }
        if let Ok(mut r) = self.render.try_borrow_mut() {
            if let Some(wr) = r.as_mut() {
                for k in stale {
                    if let Some((_, mut lb)) = self.lightbars.remove(&k) {
                        lb.remove(&mut wr.lighting);
                    }
                }
                return;
            }
        }
        for k in stale {
            self.lightbars.remove(&k);
        }
    }
}

/// [`VehicleWorld`] over the engine's live `IsoCell`, `IsoMetaGrid`,
/// `IsoSpriteManager` and [`ChunkPhysics`].
struct EngineVehicleWorld {
    sprites: Option<Rc<RefCell<IsoSpriteManager>>>,
    chunk_physics: Rc<RefCell<ChunkPhysics>>,
    chunk_grid_width: i32,
    around: Rc<RefCell<HashMap<u64, SurroundZombie>>>,
}

impl VehicleWorld for EngineVehicleWorld {
    fn square(&self, x: i32, y: i32, z: i32) -> Option<SquareInfo> {
        let sprites = self.sprites.as_ref();
        look_at_world(|w| {
            let cell = w.cell.as_ref()?;
            let sq_ref = cell.get_grid_square(x, y, z)?;
            let sq = sq_ref.borrow();
            let floor_sprite = sprites.and_then(|sp| {
                let sp = sp.try_borrow().ok()?;
                sq.objects.iter().find_map(|o| {
                    let o = o.borrow();
                    let s = o.sprite.try_read(&sp).ok()??;
                    if s.properties.has(sp.tables.flag.solidfloor) {
                        s.name.clone()
                    } else {
                        None
                    }
                })
            });
            let has_floor = floor_sprite.is_some() || !sq.objects.is_empty();
            let meta = w.meta_grid.as_ref();
            let room_def = meta.and_then(|m| sq.room_def(m).map(|r| r.name.clone()));
            let in_room = sq.room_id != -1;
            let zone_type = meta.and_then(|m| {
                m.get_zones_at(x, y, z)
                    .first()
                    .map(|&zid| m.zone(zid).zone_type.clone())
            });
            let chunk_has_refs = cell
                .chunks
                .contains_key(&(x.div_euclid(8), y.div_euclid(8)));
            Some(SquareInfo {
                has_floor,
                floor_sprite,
                room_def,
                in_room,
                zone_type,
                chunk_has_refs,
            })
        })
    }

    fn room_if_free(&self, x: i32, y: i32, z: i32) -> Option<Option<String>> {
        pz_lua_api::bind_world::read_world(|w| {
            let square = w.cell.as_ref()?.get_grid_square(x, y, z)?;
            let square = square.borrow();
            w.meta_grid.as_ref().and_then(|m| square.room_def(m).map(|r| r.name.clone()))
        })
    }

    fn is_valid_chunk(&self, wx: i32, wy: i32) -> bool {
        look_at_world(|w| {
            w.meta_grid
                .as_ref()
                .is_some_and(|m| m.is_valid_chunk(wx, wy))
        })
    }

    fn chunk_loaded(&self, wx: i32, wy: i32) -> bool {
        look_at_world(|w| {
            w.cell
                .as_ref()
                .is_some_and(|c| c.chunks.contains_key(&(wx, wy)))
        })
    }

    fn chunk_grid_width(&self) -> i32 {
        self.chunk_grid_width
    }

    fn vehicle_zone_name(&self, x: i32, y: i32, z: i32) -> Option<String> {
        look_at_world(|w| {
            w.meta_grid
                .as_ref()?
                .vehicle_zone_at(x, y, z)
                .map(|z| z.name.clone())
        })
    }

    fn surround_zombie(&self, key: u64) -> Option<SurroundZombie> {
        self.around.borrow().get(&key).cloned()
    }

    fn is_raining(&self) -> bool {
        let gt = pz_lua_api::bind_climate::shared_game_time();
        let r = gt.try_borrow().is_ok_and(|g| g.climate.is_raining());
        r
    }

    fn chunk_vehicles(&self, wx: i32, wy: i32) -> Option<Vec<VehicleRef>> {
        look_at_world(|w| cell_link::chunk_vehicles(w.cell.as_ref()?, wx, wy))
    }

    fn update_physics_for_level_if_needed(
        &self,
        wx: i32,
        wy: i32,
        level: i32,
        to_bullet: &mut Vec<Vec<u8>>,
    ) -> bool {
        let Some(sprites) = self.sprites.as_ref() else {
            return false;
        };
        let Ok(sp) = sprites.try_borrow() else {
            return false;
        };
        let Ok(cp) = self.chunk_physics.try_borrow() else {
            return false;
        };
        with_world(|w| {
            let valid = w
                .meta_grid
                .as_ref()
                .is_some_and(|m| m.is_valid_chunk(wx, wy));
            let Some(cell) = w.cell.as_mut() else {
                return false;
            };
            cp.update_if_needed(cell, valid, &sp, wx, wy, level, to_bullet)
        })
    }

    fn line_clear_collide(&self, x1: f32, y1: f32, x2: f32, y2: f32, z: i32, vehicle: &BaseVehicle) -> bool {
        self.line_clear_collide_with(x1, y1, x2, y2, z, vehicle, false, false).unwrap_or(false)
    }

    fn line_clear_collide_with(
        &self,
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        z: i32,
        vehicle: &BaseVehicle,
        ignore_doors: bool,
        close_to_walls: bool,
    ) -> Option<bool> {
        let sprites = self.sprites.as_ref()?.try_borrow().ok()?;
        pz_lua_api::bind_world::read_world(|w| {
            pz_world_states::vehicle_line_blocked(
                w.cell.as_ref()?,
                &sprites,
                w.meta_grid.as_ref()?,
                (x1, y1),
                (x2, y2),
                z,
                vehicle.id(),
                ignore_doors,
                close_to_walls,
            )
        })
        .flatten()
    }

    fn can_stand_at(&self, x: f32, y: f32, z: i32, vehicle: &BaseVehicle) -> bool {
        let Some(sprites) = self.sprites.as_ref().and_then(|s| s.try_borrow().ok()) else { return true };
        pz_lua_api::bind_world::read_world(|w| {
            pz_world_states::vehicle_can_stand_at(
                w.cell.as_ref()?,
                &sprites,
                w.meta_grid.as_ref()?,
                (x, y),
                z,
                vehicle.id(),
            )
        })
        .flatten()
        .unwrap_or(true)
    }

    fn add_vehicle_to_chunk(&self, v: &VehicleRef, chunk: (i32, i32)) {
        with_world(|w| {
            if let Some(cell) = w.cell.as_mut() {
                cell_link::add_to_chunk(cell, v, chunk);
            }
        });
    }

    fn vehicle_chunk_changed(&self, v: &VehicleRef, from: (i32, i32), to: (i32, i32)) {
        with_world(|w| {
            if let Some(cell) = w.cell.as_mut() {
                cell_link::update_chunk(cell, v, from, to);
            }
        });
    }

    fn remove_vehicle_from_chunk(&self, v: &VehicleRef, chunk: (i32, i32)) {
        with_world(|w| {
            if let Some(cell) = w.cell.as_mut() {
                cell_link::remove_from_chunk(cell, v, chunk);
            }
        });
    }
}

/// [`VehicleEvents`] over the engine's lighting, sound and vehicle DB.
struct EngineVehicleEvents {
    state: Rc<RefCell<VehicleEventsState>>,
}

impl EngineVehicleEvents {
    fn tell(&self, news: VehicleNews) {
        if let Ok(mut st) = self.state.try_borrow_mut() {
            st.news.push(news);
        }
    }

    fn sound_at(&self, v: &BaseVehicle, name: &str) {
        let sound = pz_lua_api::bind_audio::sound_system();
        if let Ok(mut s) = sound.try_borrow_mut() {
            s.play_world_clip(name, [v.x(), v.y(), v.z()], true);
        };
    }
}

impl VehicleEvents for EngineVehicleEvents {
    fn vehicle_event(&self, v: &BaseVehicle, what: &str) {
        let vehicle = v.id();
        if let Some(name) = sounds::once(v, what) {
            self.sound_at(v, &name);
            return;
        }
        let (kind, value) = what.split_once(' ').unwrap_or((what, ""));
        let number = || u32::from_str_radix(value, 16).map_or(0.0, f32::from_bits);
        match kind {
            "worldSound" => {
                if let Ok(radius) = value.parse() {
                    self.tell(VehicleNews::Noise { vehicle, radius });
                }
            }
            "alarmWorldSound" => self.tell(VehicleNews::Noise { vehicle, radius: 150 }),
            "thumpWorldSound" => self.tell(VehicleNews::Noise { vehicle, radius: 20 }),
            "damageObjects" => self.tell(VehicleNews::DamageObjects { vehicle, damage: number() }),
            "crashSound" => {
                // The heavier the crash, the farther it is heard.
                let radius = (number().abs() as i32).clamp(20, 60);
                self.sound_at(v, if radius > 40 { "VehicleCrash2" } else { "VehicleCrash1" });
                self.tell(VehicleNews::Noise { vehicle, radius });
            }
            "partAnim" => {
                if let Some((part, anim)) = value.split_once(' ') {
                    self.tell(VehicleNews::PartAnim { vehicle, part: part.into(), anim: anim.into() });
                }
            }
            "SetCurrentGameSpeed" => self.tell(VehicleNews::NormalSpeed),
            "randomizeContainers" => self.tell(VehicleNews::FillContainers { vehicle }),
            _ => {}
        }
    }

    fn crash_injury(&self, v: &BaseVehicle, seat: i32, damage: f32) {
        self.tell(VehicleNews::Injury { vehicle: v.id(), seat, damage });
    }

    fn vehicle_removed_from_database(&self, vehicle: &BaseVehicle) {
        let sql_id = vehicle.st().sql_id;
        if sql_id > 0 {
            self.state.borrow_mut().pending_db_removes.push(sql_id);
        }
    }

    fn lightbar_world_lights(&self, vehicle: &BaseVehicle, state: LightbarState) {
        let key = vehicle as *const BaseVehicle as usize;
        let Ok(mut st) = self.state.try_borrow_mut() else {
            return;
        };
        let render = st.render.clone();
        let Ok(mut r) = render.try_borrow_mut() else {
            return;
        };
        let Some(wr) = r.as_mut() else {
            return;
        };
        let entry = st.lightbars.entry(key).or_insert_with(|| {
            let weak = manager::cell_vehicles()
                .into_iter()
                .find(|v| std::ptr::eq(v.as_ref(), vehicle))
                .map(|v| Rc::downgrade(&v))
                .unwrap_or_default();
            (weak, LightbarWorldLights::new(vehicle))
        });
        entry.1.apply(vehicle, state, &mut wr.lighting);
    }

    fn play_sound(&self, name: &str) -> i64 {
        let sound = pz_lua_api::bind_audio::sound_system();
        let Ok(mut s) = sound.try_borrow_mut() else {
            return 0;
        };
        s.with_world_emitters(|pool, ctx| {
            let e = pool.get_free();
            let h = e.borrow_mut().play_sound_impl(name, ParentObject::None, ctx);
            h
        })
    }
}

/// Dynamic [`ChannelLists`] forwarding to the active world's `ZomboidRadio`.
struct LiveRadioChannels;

impl pz_inventory::device::ChannelLists for LiveRadioChannels {
    fn channel_list(&self, category: &str) -> Option<Vec<(i32, String)>> {
        pz_lua_api::bind_radio::with_radio(|r| r.channel_list(category)).flatten()
    }
}

/// [`ItemFactory`] creating script items for vehicle part creation and keys.
struct EngineVehicleItems {
    sm: Rc<ScriptManager>,
}

impl ItemFactory for EngineVehicleItems {
    fn create_item(&self, full_type: &str) -> Option<InventoryItem> {
        let script = self.sm.find_item(full_type, true)?.downcast::<ScriptItem>()?;
        let template = ItemTemplate::from_script_ref(&self.sm, &script)?;
        let mut item = InventoryItem::create(template, 0);
        item.id = pz_vehicles::rand::next(i32::MAX);
        Some(item)
    }

    fn channel_lists(&self) -> &dyn pz_inventory::device::ChannelLists {
        &LiveRadioChannels
    }
}

/// Per-vehicle model entry cached in [`VehicleRenderStore`].
struct VehicleModelEntry {
    weak: Weak<BaseVehicle>,
    set: VehicleModelSet,
    model_count: usize,
}

/// Owns loaded vehicle model sets and the media index used to load meshes and
/// textures on demand.
struct VehicleRenderStore {
    game_dir: PathBuf,
    media: Option<Rc<MediaIndex>>,
    media_scanned: bool,
    /// The models read so far, of all the vehicles.
    read: Rc<ModelCache>,
    default_shadow: Option<Texture>,
    shadow_loaded: bool,
    models: HashMap<usize, VehicleModelEntry>,
    last_blood_decals: Option<bool>,
}

impl VehicleRenderStore {
    fn new(game_dir: PathBuf) -> Self {
        Self {
            game_dir,
            media: None,
            media_scanned: false,
            read: Rc::default(),
            default_shadow: None,
            shadow_loaded: false,
            models: HashMap::new(),
            last_blood_decals: None,
        }
    }

    fn ensure_media(&mut self) -> Option<&Rc<MediaIndex>> {
        if !self.media_scanned {
            self.media_scanned = true;
            self.media = MediaIndex::shared(&self.game_dir).ok();
        }
        self.media.as_ref()
    }

    fn update_animations(&mut self, unmodded_multiplier: f32) {
        self.models.retain(|_, e| e.weak.strong_count() > 0);
        for entry in self.models.values_mut() {
            entry.set.update_animations(unmodded_multiplier);
        }
    }

    fn prune_stale(&mut self, live: &HashSet<usize>) {
        self.models
            .retain(|k, e| live.contains(k) && e.weak.strong_count() > 0);
    }

    fn clear(&mut self) {
        self.models.clear();
        self.default_shadow = None;
        self.shadow_loaded = false;
        self.last_blood_decals = None;
    }
}

/// Active vehicle headlights for the lighting pass (`LightingJNI.checkLights`).
pub fn cell_torches() -> Vec<pz_lighting::jni::TorchInfo> {
    let vehicles = manager::cell_vehicles();
    render_cell_torches(vehicles.iter().map(|v| v.as_ref()))
}

/// Captures `SandboxVehicle` and `SpawnOptions` from `SandboxOptions`.
fn read_sandbox_options(
    sb: &pz_sandbox::SandboxOptions,
) -> (SandboxVehicle, SpawnOptions) {
    let vehicle = SandboxVehicle {
        car_general_condition: opt_int(sb, "CarGeneralCondition").max(1),
        recently_survivor_vehicles: opt_int(sb, "RecentlySurvivorVehicles").max(1),
        vehicle_easy_use: opt_bool(sb, "VehicleEasyUse"),
        zombie_attraction_multiplier: {
            let v = opt_f64(sb, "ZombieAttractionMultiplier");
            if v > 0.0 { v } else { 1.0 }
        },
        car_damage_on_impact: opt_int(sb, "CarDamageOnImpact").max(1),
        player_damage_from_crash: opt_bool(sb, "PlayerDamageFromCrash"),
        key_loot_new: opt_f64(sb, "KeyLootNew"),
        siren_effects_zombies: opt_bool(sb, "SirenEffectsZombies"),
        siren_shutoff_hours: opt_f64(sb, "SirenShutoffHours"),
        injury_severity: opt_int(sb, "InjurySeverity").max(1),
        bone_fracture: opt_bool(sb, "BoneFracture"),
    };
    let spawn = SpawnOptions {
        car_spawn_rate: opt_int(sb, "CarSpawnRate").max(1),
        car_alarm: opt_int(sb, "CarAlarm").max(1),
        traffic_jam: opt_bool(sb, "TrafficJam"),
        enable_vehicles: opt_bool(sb, "EnableVehicles"),
        vehicles_everywhere: false,
    };
    (vehicle, spawn)
}

/// Uploads every loaded `VehicleScript` into Bullet (`VehicleScript.toBullet` ->
/// `Bullet.defineVehicleScript`).
pub fn define_all_vehicle_scripts(sm: &ScriptManager) -> usize {
    let mut defined = 0usize;
    for script_ref in sm.collection(ScriptType::Vehicle).get_all_scripts() {
        let Some(vs_rc) = script_ref.downcast::<VehicleScript>() else {
            continue;
        };
        let mut vs = vs_rc.borrow_mut();
        if vs.bullet_params().is_none() {
            let _ = vs.to_bullet();
        }
        let full_name = vs.full_name();
        if let Some(params) = vs.bullet_params() {
            let _ = Bullet::call(|b| b.define_vehicle_script(&full_name, params));
            defined += 1;
        }
    }
    defined
}

/// Engine-owned Bullet physics and vehicle runtime attached to [`IsoWorld`].
pub struct WorldVehicles {
    pub ids: Rc<RefCell<VehicleIds>>,
    bullet: SharedBullet,
    chunk_physics: Rc<RefCell<ChunkPhysics>>,
    events_state: Rc<RefCell<VehicleEventsState>>,
    render_store: RefCell<VehicleRenderStore>,
    brand_new_chunks: HashSet<(i32, i32)>,
    pending_chunks: Vec<(i32, i32, bool)>,
    spawn_options: SpawnOptions,
    sandbox_cfg: SandboxVehicle,
    chunk_grid_width: i32,
    /// Active Bullet chunk maps `(wx_min, wy_min, width)` per player slot, kept
    /// synchronized with `ChunkStreamer`'s scrolling/teleporting chunk maps.
    bullet_chunk_maps: [Option<(i32, i32, i32)>; 4],
    /// Remaining seconds until next meta world-sound repeat per virtual vehicle `sql_id`.
    meta_sound_cooldowns: HashMap<i32, f32>,
    sounds: sounds::VehicleSounds,
    /// The containers of vehicles each local player reaches, by vehicle and
    /// part, and the seconds to the next look (`checkVehicleContainers`).
    reached: [Vec<(i16, i32)>; 4],
    reach_check: f32,
    /// The zombies next to the occupied vehicles ([`EngineVehicleWorld`]).
    around: Rc<RefCell<HashMap<u64, SurroundZombie>>>,
}

/// Live vehicle environment snapshot for a seated player (`CharacterEnvironment`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SeatedVehicleEnv {
    pub has_roof: bool,
    pub windshield_destroyed: bool,
    pub speed_kmh: f32,
    pub inside_temperature: f32,
}

/// The vehicle and the seat of local player `idx`.
pub fn local_player_seat(idx: usize) -> Option<(VehicleRef, i32)> {
    let player = pz_lua_api::bind_players::player(idx)?;
    let id = player.try_borrow().ok()?.path.vehicle?;
    let v = manager::vehicle_by_id(id)?;
    let seat = v.seat_of(&SeatedCharacter::handle(&player));
    (seat >= 0).then_some((v, seat))
}

impl WorldVehicles {
    /// Returns a cloned handle to the shared [`PzBullet`] world.
    pub fn bullet(&self) -> SharedBullet {
        self.bullet.clone()
    }

    /// Returns the underlying `Rc<RefCell<PzBullet>>` for ragdoll integration.
    pub fn bullet_rc(&self) -> Rc<RefCell<PzBullet>> {
        self.bullet.0.clone()
    }
    /// Initializes Bullet (`PzBullet`), uploads `VehicleScript` definitions,
    /// loads `VehicleZoneDistribution`, initializes `VehicleIds` from
    /// `vehicles.db`, installs `VehicleWorld`/`VehicleEvents`/`ItemFactory`,
    /// and creates the Bullet world (`WorldSimulation.create()`).
    #[allow(clippy::too_many_arguments)]
    pub fn init(
        game_dir: &Path,
        lua: &LuaManager,
        sb: &Rc<RefCell<pz_sandbox::SandboxOptions>>,
        vehicles_conn: Option<&mut pz_sqlite::Connection>,
        sprites: Option<Rc<RefCell<IsoSpriteManager>>>,
        render: Rc<RefCell<Option<WorldRender>>>,
        meta_bounds: (i32, i32, i32, i32),
        chunk_map: (i32, i32, i32),
    ) -> Self {
        let (sandbox_cfg, spawn_options) = read_sandbox_options(&sb.borrow());
        let ids = match vehicles_conn {
            Some(conn) => VehicleIds::init(conn).unwrap_or_default(),
            None => VehicleIds::default(),
        };
        let ids = Rc::new(RefCell::new(ids));

        // Reset any leftover thread-local state from a previous session.
        world_sim::reset();
        manager::reset();
        virtual_vehicle::with_manager(|m| m.reset());
        spawn_reset();

        // Install live shared Bullet physics backend.
        let bullet = SharedBullet::new();
        SHARED_BULLET.with(|b| *b.borrow_mut() = Some(bullet.clone()));
        let _ = Bullet::install(Box::new(bullet.clone()));

        let sm = pz_lua_api::bind_registry::shared_script_manager();
        pz_vehicles::vehicle::set_script_manager(sm.clone());
        let _ = define_all_vehicle_scripts(&sm);

        // Read Lua's `VehicleZoneDistribution` table into `VehicleType`.
        vehicle_type::reset();
        if let Value::Table(dist) = lua
            .thread
            .globals()
            .get_own(&Value::str("VehicleZoneDistribution"))
        {
            vehicle_type::init(&dist);
        }

        let chunk_physics = Rc::new(RefCell::new(ChunkPhysics::default()));
        let events_state = Rc::new(RefCell::new(VehicleEventsState::new(render)));

        let around: Rc<RefCell<HashMap<u64, SurroundZombie>>> = Default::default();
        env::set_sandbox(sandbox_cfg.clone());
        env::set_vehicle_ids(Some(ids.clone()));
        env::set_world(Rc::new(EngineVehicleWorld {
            sprites,
            chunk_physics: chunk_physics.clone(),
            chunk_grid_width: chunk_map.2,
            around: around.clone(),
        }));
        env::set_events(Rc::new(EngineVehicleEvents {
            state: events_state.clone(),
        }));
        env::set_items(Rc::new(EngineVehicleItems { sm }));

        let (min_x, min_y, max_x, max_y) = meta_bounds;
        world_sim::set_world_bounds(min_x, min_y, max_x, max_y, chunk_map);
        world_sim::create();

        Self {
            ids,
            bullet,
            chunk_physics,
            events_state,
            render_store: RefCell::new(VehicleRenderStore::new(game_dir.to_path_buf())),
            brand_new_chunks: HashSet::new(),
            pending_chunks: Vec::new(),
            spawn_options,
            sandbox_cfg,
            chunk_grid_width: chunk_map.2,
            bullet_chunk_maps: [Some(chunk_map), None, None, None],
            meta_sound_cooldowns: HashMap::new(),
            sounds: Default::default(),
            reached: Default::default(),
            reach_check: 0.0,
            around,
        }
    }

    /// `VehiclesDB2.loadVehiclesInMeta()` (`IngameState.enter`, single player).
    pub fn load_vehicles_in_meta(
        &mut self,
        lua: &mut LuaManager,
        conn: Option<&mut pz_sqlite::Connection>,
        ctx: &SaveCtx<'_>,
    ) {
        let Some(conn) = conn else { return };
        let res = vehicles_db::load_vehicles_in_meta(Some(conn), ctx);
        if res.loaded.is_empty() {
            return;
        }
        pz_vehicles::lua::with_thread(&mut lua.thread, || {
            let _ = virtual_vehicle::add_loaded_vehicles_to_meta(&res.loaded, |lv| {
                Some(from_save(&lv.vehicle))
            });
        });
    }

    /// Records whether a served chunk came from `LoadBrandNew` so `HandedOff`
    /// knows whether to run `IsoChunk.AddVehicles` or adopt loaded rows.
    pub fn note_chunk_served(&mut self, wx: i32, wy: i32, source: &ChunkSource) {
        match source {
            ChunkSource::BrandNew | ChunkSource::BrandNewAfterError(_) => {
                self.brand_new_chunks.insert((wx, wy));
            }
            ChunkSource::Disk => {
                self.brand_new_chunks.remove(&(wx, wy));
            }
        }
    }

    /// Queues a newly handed-off chunk for Bullet level bounds, static chunk
    /// physics, and either `AddVehicles` (brand-new) or `adopt_loaded` (saved).
    pub fn note_chunk_handed_off(&mut self, wx: i32, wy: i32) {
        let brand_new = self.brand_new_chunks.remove(&(wx, wy));
        // Mark the chunk's levels dirty for Bullet immediately and upload its
        // min/max level bounds.
        let level_bounds = with_world(|w| {
            let cell = w.cell.as_mut()?;
            let chunk = cell.chunks.get_mut(&(wx, wy))?;
            let (min_l, max_l) = (chunk.min_level, chunk.max_level);
            for z in min_l..=max_l {
                chunk.check_physics_later(z);
            }
            Some((min_l, max_l))
        });
        if let Some((min_l, max_l)) = level_bounds {
            Bullet::call(|b| b.set_chunk_min_max_level(wx, wy, min_l, max_l));
        }
        self.pending_chunks.push((wx, wy, brand_new));
    }

    /// Marks specific chunk levels dirty for `Bullet.updatePhysicsForLevelIfNeeded`
    /// after square mutations.
    pub fn mark_physics_dirty(&self, levels: impl IntoIterator<Item = (i32, i32, i32)>) {
        with_world(|w| {
            if let Some(cell) = w.cell.as_mut() {
                ChunkPhysics::mark_physics_dirty(cell, levels);
            }
        });
    }

    /// Processes all chunks handed off since the last tick: spawns vehicles on
    /// brand-new chunks (`IsoChunk.AddVehicles`) or adopts `LoadedVehicle`s
    /// from `vehicles.db`, then adds each to the world/cell manager.
    pub fn process_pending_chunks(
        &mut self,
        lua: &mut LuaManager,
        sprites: Option<&Rc<RefCell<IsoSpriteManager>>>,
    ) {
        if self.pending_chunks.is_empty() {
            return;
        }
        let chunks = std::mem::take(&mut self.pending_chunks);
        let opts = self.spawn_options.clone();
        pz_vehicles::lua::with_thread(&mut lua.thread, || {
            for (wx, wy, brand_new) in chunks {
                let to_add: Vec<VehicleRef> = if brand_new {
                    let Some(sp_rc) = sprites else { continue };
                    let Ok(sp) = sp_rc.try_borrow() else { continue };
                    let spawned = look_at_world(|w| {
                        let (Some(cell), Some(meta)) = (w.cell.as_ref(), w.meta_grid.as_ref())
                        else {
                            return Vec::new();
                        };
                        let sw = CellSpawnWorld {
                            cell,
                            sprites: &sp,
                            meta,
                        };
                        let mut spawner = ChunkSpawner::new(wx, wy, &sw, opts.clone());
                        spawner.add_vehicles();
                        spawner.vehicles
                    });
                    if !spawned.is_empty() {
                        with_world(|w| {
                            if let Some(cell) = w.cell.as_mut() {
                                for v in &spawned {
                                    cell_link::add_to_chunk(cell, v, (wx, wy));
                                }
                            }
                        });
                    }
                    spawned
                } else {
                    with_world(|w| {
                        let Some(cell) = w.cell.as_mut() else {
                            return Vec::new();
                        };
                        cell_link::adopt_loaded(cell, wx, wy, |lv| Some(from_save(&lv.vehicle)))
                    })
                };
                for v in to_add {
                    manager::add_to_world(&v);
                }
            }
        });
    }

    /// Syncs `GameTime`, steps `WorldSimulation` + all live cell vehicles,
    /// advances part animations, updates `VirtualVehicleManager`, and applies
    /// queued DB updates/removals.
    #[allow(clippy::too_many_arguments)]
    pub fn update_frame(
        &mut self,
        lua: &mut LuaManager,
        sim: &FrameSim,
        sprites: Option<&Rc<RefCell<IsoSpriteManager>>>,
        streamer: Option<&mut ChunkStreamer>,
        vehicles_conn: Option<&mut pz_sqlite::Connection>,
        save_ctx: Option<&SaveCtx<'_>>,
    ) {
        if let Some(s) = streamer.as_deref() {
            self.sync_chunk_maps(s);
        }
        self.process_pending_chunks(lua, sprites);

        let (gt_state, unmodded_mult) = {
            let gt = sim.game_time.borrow();
            let ctx = pz_lua_api::bind_climate::LuaClimateContext::new();
            let unmodded = gt.get_unmodded_multiplier(&ctx);
            let time_delta = gt.get_time_delta(&ctx);
            let now_ms = pz_lua_api::player_db::current_time_millis();
            (
                GameTimeState {
                    multiplier: gt.get_multiplier(&ctx),
                    time_delta,
                    thirty_fps_multiplier: gt.get_thirty_fps_multiplier(&ctx),
                    inv_multiplier: gt.get_inv_multiplier(&ctx),
                    unmodded_multiplier: unmodded,
                    physics_seconds_since_last_update: time_delta,
                    world_age_hours: gt.world_age_hours(),
                    delta_minutes_per_day: gt.get_delta_minutes_per_day(),
                    server_time_mills: now_ms,
                },
                unmodded,
            )
        };
        env::set_now_ms(gt_state.server_time_mills);
        env::set_time(gt_state);
        env::set_sandbox(self.sandbox_cfg.clone());
        if let Ok(gt) = sim.game_time.try_borrow() {
            world_sim::set_air_temperature(gt.climate.get_temperature());
        }

        pz_vehicles::lua::with_thread(&mut lua.thread, || {
            manager::process_add_vehicles();
            self.seat_saved_players();
            manager::update_frame();
            self.check_containers_in_reach(sim.realworld_seconds);
        });

        self.render_store
            .borrow_mut()
            .update_animations(unmodded_mult);

        self.update_meta_vehicle_sounds(gt_state.time_delta);

        if let Some(ctx) = save_ctx {
            let queued = {
                let mut ids = self.ids.borrow_mut();
                virtual_vehicle::with_manager(|m| {
                    m.update(Some(&mut ids), ctx);
                    m.take_queued()
                })
            };
            if let Some(streamer) = streamer {
                let rows = queued.into_iter().filter_map(Result::ok);
                streamer.queue_vehicle_updates(rows);
            }
        }

        self.flush_pending_db_removes(vehicles_conn);
    }

    /// Synchronizes Bullet's per-player static collision chunk maps with the
    /// streamer's current `IsoChunkMap` origins (scrolling incrementally when
    /// adjacent, or reactivating after a whole-grid jump).
    pub fn sync_chunk_maps(&mut self, streamer: &ChunkStreamer) {
        let w = self.chunk_grid_width;
        let count = streamer.num_players().min(self.bullet_chunk_maps.len());
        for i in 0..count {
            let cm = streamer.chunk_map(i);
            let target = (!cm.ignore).then_some((cm.world_x - w / 2, cm.world_y - w / 2, w));
            self.sync_bullet_chunk_map(i as i32, target);
        }
        for i in count..self.bullet_chunk_maps.len() {
            self.sync_bullet_chunk_map(i as i32, None);
        }
    }

    /// Updates a single player's Bullet chunk map from its last tracked bounds
    /// to `target` using `scroll_chunk_map` for small shifts and
    /// `deactivate_chunk_map` + `activate_chunk_map` for jumps or resizes.
    pub(crate) fn sync_bullet_chunk_map(
        &mut self,
        player_index: i32,
        target: Option<(i32, i32, i32)>,
    ) {
        let idx = player_index as usize;
        if idx >= self.bullet_chunk_maps.len() {
            return;
        }
        let current = self.bullet_chunk_maps[idx];
        if current == target {
            return;
        }
        match (current, target) {
            (None, Some((wx, wy, w))) => {
                let _ = Bullet::call(|b| b.activate_chunk_map(player_index, wx, wy, w));
            }
            (Some(_), None) => {
                let _ = Bullet::call(|b| b.deactivate_chunk_map(player_index));
            }
            (Some((old_x, old_y, old_w)), Some((wx, wy, w))) => {
                let dx = wx - old_x;
                let dy = wy - old_y;
                if old_w == w && dx.abs() + dy.abs() <= 4 {
                    let mut cx = old_x;
                    let mut cy = old_y;
                    while cx > wx {
                        let _ = Bullet::call(|b| b.scroll_chunk_map(player_index, 0));
                        cx -= 1;
                    }
                    while cx < wx {
                        let _ = Bullet::call(|b| b.scroll_chunk_map(player_index, 1));
                        cx += 1;
                    }
                    while cy > wy {
                        let _ = Bullet::call(|b| b.scroll_chunk_map(player_index, 2));
                        cy -= 1;
                    }
                    while cy < wy {
                        let _ = Bullet::call(|b| b.scroll_chunk_map(player_index, 3));
                        cy += 1;
                    }
                } else {
                    let _ = Bullet::call(|b| {
                        b.deactivate_chunk_map(player_index)?;
                        b.activate_chunk_map(player_index, wx, wy, w)
                    });
                }
            }
            (None, None) => {}
        }
        self.bullet_chunk_maps[idx] = target;
    }

    /// Flushes queued `permanently_remove` SQL deletions into `vehicles.db` so
    /// removals made right before saving or quitting are never lost.
    pub fn flush_pending_db_removes(&mut self, vehicles_conn: Option<&mut pz_sqlite::Connection>) {
        let Some(conn) = vehicles_conn else {
            return;
        };
        let removes = std::mem::take(&mut self.events_state.borrow_mut().pending_db_removes);
        for sql_id in removes {
            vehicles_db::remove_vehicle(conn, sql_id);
        }
    }

    /// `VirtualVehicleManager.save()` during quit / hot save: queues every
    /// virtual vehicle's current row onto the chunk streamer.
    pub fn save_virtual_vehicles(
        &mut self,
        streamer: Option<&mut ChunkStreamer>,
        vehicles_conn: Option<&mut pz_sqlite::Connection>,
        ctx: &SaveCtx<'_>,
    ) {
        self.flush_pending_db_removes(vehicles_conn);
        let queued = {
            let mut ids = self.ids.borrow_mut();
            virtual_vehicle::with_manager(|m| {
                m.save(Some(&mut ids), ctx);
                m.take_queued()
            })
        };
        if let Some(streamer) = streamer {
            let rows = queued.into_iter().filter_map(Result::ok);
            streamer.queue_vehicle_updates(rows);
        }
    }

    /// Removes runtime vehicles transferred to virtual meta when their chunk
    /// unloaded (`IsoChunk.removeFromWorld` -> `BaseVehicle.removeFromWorld`),
    /// then prunes render models and lightbars.
    pub fn vehicles_to_meta(&mut self, sql_ids: &[i32]) {
        if sql_ids.is_empty() {
            return;
        }
        let vehicles = manager::cell_vehicles();
        let mut gone = Vec::new();
        for v in vehicles {
            let id = v.st().sql_id;
            if id > 0 && sql_ids.contains(&id) {
                gone.push(v.id());
                v.remove_from_world();
            }
        }
        animals_go_too(gone);
        self.prune_render_and_lights();
    }

    /// Removes runtime vehicles residing in unloaded chunk `(wx, wy)` from the
    /// cell and Bullet (`BaseVehicle.removeFromWorld`), then cleans up render
    /// models and lightbar lampposts.
    pub fn chunk_removed(&mut self, wx: i32, wy: i32) {
        self.brand_new_chunks.remove(&(wx, wy));
        self.pending_chunks.retain(|&(x, y, _)| (x, y) != (wx, wy));
        let vehicles = manager::cell_vehicles();
        let mut gone = Vec::new();
        for v in vehicles {
            let vwx = pz_world::java::fastfloor(v.x()).div_euclid(pz_world::chunk::CHUNK_WIDTH);
            let vwy = pz_world::java::fastfloor(v.y()).div_euclid(pz_world::chunk::CHUNK_WIDTH);
            if (vwx, vwy) == (wx, wy) {
                gone.push(v.id());
                v.remove_from_world();
            }
        }
        animals_go_too(gone);
        self.prune_render_and_lights();
    }

    fn prune_render_and_lights(&self) {
        let live: HashSet<usize> = manager::cell_vehicles()
            .iter()
            .map(|v| Rc::as_ptr(v) as usize)
            .collect();
        self.events_state.borrow_mut().prune_stale_lights(&live);
        self.render_store.borrow_mut().prune_stale(&live);
    }

    /// Builds [`FrameObjects::moving`] render entries for every vehicle in
    /// `IsoCell.getVehicles()`, updating transforms, lights and damage
    /// overlays.
    #[allow(clippy::too_many_arguments)]
    pub fn render_vehicles(
        &self,
        view: &WorldView<'_>,
        player: usize,
        default_ambient: f32,
        camera: &ModelCamera,
        lighting: &WorldLighting,
        fs: &GameFs,
        tm: &mut TextureManager,
        objects: &mut FrameObjects,
    ) {
        let vehicles = manager::cell_vehicles();
        if vehicles.is_empty() {
            return;
        }
        let sm = pz_lua_api::bind_registry::shared_script_manager();
        let blood_decals = pz_lua_api::bind_core::shared_core()
            .try_borrow()
            .map_or(true, |c| c.get_option_blood_decals() != 0);

        let mut store = self.render_store.borrow_mut();
        let blood_changed = store.last_blood_decals != Some(blood_decals);
        store.last_blood_decals = Some(blood_decals);

        if !store.shadow_loaded {
            store.default_shadow = tm.shared_texture(fs, DEFAULT_SHADOW_TEXTURE);
            store.shadow_loaded = true;
        }
        let default_shadow = store.default_shadow.clone();
        let Some(media) = store.ensure_media().cloned() else {
            return;
        };

        let tm_cell = RefCell::new(tm);
        let load_tex = |path: &str, _flags: i32| -> Option<Texture> {
            tm_cell.borrow_mut().shared_texture(fs, path)
        };
        // Load with `reflections: false` (`_noreflect`) until SkyBox textures are wired.
        let model_source = MediaVehicleModels::with_cache(&media, sm.clone(), false, &load_tex, store.read.clone());
        let item_part_model = |_part: &PartRef, _model_id: &str| -> Option<String> { None };

        for v in &vehicles {
            let key = Rc::as_ptr(v) as usize;
            let model_count = v.st().models.len();
            let entry = store.models.entry(key).or_insert_with(|| {
                let mut load_tex_mut = |path: &str, _flags: i32| -> Option<Texture> {
                    tm_cell.borrow_mut().shared_texture(fs, path)
                };
                VehicleModelEntry {
                    weak: Rc::downgrade(v),
                    set: VehicleModelSet::create(
                        v,
                        &model_source,
                        &mut load_tex_mut,
                        &item_part_model,
                    ),
                    model_count,
                }
            });
            if entry.model_count != model_count {
                entry.set.sync(v, &model_source, &item_part_model);
                entry.model_count = model_count;
            }
            entry.set.update_transform(v);
            entry.set.instance.update_lights(v);
            let needs_damage = blood_changed || v.st().do_damage_overlay;
            if needs_damage {
                v.st_mut().do_damage_overlay = false;
                entry.set.instance.do_damage_overlay(v, blood_decals);
            }

            let (vx, vy, vz) = (v.x(), v.y(), v.z());
            let (sx, sy, sz) = (vx.floor() as i32, vy.floor() as i32, vz.floor() as i32);
            let sq_light = lighting.square_light(player as i32, sx, sy, sz);
            let ambient = sq_light
                .map(|l| {
                    let c = interpolate_light(&l.vert_light, vx - sx as f32, vy - sy as f32);
                    [c.r, c.g, c.b]
                })
                .unwrap_or([default_ambient; 3]);
            let (square_light, seen) = sq_light.map_or(([default_ambient; 3], true), |l| {
                let c = l.light_info;
                ([c.r, c.g, c.b], l.vis & 2 != 0 || pz_world_render::lighting::full_view())
            });
            let lights = SquareLight::from_result_lights(
                lighting.result_lights(player as i32, sx, sy, sz),
            );
            let _ = view;
            let frame = VehicleFrame {
                alpha: 1.0,
                ambient,
                lights,
                sky_texture_shift: 0.0,
                sky_textures: [None, None],
                square_light,
                seen,
                slope: None,
                default_shadow: default_shadow.clone(),
            };
            let mut object = render_vehicle_object(v, &entry.set, &frame, camera);
            // The numbers of characters are half as long.
            object.mover = Some(key as u64 | 1 << 63);
            objects.moving.push(object);
        }
    }

    /// `WorldSimulation.destroy()`, `VehicleIDMap.Reset()`, `VirtualVehicleManager.Reset()`,
    /// `VehicleType.Reset()`, and Bullet/render teardown on `IngameState.exit`.
    pub fn reset(&mut self) {
        self.sounds.stop();
        self.events_state.borrow_mut().clear_all_lights();
        self.render_store.borrow_mut().clear();
        self.brand_new_chunks.clear();
        self.pending_chunks.clear();
        self.bullet_chunk_maps = [None; 4];
        self.meta_sound_cooldowns.clear();
        world_sim::destroy();
        world_sim::reset();
        manager::reset();
        virtual_vehicle::with_manager(|m| m.reset());
        vehicle_type::reset();
        spawn_reset();
        env::set_vehicle_ids(None);
        SHARED_BULLET.with(|b| *b.borrow_mut() = None);
        let _ = Bullet::install(Box::new(NoPhysics));
    }

    /// A vehicle whose containers are to be filled.
    pub(crate) fn fill_later(&self, vehicle: i16) {
        self.events_state.borrow_mut().to_fill.push_back(vehicle);
    }

    /// The next vehicle with containers to fill.
    pub(crate) fn next_to_fill(&self) -> Option<i16> {
        self.events_state.borrow_mut().to_fill.pop_front()
    }

    /// What the vehicles did since the last call.
    pub(crate) fn take_news(&self) -> Vec<VehicleNews> {
        std::mem::take(&mut self.events_state.borrow_mut().news)
    }

    /// Notes where the zombies that may stand around an occupied vehicle
    /// are, for `SurroundVehicle`.
    pub(crate) fn note_zombies_around(&self, zombies: &pz_characters::CharacterList<LuaItem>) {
        let mut around = self.around.borrow_mut();
        around.clear();
        let occupied: Vec<VehicleRef> = manager::with_cell_vehicles(|all| {
            all.iter().filter(|v| v.st().passengers.iter().any(|p| p.character.is_some())).cloned().collect()
        });
        if occupied.is_empty() {
            return;
        }
        for z in zombies.iter() {
            let c = &z.vars;
            let Some(_) = occupied.iter().find(|v| (v.x() - c.x).abs() < 12.0 && (v.y() - c.y).abs() < 12.0) else {
                continue;
            };
            let target = z.vars.target.and_then(|id| {
                let p = local_players().into_iter().flatten().find(|p| p.try_borrow().is_ok_and(|p| p.id == id))?;
                let p = p.try_borrow().ok()?;
                Some(SurroundTarget { x: p.vars.x, y: p.vars.y, seat: p.path.vehicle.map_or(-1, |_| p.path.vehicle_seat) })
            });
            let key = z.mover_id_of().0;
            around.insert(key, SurroundZombie {
                key,
                x: c.x,
                y: c.y,
                z: c.z,
                on_floor: c.on_floor,
                can_walk: z.zombie.can_walk,
                dead: z.is_dead(),
                reused: false,
                target,
            });
        }
    }

    /// `IsoPlayer.checkVehicleContainers()`, four times a second: the loot
    /// window is told when the containers of the vehicles next to a player
    /// are others.
    fn check_containers_in_reach(&mut self, seconds: f32) {
        self.reach_check -= seconds;
        if self.reach_check > 0.0 {
            return;
        }
        self.reach_check = 0.25;
        for (i, player) in local_players().into_iter().enumerate() {
            let mut now = Vec::new();
            if let Some(player) = player {
                let Some((x, y, z)) = player.try_borrow().ok().map(|p| (p.vars.x, p.vars.y, p.vars.z)) else { continue };
                let near: Vec<VehicleRef> = manager::with_cell_vehicles(|all| {
                    all.iter()
                        .filter(|v| (v.x() - x).abs() < 6.0 && (v.y() - y).abs() < 6.0 && (v.z() - z).abs() < 1.0)
                        .cloned()
                        .collect()
                });
                let chr = pz_lua_api::bind_character_sim::character_value(&player);
                for v in near {
                    for (n, p) in v.parts().iter().enumerate() {
                        if pz_lua_api::bind_vehicles::seats::can_access_container(&v, p, &chr) {
                            now.push((v.id(), n as i32));
                        }
                    }
                }
            }
            if self.reached[i] != now {
                self.reached[i] = now;
                self.events_state.borrow_mut().news.push(VehicleNews::ContainersChanged);
            }
        }
    }

    /// `playPartAnim(part, animId)`.
    pub(crate) fn play_part_anim(&self, v: &VehicleRef, part: &str, anim: &str) {
        let key = Rc::as_ptr(v) as usize;
        if let (Some(entry), Some(part)) = (self.render_store.borrow_mut().models.get_mut(&key), v.part_by_id(part)) {
            entry.set.play_part_anim(&part, anim);
        }
    }

    /// Plays what the vehicles near the players sound like now.
    pub(crate) fn update_sounds(&mut self, seconds: f32) {
        let ears: Vec<(f32, f32)> = local_players()
            .into_iter()
            .flatten()
            .filter_map(|p| p.try_borrow().ok().map(|p| (p.vars.x, p.vars.y)))
            .collect();
        pz_lua_api::bind_vehicles::workshop::tick_emitters();
        for v in self.sounds.update(&manager::cell_vehicles(), &ears, seconds) {
            pz_lua_api::bind_vehicles::seats::horn_noise(&v);
        }
    }

    /// Seats any loaded local player that still has a pending `saved_vehicle`
    /// into its matching live runtime [`BaseVehicle`] once that vehicle's chunk
    /// has been adopted into `pz_vehicles::manager`.
    pub fn seat_saved_players(&mut self) -> usize {
        let vehicles = manager::cell_vehicles();
        if vehicles.is_empty() {
            return 0;
        }
        let mut seated = 0usize;
        for idx in 0..4 {
            let Some(player) = pz_lua_api::bind_players::player(idx) else {
                continue;
            };
            let sv = match player.try_borrow() {
                Ok(c) => c.saved_vehicle,
                Err(_) => continue,
            };
            let Some(sv) = sv else { continue };
            let seat = sv.seat as i32;
            if seat < 0 {
                if let Ok(mut c) = player.try_borrow_mut() {
                    c.saved_vehicle = None;
                }
                continue;
            }
            // Pick the closest live vehicle within 2.5 tiles of `(sv.x, sv.y)`
            // that has `seat`.
            let best = vehicles
                .iter()
                .filter(|v| seat < v.max_passengers())
                .map(|v| {
                    let dx = v.x() - sv.x;
                    let dy = v.y() - sv.y;
                    (dx * dx + dy * dy, v)
                })
                .filter(|(d2, _)| *d2 <= 6.25)
                .min_by(|(a, _), (b, _)| a.total_cmp(b))
                .map(|(_, v)| v.clone());
            let Some(v) = best else { continue };
            if pz_lua_api::bind_vehicles::seats::enter(&v, seat, &player) {
                if sv.running && !v.is_engine_running() {
                    v.engine_do_running();
                }
                seated += 1;
            }
        }
        seated
    }

    /// Reads the live [`SeatedVehicleEnv`] for local player `player_idx` if
    /// seated in a live runtime vehicle.
    pub fn seated_vehicle_env(&self, player_idx: usize) -> Option<SeatedVehicleEnv> {
        let (v, seat) = local_player_seat(player_idx)?;
        let has_roof = v.script_passenger(seat, |p| p.has_roof).unwrap_or(true);
        let windshield_destroyed = v.part_by_id("Windshield").is_some_and(|w| {
            let st = w.st();
            st.condition <= 0 || st.item.is_none()
        });
        let speed_kmh = v.current_speed_kmh();
        let inside_temperature = v
            .heater()
            .and_then(|h| {
                h.st()
                    .mod_data
                    .as_ref()
                    .and_then(|t| t.get_str("temperature").as_num())
            })
            .unwrap_or(0.0) as f32;
        Some(SeatedVehicleEnv {
            has_roof,
            windshield_destroyed,
            speed_kmh,
            inside_temperature,
        })
    }

    /// Writes `saved_vehicle` back onto any currently seated local player so
    /// `PlayerDB` persists their seat, vehicle coordinates, and engine state.
    pub fn sync_saved_vehicles_for_save(&self) {
        for idx in 0..4 {
            let Some((v, seat)) = local_player_seat(idx) else { continue };
            let Some(player) = pz_lua_api::bind_players::player(idx) else {
                continue;
            };
            if let Ok(mut c) = player.try_borrow_mut() {
                c.saved_vehicle = Some(pz_characters::character::save::SavedVehicle {
                    x: v.x(),
                    y: v.y(),
                    seat: seat as i16,
                    running: v.is_engine_running(),
                });
            };
        }
    }

    /// Emits periodic meta world sounds (`VehicleSounds` repeats) for off-cell
    /// [`VirtualVehicleManager`] vehicles with an active alarm, siren, or
    /// running engine.
    pub fn update_meta_vehicle_sounds(&mut self, dt_secs: f32) -> usize {
        const REPEAT_INTERVAL_SECS: f32 = 4.0;
        let active: Vec<(i32, i32, i32, i32, i32, i32)> = virtual_vehicle::with_manager(|m| {
            m.vehicles
                .iter()
                .filter_map(|vv| {
                    let v = &vv.vehicle;
                    let battery = v.battery_charge() > 0.0;
                    let alarm = battery && v.has_alarm() && v.st().alarm.start_time > 0.0;
                    let siren = battery && v.has_lightbar() && v.st().lightbar_siren_mode != 0;
                    let (radius, volume) = if alarm || siren {
                        (150, 150)
                    } else if v.is_engine_running() {
                        ((v.engine_loudness()).max(20), 50)
                    } else {
                        return None;
                    };
                    Some((
                        vv.sql_id,
                        vv.x.floor() as i32,
                        vv.y.floor() as i32,
                        vv.z.floor() as i32,
                        radius,
                        volume,
                    ))
                })
                .collect()
        });
        let active_ids: HashSet<i32> = active.iter().map(|e| e.0).collect();
        self.meta_sound_cooldowns
            .retain(|id, _| active_ids.contains(id));

        let mut due = Vec::new();
        for (sql_id, x, y, z, radius, volume) in active {
            let rem = self.meta_sound_cooldowns.entry(sql_id).or_insert(0.0);
            *rem -= dt_secs.max(0.0);
            if *rem <= 0.0 {
                *rem = REPEAT_INTERVAL_SECS;
                due.push((sql_id, x, y, z, radius, volume));
            }
        }
        if due.is_empty() {
            return 0;
        }
        let emitted = due.len();
        look_at_world(|w| {
            let Some(cell) = w.cell.as_ref() else {
                return;
            };
            let mut effects = pz_world_sound::NoEffects;
            let mut adapter = pz_world_sound::WorldSoundAdapter::new(cell, 2, &mut effects);
            let sounds = pz_lua_api::bind_zombie::shared_world_sounds();
            let mut sounds = sounds.borrow_mut();
            for (sql_id, x, y, z, radius, volume) in due {
                let source = pz_audio::world_sound::SoundSource {
                    id: sql_id as u64,
                    ..Default::default()
                };
                sounds.add_sound(&mut adapter, Some(source), x, y, z, radius, volume);
            }
        });
        emitted
    }

    /// Access to the runtime's [`VehicleIds`] for `StreamCtx::vehicle_ids`.
    pub fn ids(&self) -> &Rc<RefCell<VehicleIds>> {
        &self.ids
    }

    /// Helper constructing a fresh [`RuntimeVehicleSaver`] for `StreamCtx`.
    pub fn saver() -> RuntimeVehicleSaver<'static> {
        RuntimeVehicleSaver::default()
    }

    /// Helper constructing a fresh [`VirtualVehicleMeta`] for `StreamCtx`.
    pub fn meta_hook() -> VirtualVehicleMeta {
        VirtualVehicleMeta::default()
    }

    /// Current chunk physics helper (for tests and callers).
    pub fn chunk_physics(&self) -> &Rc<RefCell<ChunkPhysics>> {
        &self.chunk_physics
    }

    /// Current chunk grid width.
    pub fn chunk_grid_width(&self) -> i32 {
        self.chunk_grid_width
    }
}

fn spawn_reset() {
    pz_vehicles::spawn::reset_checked_vehicles();
}

impl IsoWorld {
    /// Initializes `WorldVehicles` (Bullet physics, scripts, `VehicleIds`,
    /// `VehicleZoneDistribution`) once meta bounds and `VehiclesDB2` are ready.
    pub fn init_vehicles(
        &mut self,
        lua: &LuaManager,
        sb: &Rc<RefCell<pz_sandbox::SandboxOptions>>,
        chunk_map: (i32, i32, i32),
    ) {
        let meta_bounds = look_at_world(|w| {
            w.meta_grid
                .as_ref()
                .map_or((0, 0, 0, 0), |m| (m.min_x, m.min_y, m.max_x, m.max_y))
        });
        let wv = WorldVehicles::init(
            &self.game_dir,
            lua,
            sb,
            self.vehicles.conn.as_mut(),
            self.sprites.clone(),
            self.render.clone(),
            meta_bounds,
            chunk_map,
        );
        self.vehicles_runtime = Some(wv);
    }

    /// Loads `inMeta` rows from `vehicles.db` into `VirtualVehicleManager` on
    /// `IngameState.enter`.
    pub fn load_vehicles_in_meta(&mut self, lua: &mut LuaManager) {
        let Some(mut wv) = self.vehicles_runtime.take() else {
            return;
        };
        let Some(sp_rc) = self.sprites.clone() else {
            self.vehicles_runtime = Some(wv);
            return;
        };
        let Some(save_tables) = self.save_tables.clone() else {
            self.vehicles_runtime = Some(wv);
            return;
        };
        let items: &dyn pz_world::save::items::ItemRegistry = self
            .items
            .as_ref()
            .map(|i| i as &dyn pz_world::save::items::ItemRegistry)
            .unwrap_or(&pz_world::save::items::AllItems);
        let sprites = sp_rc.borrow();
        let save_settings = pz_world::save::SaveSettings::default();
        let ctx = SaveCtx {
            sprites: &sprites,
            tables: &save_tables,
            settings: &save_settings,
            items,
            hooks: &pz_world::save::NoSaveHooks,
            meta: None,
        };
        wv.load_vehicles_in_meta(lua, self.vehicles.conn.as_mut(), &ctx);
        self.vehicles_runtime = Some(wv);
    }

    /// Runs pending chunk vehicle spawning / adoption (call with `&mut LuaManager`).
    pub fn process_pending_vehicle_chunks(&mut self, lua: &mut LuaManager) {
        let sprites = self.sprites.clone();
        if let Some(wv) = self.vehicles_runtime.as_mut() {
            wv.process_pending_chunks(lua, sprites.as_ref());
        }
    }

    /// Per-frame vehicle physics, vehicle/driver updates, animations and
    /// `VirtualVehicleManager` tick.
    pub fn update_vehicles(
        &mut self,
        lua: &mut LuaManager,
        sim: &FrameSim,
    ) -> pz_characters::character::state::StateResult<()> {
        let Some(mut wv) = self.vehicles_runtime.take() else {
            return Ok(());
        };
        // A fault in here must not take every vehicle with it.
        crate::guard::part("los coches", || {
            wv.note_zombies_around(&self.zombies);
            let sp_rc = self.sprites.clone();
            wv.process_pending_chunks(lua, sp_rc.as_ref());
            let save_tables = self.save_tables.clone();
            let items: &dyn pz_world::save::items::ItemRegistry = self
                .items
                .as_ref()
                .map(|i| i as &dyn pz_world::save::items::ItemRegistry)
                .unwrap_or(&pz_world::save::items::AllItems);
            let save_settings = pz_world::save::SaveSettings::default();
            if let (Some(sp_rc), Some(save_tables)) = (sp_rc.as_ref(), save_tables.as_ref()) {
                let sprites = sp_rc.borrow();
                let ctx = SaveCtx {
                    sprites: &sprites,
                    tables: save_tables,
                    settings: &save_settings,
                    items,
                    hooks: &pz_world::save::NoSaveHooks,
                    meta: None,
                };
                wv.update_frame(
                    lua,
                    sim,
                    None,
                    self.streamer.as_mut(),
                    self.vehicles.conn.as_mut(),
                    Some(&ctx),
                );
            } else {
                wv.update_frame(
                    lua,
                    sim,
                    sp_rc.as_ref(),
                    self.streamer.as_mut(),
                    self.vehicles.conn.as_mut(),
                    None,
                );
            }
            wv.update_sounds(sim.realworld_seconds);
        });
        self.vehicles_runtime = Some(wv);
        self.vehicle_contacts(lua, sim)
    }

    /// Queues all active `VirtualVehicleManager` rows onto the streamer during
    /// quit save.
    pub fn save_virtual_vehicles(&mut self) {
        let Some(mut wv) = self.vehicles_runtime.take() else {
            return;
        };
        wv.sync_saved_vehicles_for_save();
        if let (Some(sp_rc), Some(save_tables)) = (self.sprites.as_ref(), self.save_tables.as_ref())
        {
            let items: &dyn pz_world::save::items::ItemRegistry = self
                .items
                .as_ref()
                .map(|i| i as &dyn pz_world::save::items::ItemRegistry)
                .unwrap_or(&pz_world::save::items::AllItems);
            let sprites = sp_rc.borrow();
            let save_settings = pz_world::save::SaveSettings::default();
            let ctx = SaveCtx {
                sprites: &sprites,
                tables: save_tables,
                settings: &save_settings,
                items,
                hooks: &pz_world::save::NoSaveHooks,
                meta: None,
            };
            wv.save_virtual_vehicles(
                self.streamer.as_mut(),
                self.vehicles.conn.as_mut(),
                &ctx,
            );
        } else {
            wv.flush_pending_db_removes(self.vehicles.conn.as_mut());
        }
        self.vehicles_runtime = Some(wv);
    }

    /// Tears down Bullet physics and vehicle runtime on `IngameState.exit`.
    pub fn reset_vehicles(&mut self) {
        if let Some(mut wv) = self.vehicles_runtime.take() {
            wv.flush_pending_db_removes(self.vehicles.conn.as_mut());
            wv.reset();
        }
    }
}

pub(crate) mod contact;
mod sounds;
mod thump;
pub(crate) use thump::{aim_of, thump, thump_info};
#[cfg(test)]
mod contact_tests;
/// The animals in the vehicles that left, saved with them.
fn animals_go_too(vehicles: Vec<i16>) {
    if let Some(live) = pz_lua_api::live_animals::current() {
        pz_lua_api::live_animals::trailer::gone(&live, vehicles.into_iter());
    }
}

#[cfg(test)]
mod tests;
