//! The population manager over the real world: [`SittingChecks`] on the
//! adapter (`getSquareForSittingZombie`'s `movingObjects` test and
//! `PolygonalMap2.lineClearCollide`), and a [`WorldPopulationHost`] that
//! reads the cell through `RealZombies` while it holds the adapter.

use pz_characters::character::zombie::population::RealZombies;
use pz_pathfind::main_thread::{LineClearCollideMain, MainThreadMap};
use pz_pathfind::square_bits::SquareBits;
use pz_world::{GameRand, ObjectHooks};
use pz_world_popman::{PopulationView, SittingChecks, WorldPopulationHost};

use crate::StatesWorldAdapter;

pz_vehicles::pathfind_adapter!(pz_pathfind);

/// Borrow the current cell directly. A Lua climb query can already hold
/// the world owner when collision scans a neighbouring chunk.
pub(crate) struct CellVehicles<'a>(pub(crate) &'a pz_world::IsoCell);
impl pz_pathfind::game_vehicle::VehicleSource for CellVehicles<'_> {
    fn for_each_vehicle(&self, f: &mut dyn FnMut(&dyn pz_pathfind::game_vehicle::GameVehicle)) {
        for vehicle in pz_vehicles::pathfind_view::cell_vehicles() {
            f(&PathfindVehicle(vehicle));
        }
    }

    fn for_each_vehicle_in_chunk(&self, x: i32, y: i32,
        f: &mut dyn FnMut(&dyn pz_pathfind::game_vehicle::GameVehicle) -> bool) {
        if let Some(list) = self.0.chunk_vehicles(x, y) {
            for vehicle in list.of_type::<pz_vehicles::BaseVehicle>() {
                if f(&PathfindVehicle(vehicle)) { break }
            }
        }
    }
}

impl StatesWorldAdapter<'_> {
    /// The landing query used by IsoWindow.canClimbThroughHelper.
    pub(crate) fn can_stand_at_window(&self, x: f32, y: f32, z: i32) -> bool {
        let cell = &*self.cell;
        let sprites = &*self.sprites;
        let hooks = ObjectHooks::new(cell, sprites);
        let Ok(bits) = SquareBits::new(sprites, self.meta, cell, &hooks) else {
            // A host with partial sprite definitions supplies its own collision query.
            return self.engine.can_stand_at(x, y, z, 19);
        };
        let vehicles = CellVehicles(cell);
        let map = MainThreadMap::new(&bits, &vehicles);
        LineClearCollideMain::new(&map).can_stand_at_old(x, y, z as f32, None, 19)
    }
}

impl SittingChecks for StatesWorldAdapter<'_> {
    /// [`StatesEngine::has_moving_objects`](crate::StatesEngine::has_moving_objects).
    fn has_moving_objects(&self, x: i32, y: i32, z: i32) -> bool {
        self.engine.has_moving_objects((x, y, z))
    }

    /// `PolygonalMap2.instance.lineClearCollide(fromX, fromY, toX, toY, z,
    /// null, bIgnoreDoors, bCloseToWalls)` over the cell, with the cell's
    /// vehicles (`pz-vehicles`' pathfind view): true when blocked.
    fn line_clear_collide(
        &self,
        from_x: f32,
        from_y: f32,
        to_x: f32,
        to_y: f32,
        z: i32,
        ignore_doors: bool,
        close_to_walls: bool,
    ) -> bool {
        let cell = &*self.cell;
        let sprites = &*self.sprites;
        let hooks = ObjectHooks::new(cell, sprites);
        let Ok(bits) = SquareBits::new(sprites, self.meta, cell, &hooks) else {
            return false;
        };
        // The cars of the cell at hand: asking the world for them again,
        // with the population changing it, closed the game on entering.
        let vehicles = CellVehicles(cell);
        let mut map = MainThreadMap::new(&bits, &vehicles);
        map.is_server = self.settings.server;
        LineClearCollideMain::new(&map).line_clear_collide(
            from_x,
            from_y,
            to_x,
            to_y,
            z,
            None,
            ignore_doors,
            close_to_walls,
        )
    }
}

/// The world `zombies` holds, for [`WorldPopulationHost::from_ops`].
pub fn population_view<'z, I: 'static>(
    zombies: &'z RealZombies<'_, I, StatesWorldAdapter<'_>>,
) -> PopulationView<'z> {
    let w = &*zombies.world;
    PopulationView {
        cell: &*w.cell,
        meta: w.meta,
        sprites: &*w.sprites,
        checks: w,
    }
}

/// A real zombie of `zombies`' list stands on `(x, y, z)`: it is on that
/// square's `movingObjects` (`createRealZombieAlways` adds it there at
/// once), which the engine's moving-object answer cannot see while the list
/// is lent out.
pub fn real_zombie_on_square<I: 'static>(
    zombies: &RealZombies<'_, I, StatesWorldAdapter<'_>>,
    x: i32,
    y: i32,
    z: i32,
) -> bool {
    zombies
        .zombies
        .iter()
        .any(|c| c.path.current_square == Some((x, y, z)))
}

/// The population host over the real world: squares, wall types and the
/// sitting checks read through `zombies`' adapter between zombie calls.
pub fn population_host<'a, 'r, 'w, I: 'static>(
    rand: &'a mut dyn GameRand,
    zombies: &'a mut RealZombies<'r, I, StatesWorldAdapter<'w>>,
) -> WorldPopulationHost<'a, RealZombies<'r, I, StatesWorldAdapter<'w>>> {
    WorldPopulationHost::from_ops(
        population_view::<I>,
        Some(real_zombie_on_square::<I>),
        rand,
        zombies,
    )
}

/// `PolygonalMap2.lineClearCollide(x1, y1, x2, y2, z, vehicle, ignoreDoors,
/// closeToWalls)` over the cell and its vehicles, `ignore` (the asking
/// vehicle) left out: true when something blocks the line. `None` when the
/// sprites define no square bits.
#[allow(clippy::too_many_arguments)]
pub fn vehicle_line_blocked(
    cell: &pz_world::IsoCell,
    sprites: &pz_world::IsoSpriteManager,
    meta: &pz_world::IsoMetaGrid,
    (x1, y1): (f32, f32),
    (x2, y2): (f32, f32),
    z: i32,
    ignore: i16,
    ignore_doors: bool,
    close_to_walls: bool,
) -> Option<bool> {
    let hooks = ObjectHooks::new(cell, sprites);
    let bits = SquareBits::new(sprites, meta, cell, &hooks).ok()?;
    let vehicles = CellVehicles(cell);
    let map = MainThreadMap::new(&bits, &vehicles);
    Some(LineClearCollideMain::new(&map).line_clear_collide(
        x1,
        y1,
        x2,
        y2,
        z,
        Some(ignore),
        ignore_doors,
        close_to_walls,
    ))
}

/// `PolygonalMap2.canStandAt(x, y, z, vehicle, false, false)`.
pub fn vehicle_can_stand_at(
    cell: &pz_world::IsoCell,
    sprites: &pz_world::IsoSpriteManager,
    meta: &pz_world::IsoMetaGrid,
    (x, y): (f32, f32),
    z: i32,
    ignore: i16,
) -> Option<bool> {
    let hooks = ObjectHooks::new(cell, sprites);
    let bits = SquareBits::new(sprites, meta, cell, &hooks).ok()?;
    let vehicles = CellVehicles(cell);
    let map = MainThreadMap::new(&bits, &vehicles);
    Some(LineClearCollideMain::new(&map).can_stand_at(x, y, z, Some(ignore), false, false))
}
