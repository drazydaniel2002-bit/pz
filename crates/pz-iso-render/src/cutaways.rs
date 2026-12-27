//! `FBORenderCutaways` and the `IsoCell` cutaway helpers it relies on:
//! which squares render this frame (buildings collapsed above the player,
//! orphan structures hidden), which wall squares are cut away
//! (`IsoGridSquare.playerCutawayFlags`: 1 = north wall, 2 = west wall),
//! and the occlusion grid.
//!
//! The original updates this state incrementally from many per-frame
//! checks (`checkPlayerRoom`, `SetCutawayRoomsForPlayer`,
//! `checkExteriorWalls`, `checkSlopedSurfaces`, `checkOccludedRooms`,
//! `doCutawayVisitSquares`, `CalculatePointsOfInterest`,
//! `CalculateBuildingsToCollapse`, `checkHiddenBuildingLevels`,
//! `prepareChunkForUpdating`, `calculateOccludingSquares`) and invalidates
//! chunk textures as it goes. [`Cutaways::update`] recomputes the same end
//! state each frame instead, from what it keeps of each chunk's squares
//! ([`CutawayWorld::revision`] says when they change);
//! [`Drawn`] replaces the invalidation: it finds the textures drawn with
//! another one.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use pz_render::iso::fastfloor;
use rustc_hash::FxHashMap;

use crate::grid::ChunkTable;
use crate::occlusion::{chunk_of, OccludedGrid};
use crate::world::{BuildingId, GarageDoorSpan, RenderObject, RenderSquare, RoomId, SlopeDir, SpriteFlags, TileType};

mod drawn;
pub use drawn::Drawn;

/// `playerCutawayFlags` bit for a cut north wall.
pub const CUTAWAY_N: u8 = 1;
/// `playerCutawayFlags` bit for a cut west wall.
pub const CUTAWAY_W: u8 = 2;

/// A `BuildingDef`'s bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuildingDef {
    pub x: i32,
    pub y: i32,
    pub x2: i32,
    pub y2: i32,
    /// `isEntirelyEmptyOutside()`.
    pub entirely_empty_outside: bool,
}

impl BuildingDef {
    pub fn w(&self) -> i32 {
        self.x2 - self.x
    }

    pub fn h(&self) -> i32 {
        self.y2 - self.y
    }

    /// `new Rectangle(x - 1, y - 1, w + 2, h + 2).contains(px, py)`.
    fn expanded_contains(&self, px: i32, py: i32) -> bool {
        rect_contains(self.x - 1, self.y - 1, self.w() + 2, self.h() + 2, px, py)
    }
}

/// `java.awt.Rectangle.contains(x, y)`.
fn rect_contains(rx: i32, ry: i32, rw: i32, rh: i32, x: i32, y: i32) -> bool {
    rw >= 0 && rh >= 0 && x >= rx && y >= ry && x < rx + rw && y < ry + rh
}

/// The world as cutaways read it: `IsoCell.getGridSquare`, building
/// definitions and the loaded chunks.
pub trait CutawayWorld {
    /// `getGridSquare(x, y, z)`.
    fn square(&self, x: i32, y: i32, z: i32) -> Option<&RenderSquare>;
    /// The building's definition.
    fn building(&self, id: BuildingId) -> Option<BuildingDef>;
    /// `IsoChunk.minLevel/maxLevel` of the loaded chunk `(wx, wy)`.
    fn chunk_levels(&self, wx: i32, wy: i32) -> Option<(i32, i32)>;
    /// The player's on-screen chunks (`perPlayerData.onScreenChunks`).
    fn on_screen_chunks(&self) -> Vec<(i32, i32)>;
    /// Another number whenever a square of the chunk `(wx, wy)`, a building
    /// or the chunk's levels may have changed, other than in what is seen
    /// (`can_see`, `could_see`); `None` when the world does not keep track.
    /// A chunk that is not loaded has one too.
    fn revision(&self, _wx: i32, _wy: i32) -> Option<u64> {
        None
    }
    /// Another number whenever any [`Self::revision`] may be another.
    fn changes(&self) -> Option<u64> {
        None
    }
    /// `IsoCell.maxHeight`.
    fn max_height(&self) -> i32 {
        32
    }
    /// A level that no square is at or above, if the world knows one: there
    /// is nothing to find from there up to [`Self::max_height`].
    fn top(&self) -> i32 {
        self.max_height()
    }
    /// `BuildingDef.getRoofRoomID(level)`: the synthetic room id of a
    /// building's roof at `level`. The original numbers these per cell; any
    /// id distinct from real rooms works.
    fn roof_room_id(&self, building: BuildingId, level: i32) -> Option<RoomId> {
        Some(i64::MIN / 2 + building.0 as i64 * 64 + (level + 32) as i64)
    }
}

/// A plain [`CutawayWorld`]: squares and buildings in hash maps.
#[derive(Clone, Debug, Default)]
pub struct GridWorld {
    pub squares: HashMap<(i32, i32, i32), RenderSquare>,
    pub buildings: HashMap<BuildingId, BuildingDef>,
    /// The on-screen chunks; when empty, every chunk holding a square.
    pub chunks: Vec<(i32, i32)>,
    /// Per-chunk level ranges; chunks not listed span their squares'
    /// levels.
    pub levels: HashMap<(i32, i32), (i32, i32)>,
    /// Per-chunk floor blood ([`crate::weather::SurfaceWorld::chunk_blood`]).
    pub blood: HashMap<(i32, i32), crate::blood::ChunkBlood>,
}

impl GridWorld {
    pub fn insert(&mut self, sq: RenderSquare) {
        self.squares.insert((sq.x, sq.y, sq.z), sq);
    }

    pub fn square_mut(&mut self, x: i32, y: i32, z: i32) -> &mut RenderSquare {
        self.squares.entry((x, y, z)).or_insert_with(|| RenderSquare::new(x, y, z))
    }
}

impl crate::weather::SurfaceWorld for GridWorld {
    fn square(&self, x: i32, y: i32, z: i32) -> Option<&RenderSquare> {
        self.squares.get(&(x, y, z))
    }

    fn chunk_blood(&self, wx: i32, wy: i32) -> Option<&crate::blood::ChunkBlood> {
        self.blood.get(&(wx, wy))
    }
}

impl CutawayWorld for GridWorld {
    fn square(&self, x: i32, y: i32, z: i32) -> Option<&RenderSquare> {
        self.squares.get(&(x, y, z))
    }

    fn building(&self, id: BuildingId) -> Option<BuildingDef> {
        self.buildings.get(&id).copied()
    }

    fn chunk_levels(&self, wx: i32, wy: i32) -> Option<(i32, i32)> {
        if let Some(l) = self.levels.get(&(wx, wy)) {
            return Some(*l);
        }
        let zs = self.squares.keys().filter(|(x, y, _)| chunk_of(*x, *y) == (wx, wy)).map(|k| k.2);
        zs.fold(None, |acc, z| match acc {
            None => Some((z, z)),
            Some((lo, hi)) => Some((lo.min(z), hi.max(z))),
        })
    }

    fn on_screen_chunks(&self) -> Vec<(i32, i32)> {
        if !self.chunks.is_empty() {
            return self.chunks.clone();
        }
        let mut c: Vec<(i32, i32)> = self.squares.keys().map(|k| chunk_of(k.0, k.1)).collect::<HashSet<_>>().into_iter().collect();
        c.sort();
        c
    }
}

/// `IsoCell.playerWindowPeekingRoomId` and the room's building.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeekedRoom {
    pub room: RoomId,
    pub building: BuildingId,
}

/// The player (`IsoCamera.frameState.camCharacter`, `IsoPlayer`) as the
/// cutaways read it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CutawayPlayer {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    /// `getForwardDirection()`.
    pub forward: [f32; 2],
    /// `isAiming()` (player 0).
    pub aiming: bool,
    /// The mouse point of interest (player 0 aiming without a joypad):
    /// see [`mouse_point_of_interest`].
    pub mouse_poi: Option<[f32; 2]>,
    /// The room the player peeks into through a window or door while
    /// outside (see [`peeked_in_room`]).
    pub peeking: Option<PeekedRoom>,
    /// The occlusion grid bounds ([`crate::occlusion::grid_bounds`]);
    /// `None` disables occlusion.
    pub occlusion_bounds: Option<[i32; 4]>,
}

impl CutawayPlayer {
    pub fn at(x: f32, y: f32, z: f32) -> Self {
        CutawayPlayer { x, y, z, forward: [1.0, 0.0], aiming: false, mouse_poi: None, peeking: None, occlusion_bounds: None }
    }
}

/// `CalculatePointsOfInterest`'s mouse point: the mouse's screen position
/// (`Mouse.getX/getY`, plus the camera offset) projected to level `z`.
pub fn mouse_point_of_interest(cam: &crate::Camera, mouse_x: f32, mouse_y: f32, z: i32) -> [f32; 2] {
    let my = mouse_y + (52 * pz_render::iso::TILE_SCALE) as f32;
    let (px, py) = (mouse_x + cam.off_x as f32, my + cam.off_y as f32);
    [pz_render::iso::x_to_iso(px, py, z as f32), pz_render::iso::y_to_iso(px, py, z as f32)]
}

/// A compass direction (`IsoDirections`, without `Max`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir8 {
    N,
    NW,
    W,
    SW,
    S,
    SE,
    E,
    NE,
}

impl Dir8 {
    pub const ALL: [Dir8; 8] = [Dir8::N, Dir8::NW, Dir8::W, Dir8::SW, Dir8::S, Dir8::SE, Dir8::E, Dir8::NE];

    pub fn delta(self) -> (i32, i32) {
        match self {
            Dir8::N => (0, -1),
            Dir8::NW => (-1, -1),
            Dir8::W => (-1, 0),
            Dir8::SW => (-1, 1),
            Dir8::S => (0, 1),
            Dir8::SE => (1, 1),
            Dir8::E => (1, 0),
            Dir8::NE => (1, -1),
        }
    }
}

/// `IsoCell.GetPeekedInBuilding`: the room of the building square next to
/// the player's (outside) square that the player looks into, when nothing
/// blocks the step (`clear(dx, dy)` is `LosUtil.lineClear(...) !=
/// Blocked` for the step from the player's square).
pub fn peeked_in_room(world: &dyn CutawayWorld, square: &RenderSquare, look: Dir8, clear: impl Fn(i32, i32) -> bool) -> Option<PeekedRoom> {
    use Dir8::*;
    let tries: [(&[Dir8], (i32, i32)); 4] = [(&[NW, N, NE], (0, -1)), (&[SW, W, NW], (-1, 0)), (&[SE, S, SW], (0, 1)), (&[NE, E, SE], (1, 0))];
    for (dirs, (dx, dy)) in tries {
        if !dirs.contains(&look) || !clear(dx, dy) {
            continue;
        }
        let Some(t) = world.square(square.x + dx, square.y + dy, square.z) else { continue };
        if let Some(building) = t.cut.building {
            // The building comes from the room, so the room exists.
            return t.cut.room.map(|room| PeekedRoom { room, building });
        }
    }
    None
}

/// `FBORenderCutaways.PointOfInterest`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PointOfInterest {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub mouse_pointer: bool,
}

// Square helpers: IsoGridSquare.has(IsoFlagType) is the union of the
// objects' sprite properties.

fn has(sq: &RenderSquare, f: impl Fn(&SpriteFlags) -> bool) -> bool {
    sq.objects.iter().any(|o| o.sprite.as_ref().is_some_and(|s| f(&s.flags)))
}

fn has_cut_n(sq: &RenderSquare) -> bool {
    sq.objects.iter().any(|o| o.sprite.as_ref().is_some_and(|s| s.cut_n))
}

fn has_cut_w(sq: &RenderSquare) -> bool {
    sq.objects.iter().any(|o| o.sprite.as_ref().is_some_and(|s| s.cut_w))
}

/// `getWall(bNorth)`.
fn get_wall(sq: &RenderSquare, north: bool) -> Option<&RenderObject> {
    sq.objects.iter().find(|o| o.sprite.as_ref().is_some_and(|s| !o.is_wall_se() && ((s.cut_n && north) || (s.cut_w && !north))))
}

/// `getGarageDoor(bNorth)`.
fn get_garage_door(sq: &RenderSquare, north: bool) -> Option<GarageDoorSpan> {
    sq.objects.iter().filter_map(|o| o.garage_door).find(|g| g.north == north)
}

/// `TreatAsSolidFloor`.
fn treat_as_solid_floor(sq: &RenderSquare) -> bool {
    has(sq, |f| f.solidfloor) || sq.cut.has_stairs || sq.cut.sloped.is_some()
}

/// `getFirstMultiLevelObject`.
fn first_multi_level_object(sq: &RenderSquare) -> Option<&RenderObject> {
    sq.objects.iter().find(|o| o.sprite.as_ref().is_some_and(|s| s.grid_levels > 1))
}

fn adjacent<'w>(world: &'w dyn CutawayWorld, sq: &RenderSquare, d: Dir8) -> Option<&'w RenderSquare> {
    let (dx, dy) = d.delta();
    world.square(sq.x + dx, sq.y + dy, sq.z)
}

/// `HasStairsBelow`.
fn has_stairs_below(world: &dyn CutawayWorld, sq: &RenderSquare) -> bool {
    world.square(sq.x, sq.y, sq.z - 1).is_some_and(|b| b.cut.has_stairs)
}

/// `hasFloorAtTopOfStairs`.
fn has_floor_at_top_of_stairs(world: &dyn CutawayWorld, sq: &RenderSquare) -> bool {
    if sq.floor().is_none() {
        return false;
    }
    adjacent(world, sq, Dir8::S).is_some_and(|s| has_stairs_below(world, s)) || adjacent(world, sq, Dir8::E).is_some_and(|e| has_stairs_below(world, e))
}

/// `isRoofRoomSquare`.
pub fn is_roof_room_square(sq: &RenderSquare) -> bool {
    sq.z != 0 && sq.cut.room.is_none() && sq.cut.associated_building.is_some() && treat_as_solid_floor(sq)
}

/// `getRoomID()`, or the roof room of a roof square at `level`.
fn room_or_roof(world: &dyn CutawayWorld, sq: &RenderSquare, level: i32) -> Option<RoomId> {
    if sq.cut.room.is_some() {
        return sq.cut.room;
    }
    if is_roof_room_square(sq) {
        return world.roof_room_id(sq.cut.associated_building?, level);
    }
    None
}

/// `IsoGridOcclusionData.GetBuildingFloorsProjectedOnSquare`: the
/// buildings whose floors (at any level above) project onto `(x, y, z)`,
/// and whether an orphan structure could be in the way.
fn floors_projected_on_square(world: &dyn CutawayWorld, top: i32, out: &mut Vec<BuildingId>, x: i32, y: i32, z: i32) -> bool {
    let mut orphan = false;
    let (mut x, mut y, mut z) = (x, y, z);
    let empty_outside = |b: BuildingId| world.building(b).is_some_and(|d| d.entirely_empty_outside);
    while z < top {
        if let Some(test) = world.square(x, y, z) {
            let mut building = test.cut.building;
            if building.is_none() {
                building = test.cut.roof_hide_building;
                if test.z > 0 && building.is_some_and(empty_outside) {
                    building = None;
                    orphan = true;
                }
            }
            if let Some(b) = building {
                push_unique(out, b);
            }
            let mut drop_z = z - 1;
            while drop_z >= 0 && building.is_none() {
                if let Some(d) = world.square(x, y, drop_z) {
                    building = d.cut.building.or(d.cut.roof_hide_building);
                    if let Some(b) = building {
                        push_unique(out, b);
                    }
                }
                drop_z -= 1;
            }
            if building.is_none() && !orphan && test.z != 0 && test.cut.player_built_floor {
                orphan = true;
            }
        }
        z += 1;
        x += 3;
        y += 3;
    }
    orphan
}

fn push_unique<T: PartialEq>(v: &mut Vec<T>, t: T) {
    if !v.contains(&t) {
        v.push(t);
    }
}

/// `IsoGridOcclusionData.OcclusionFilter`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OcclusionFilter {
    Left,
    Right,
    All,
}

/// `IsoGridOcclusionData` for one square (`LazyInitializeSoftOccluders`):
/// the buildings that could hide it, split by the side of the square they
/// cover.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OcclusionData {
    pub left: Vec<BuildingId>,
    pub right: Vec<BuildingId>,
    pub all: Vec<BuildingId>,
    pub left_orphan: bool,
    pub right_orphan: bool,
}

impl OcclusionData {
    pub fn compute(world: &dyn CutawayWorld, x: i32, y: i32, z: i32) -> Self {
        Self::below(world, world.top().min(world.max_height()), x, y, z)
    }

    /// [`Self::compute`] with no square at `top` or above.
    fn below(world: &dyn CutawayWorld, top: i32, x: i32, y: i32, z: i32) -> Self {
        let mut all = Vec::new();
        let mut left = Vec::new();
        let mut right = Vec::new();
        let mut orphan = false;
        for d in 0..4 {
            orphan |= floors_projected_on_square(world, top, &mut all, x + d, y + d, z);
        }
        let mut left_orphan = false;
        for d in 0..3 {
            left_orphan |= floors_projected_on_square(world, top, &mut left, x + d, y + 1 + d, z);
        }
        let mut right_orphan = false;
        for d in 0..3 {
            right_orphan |= floors_projected_on_square(world, top, &mut right, x + 1 + d, y + d, z);
        }
        left_orphan |= orphan;
        right_orphan |= orphan;
        for b in &all {
            push_unique(&mut left, *b);
            push_unique(&mut right, *b);
        }
        let mut all = left.clone();
        for b in &right {
            push_unique(&mut all, *b);
        }
        OcclusionData { left, right, all, left_orphan, right_orphan }
    }

    pub fn buildings(&self, f: OcclusionFilter) -> &[BuildingId] {
        match f {
            OcclusionFilter::Left => &self.left,
            OcclusionFilter::Right => &self.right,
            OcclusionFilter::All => &self.all,
        }
    }

    pub fn orphan(&self, f: OcclusionFilter) -> bool {
        match f {
            OcclusionFilter::Left => self.left_orphan,
            OcclusionFilter::Right => self.right_orphan,
            OcclusionFilter::All => self.left_orphan || self.right_orphan,
        }
    }
}

/// [`OcclusionData`] of the squares asked for so far, good until the world
/// changes: every point of interest looks at those next to its own, both to
/// its left and to its right, and most again in the next frame.
#[derive(Clone, Debug, Default)]
struct Occluders {
    changes: Option<u64>,
    known: FxHashMap<(i32, i32, i32), OcclusionData>,
}

impl Occluders {
    /// Forgets what another state of the world had.
    fn renew(&mut self, world: &dyn CutawayWorld) {
        let changes = world.changes();
        if changes.is_none() || changes != self.changes || self.known.len() > 4096 {
            self.known.clear();
        }
        self.changes = changes;
    }
}

/// `IsoCell.GetBuildingsInFrontOfCharacter`: the buildings that could
/// hide `square` from the camera, and `occludedByOrphanStructureFlag`.
pub fn buildings_in_front_of_character(world: &dyn CutawayWorld, square: Option<&RenderSquare>, right_of_square: bool) -> (Vec<BuildingId>, bool) {
    in_front_of_character(world, &mut Occluders::default(), square, right_of_square)
}

fn in_front_of_character(world: &dyn CutawayWorld, seen: &mut Occluders, square: Option<&RenderSquare>, right_of_square: bool) -> (Vec<BuildingId>, bool) {
    let mut out = Vec::new();
    let mut orphan = false;
    let Some(sq) = square else { return (out, orphan) };
    let (x, y, z) = (sq.x, sq.y, sq.z);
    let top = world.top().min(world.max_height());
    let mut visit = |x: i32, y: i32, z: i32, right: bool| buildings_in_front_of_square(world, seen, top, (x, y, z), right, &mut out, &mut orphan);
    visit(x, y, z, right_of_square);
    if z < world.max_height() {
        visit(x - 1 + 3, y - 1 + 3, z + 1, right_of_square);
        visit(x - 2 + 3, y - 2 + 3, z + 1, right_of_square);
        if right_of_square {
            visit(x + 3, y - 1 + 3, z + 1, !right_of_square);
            visit(x - 1 + 3, y - 2 + 3, z + 1, !right_of_square);
        } else {
            visit(x - 1 + 3, y + 3, z + 1, !right_of_square);
            visit(x - 2 + 3, y - 1 + 3, z + 1, !right_of_square);
        }
    }
    (out, orphan)
}

/// `GetBuildingsInFrontOfCharacterSquare`.
fn buildings_in_front_of_square(world: &dyn CutawayWorld, seen: &mut Occluders, top: i32, (x, y, z): (i32, i32, i32), right: bool, out: &mut Vec<BuildingId>, orphan: &mut bool) {
    if world.square(x, y, z).is_none() {
        if z < top {
            buildings_in_front_of_square(world, seen, top, (x + 3, y + 3, z + 1), right, out, orphan);
        }
        return;
    }
    let data = seen.known.entry((x, y, z)).or_insert_with(|| OcclusionData::below(world, top, x, y, z));
    let filter = if right { OcclusionFilter::Right } else { OcclusionFilter::Left };
    *orphan |= data.orphan(filter);
    for b in data.buildings(filter) {
        push_unique(out, *b);
    }
}

/// `IsoCell.IsBehindStuff`: whether anything above could hide the square
/// (the old roof-hiding test; `hideFloors`).
pub fn is_behind_stuff(world: &dyn CutawayWorld, sq: &RenderSquare) -> bool {
    if !sq.is_exterior() {
        return true;
    }
    let mut z = 1;
    while z < 64 && sq.z + z < world.max_height() {
        for y in -5..=6 {
            for x in -5..=6 {
                if x < y - 5 || x > y + 5 {
                    continue;
                }
                let Some(sq2) = world.square(sq.x + x + z * 3, sq.y + y + z * 3, sq.z + z) else { continue };
                if sq2.objects.is_empty() {
                    continue;
                }
                if z == 1 && sq2.objects.len() == 1 && sq2.objects[0].sprite.as_ref().is_some_and(|s| s.name.starts_with("lighting_outdoor")) {
                    continue;
                }
                return true;
            }
        }
        z += 1;
    }
    false
}

/// `FBORenderCutaways.CutawayWall`: a run of wall squares along a chunk
/// row (`y1 == y2`, north walls) or column (west walls), `[x1, x2)` /
/// `[y1, y2)`.
#[derive(Clone, Debug, PartialEq)]
pub struct CutawayWall {
    pub x1: i32,
    pub y1: i32,
    pub x2: i32,
    pub y2: i32,
    pub level: i32,
    /// `occludedRoomIds`.
    pub occluded_room_ids: Vec<RoomId>,
    /// `occludedSquaresMaskForSeenRooms`.
    pub occluded_mask: u32,
}

const NORTH_WALL_DXY: [i32; 12] = [-1, -1, -2, -2, -3, -3, 0, -1, -1, -2, -2, -3];
const WEST_WALL_DXY: [i32; 12] = [-1, -1, -2, -2, -3, -3, -1, 0, -2, -1, -3, -2];

impl CutawayWall {
    fn new(x1: i32, y1: i32, level: i32) -> Self {
        CutawayWall { x1, y1, x2: x1, y2: y1, level, occluded_room_ids: Vec::new(), occluded_mask: 0 }
    }

    pub fn is_horizontal(&self) -> bool {
        self.y1 == self.y2
    }

    /// The wall's squares' coordinates.
    fn squares(&self) -> Vec<(i32, i32)> {
        if self.is_horizontal() {
            (self.x1..self.x2).map(|x| (x, self.y1)).collect()
        } else {
            (self.y1..self.y2).map(|y| (self.x1, y)).collect()
        }
    }

    /// The squares behind the wall square at offset `i`.
    fn behind(&self, i: i32) -> impl Iterator<Item = (i32, i32)> + '_ {
        let (dxy, horizontal) = if self.is_horizontal() { (&NORTH_WALL_DXY, true) } else { (&WEST_WALL_DXY, false) };
        (0..dxy.len() - 1).step_by(2).map(move |j| if horizontal { (self.x1 + i + dxy[j], self.y1 + dxy[j + 1]) } else { (self.x1 + dxy[j], self.y1 + i + dxy[j + 1]) })
    }

    fn len(&self) -> i32 {
        if self.is_horizontal() {
            self.x2 - self.x1
        } else {
            self.y2 - self.y1
        }
    }

    /// `calculateOccludedRooms`.
    fn calculate_occluded_rooms(&mut self, world: &dyn CutawayWorld) {
        for i in 0..self.len() {
            let pts: Vec<(i32, i32)> = self.behind(i).collect();
            for (x, y) in pts {
                let Some(sq) = world.square(x, y, self.level) else { continue };
                if let Some(room) = room_or_roof(world, sq, sq.z) {
                    push_unique(&mut self.occluded_room_ids, room);
                }
            }
        }
    }

    /// `calculateOccludedSquaresMask`.
    fn occluded_squares_mask(&self, world: &dyn CutawayWorld, player_z: i32, room: RoomId) -> u32 {
        if !self.occluded_room_ids.contains(&room) {
            return 0;
        }
        let mut mask = 0;
        for i in 0..self.len() {
            for (x, y) in self.behind(i) {
                let Some(sq) = world.square(x, y, player_z) else { continue };
                if sq.objects.is_empty() || !sq.cut.could_see {
                    continue;
                }
                if room_or_roof(world, sq, player_z) != Some(room) {
                    continue;
                }
                mask |= 1 << i;
                break;
            }
        }
        mask
    }

    /// `isPartOfBuilding`.
    fn is_part_of_building(&self, world: &dyn CutawayWorld, id: BuildingId, def: &BuildingDef) -> bool {
        let is = |x: i32, y: i32| world.square(x, y, self.level).is_some_and(|s| s.cut.building == Some(id));
        if self.is_horizontal() {
            if self.y1 < def.y || self.y1 > def.y2 {
                return false;
            }
            (self.x1..self.x2).any(|x| is(x, self.y1) || is(x, self.y1 - 1))
        } else {
            if self.x1 < def.x || self.x1 > def.x2 {
                return false;
            }
            (self.y1..self.y2).any(|y| is(self.x1, y) || is(self.x1 - 1, y))
        }
    }
}

/// `FBORenderCutaways.SlopedSurface`: a run of sloped squares; unlike
/// walls its flags cover `[x1, x2]` / `[y1, y2]` inclusive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlopedSurface {
    pub x1: i32,
    pub y1: i32,
    pub x2: i32,
    pub y2: i32,
}

impl SlopedSurface {
    pub fn is_horizontal(&self) -> bool {
        self.x2 > self.x1
    }
}

/// Runs of squares along a chunk level's rows (`horizontal`) or columns,
/// as `recreateLevel_*` builds them: `(x1, y1, x2, y2)` with the end one
/// past the last square.
fn runs(wx: i32, wy: i32, horizontal: bool, mut pick: impl FnMut(i32, i32) -> bool) -> Vec<(i32, i32, i32, i32)> {
    let mut out = Vec::new();
    for a in 0..8 {
        let mut start: Option<(i32, i32)> = None;
        for b in 0..8 {
            let (lx, ly) = if horizontal { (b, a) } else { (a, b) };
            let (x, y) = (wx * 8 + lx, wy * 8 + ly);
            if pick(x, y) {
                if start.is_none() {
                    start = Some((x, y));
                }
                continue;
            }
            if let Some((x1, y1)) = start.take() {
                out.push((x1, y1, x, y));
            }
        }
        if let Some((x1, y1)) = start {
            let end = if horizontal { (wx * 8 + 8, wy * 8 + a) } else { (wx * 8 + a, wy * 8 + 8) };
            out.push((x1, y1, end.0, end.1));
        }
    }
    out
}

/// The cutaway state of one frame for one player.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CutawayState {
    pub player_x: f32,
    pub player_y: f32,
    /// `fastfloor(camCharacterZ)`.
    pub player_z: i32,
    /// Whether `camCharacterSquare` exists, and its room.
    pub player_square: bool,
    pub player_room: Option<RoomId>,
    pub points_of_interest: Vec<PointOfInterest>,
    /// `getCollapsedBuildings()`.
    pub buildings_to_collapse: Vec<BuildingId>,
    collapse_defs: Vec<(BuildingId, BuildingDef)>,
    /// `IsoCell.occludedByOrphanStructureFlag`.
    pub occluded_by_orphan_structures: bool,
    /// `IsoCell.tempPlayerCutawayRoomIds` (sorted).
    pub cutaway_room_ids: Vec<RoomId>,
    pub peeking: Option<PeekedRoom>,
    /// The north/west wall runs of the player's level.
    pub exterior_walls: Vec<CutawayWall>,
    pub all_walls: Vec<CutawayWall>,
    pub sloped_surfaces: Vec<SlopedSurface>,
    /// What is drawn of each chunk.
    levels: ChunkTable<ChunkCutaways>,
    force_render: HashSet<(i32, i32, i32)>,
    pub occlusion: Option<OccludedGrid>,
    /// Objects hiding the player and fading back in
    /// ([`crate::obscuring::Obscuring::update`]); set by the caller.
    pub obscuring: crate::obscuring::Obscuring,
}

/// One chunk level's part of [`CutawayState`]; the squares are bits
/// `lx + ly * 8`.
#[derive(Clone, Debug, Default, PartialEq)]
struct LevelCutaways {
    /// `squareFlags & CLDSF_SHOULD_RENDER`.
    render: u64,
    /// The rendered squares not occluded.
    visible: u64,
    /// The squares of `isForceRenderSquare`.
    forced: u64,
    /// `playerCutawayFlags`; `None` for all 0.
    flags: Option<Box<[u8; 64]>>,
    /// Something in it is drawn as the player's level and the buildings
    /// collapsed around it say ([`LevelFacts::follows_player`]).
    follows_player: bool,
    /// For [`Drawn`]: there is a texture of it.
    drawn: bool,
}

/// A chunk's levels, from `min` up.
#[derive(Clone, Debug, PartialEq)]
struct ChunkCutaways {
    min: i32,
    levels: Vec<LevelCutaways>,
}

impl ChunkCutaways {
    fn level(&self, z: i32) -> Option<&LevelCutaways> {
        self.levels.get(usize::try_from(z - self.min).ok()?)
    }

    /// Level `z`, added if it is not there.
    fn level_mut(&mut self, z: i32) -> &mut LevelCutaways {
        if self.levels.is_empty() {
            self.min = z;
        }
        if z < self.min {
            self.levels.splice(0..0, (z..self.min).map(|_| LevelCutaways::default()));
            self.min = z;
        }
        let l = (z - self.min) as usize;
        if l >= self.levels.len() {
            self.levels.resize_with(l + 1, LevelCutaways::default);
        }
        &mut self.levels[l]
    }
}

/// The chunk of square `(x, y)` and its bit.
fn key(x: i32, y: i32) -> ((i32, i32), usize) {
    ((x >> 3, y >> 3), ((x & 7) + (y & 7) * 8) as usize)
}

/// The bits set in a chunk level's squares.
fn bits(mut mask: u64) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        let i = mask.trailing_zeros() as usize;
        (mask != 0).then(|| {
            mask &= mask - 1;
            i
        })
    })
}

impl CutawayState {
    /// `ChunkLevelData.shouldRenderSquare`: false for squares outside the
    /// on-screen chunks.
    pub fn should_render_square(&self, x: i32, y: i32, z: i32) -> bool {
        let (c, i) = key(x, y);
        self.levels.get(&c).and_then(|c| c.level(z)).is_some_and(|l| l.render & (1 << i) != 0)
    }

    /// `FBORenderOcclusion.isOccluded`.
    pub fn is_occluded(&self, x: i32, y: i32, z: i32) -> bool {
        self.occlusion.as_ref().is_some_and(|g| g.is_occluded(x, y, z))
    }

    /// Rendered and not occluded: the test `renderOneLevel` applies before
    /// classifying a square's objects.
    pub fn is_visible(&self, x: i32, y: i32, z: i32) -> bool {
        let (c, i) = key(x, y);
        self.levels.get(&c).and_then(|c| c.level(z)).is_some_and(|l| l.visible & (1 << i) != 0)
    }

    /// `getPlayerCutawayFlag(playerIndex, ...)`: [`CUTAWAY_N`] |
    /// [`CUTAWAY_W`].
    pub fn cutaway_flags(&self, x: i32, y: i32, z: i32) -> u8 {
        let (c, i) = key(x, y);
        self.levels.get(&c).and_then(|c| c.level(z)).and_then(|l| l.flags.as_ref()).map_or(0, |f| f[i])
    }

    fn add_flag(&mut self, x: i32, y: i32, z: i32, flag: u8) {
        let (c, i) = key(x, y);
        let c = self.levels.or_insert_with(c, || ChunkCutaways { min: z, levels: Vec::new() });
        c.level_mut(z).flags.get_or_insert_with(|| Box::new([0; 64]))[i] |= flag;
    }

    /// `isForceRenderSquare`: a square of a collapsed building above the
    /// player drawn only for its multi-level objects that reach down to
    /// the player's level.
    pub fn is_force_render_square(&self, x: i32, y: i32, z: i32) -> bool {
        self.force_render.contains(&(x, y, z))
    }

    /// `isBuildingCollapsed`.
    pub fn is_building_collapsed(&self, b: BuildingId) -> bool {
        self.buildings_to_collapse.contains(&b)
    }

    /// `FBORenderCutaways.CanBuildingSquareOccludePlayer`: the square lies
    /// within (or one square around) a collapsed building.
    pub fn can_building_square_occlude_player(&self, x: i32, y: i32) -> bool {
        self.collapse_defs.iter().any(|(_, d)| d.expanded_contains(x, y))
    }

    /// `shouldHideElevatedFloor`: raised floors of a collapsed building on
    /// the player's level.
    pub fn should_hide_elevated_floor(&self, sq: &RenderSquare, obj: &RenderObject) -> bool {
        let Some(s) = obj.sprite.as_ref() else { return false };
        if !s.flags.floor_height_one_third && !s.flags.floor_height_two_thirds {
            return false;
        }
        sq.z == self.player_z && sq.cut.associated_building.is_some_and(|b| self.is_building_collapsed(b))
    }
}

/// `FBORenderCutaways` for one player.
#[derive(Clone, Debug)]
pub struct Cutaways {
    /// `FBORenderOcclusion.enabled`.
    pub occlusion_enabled: bool,
    /// What the frames share, for the chunks of the last one.
    facts: ChunkTable<Rc<ChunkFacts>>,
    occluders: Occluders,
}

impl Default for Cutaways {
    fn default() -> Self {
        Cutaways { occlusion_enabled: true, facts: ChunkTable::default(), occluders: Occluders::default() }
    }
}

impl Cutaways {
    pub fn new() -> Self {
        Self::default()
    }

    /// One frame's cutaway state, in `renderTilesInternal`'s order: points
    /// of interest and collapsed buildings (`recalculateGridStacks`), the
    /// player's cutaway rooms, the rendered squares, exterior walls and
    /// sloped surfaces, occluded rooms and the cutaway visitor, then
    /// occlusion.
    pub fn update(&mut self, world: &dyn CutawayWorld, player: &CutawayPlayer) -> CutawayState {
        let pz = fastfloor(player.z);
        let psq = world.square(fastfloor(player.x), fastfloor(player.y), pz);
        let mut st = CutawayState {
            player_x: player.x,
            player_y: player.y,
            player_z: pz,
            player_square: psq.is_some(),
            player_room: psq.and_then(|s| s.cut.room),
            peeking: player.peeking,
            ..Default::default()
        };
        st.points_of_interest = points_of_interest(world, player, psq);
        calculate_buildings_to_collapse(world, &mut self.occluders, &mut st);
        st.cutaway_room_ids = cutaway_rooms_for_player(world, player, psq);
        let chunks = self.chunk_facts(world);
        for &((wx, wy), ref facts) in &chunks {
            let levels = facts.levels.iter().enumerate().map(|(i, f)| {
                let (render, forced) = f.rendered(&mut st, (wx, wy, facts.min + i as i32));
                LevelCutaways { render, forced, follows_player: f.follows_player, ..Default::default() }
            });
            let levels = levels.collect();
            st.levels.insert((wx, wy), ChunkCutaways { min: facts.min, levels });
        }
        // Walls and sloped surfaces of the player's level.
        for &((wx, wy), ref facts) in &chunks {
            let Some(level) = facts.level(pz) else { continue };
            let w = level.walls(world, wx, wy, pz);
            st.exterior_walls.extend_from_slice(&w.exterior);
            st.all_walls.extend_from_slice(&w.all);
            st.sloped_surfaces.extend_from_slice(&w.sloped);
        }
        // checkExteriorWalls: fences and other walls outside buildings.
        let seen = poi_seen(world, &st, player);
        let fences: Vec<CutawayWall> = st.exterior_walls.iter().filter(|w| should_cutaway_fence(&seen, w)).cloned().collect();
        for w in &fences {
            let flag = if w.is_horizontal() { CUTAWAY_N } else { CUTAWAY_W };
            for (x, y) in w.squares() {
                if world.square(x, y, w.level).is_some() {
                    st.add_flag(x, y, w.level, flag);
                }
            }
        }
        // checkSlopedSurfaces.
        let slopes: Vec<SlopedSurface> = st.sloped_surfaces.iter().copied().filter(|s| sloped_should_cutaway(&seen, psq, s)).collect();
        for s in slopes {
            if s.is_horizontal() {
                for x in s.x1..=s.x2 {
                    if world.square(x, s.y1, pz).is_some() {
                        st.add_flag(x, s.y1, pz, CUTAWAY_N);
                    }
                }
            } else {
                for y in s.y1..=s.y2 {
                    if world.square(s.x1, y, pz).is_some() {
                        st.add_flag(s.x1, y, pz, CUTAWAY_W);
                    }
                }
            }
        }
        // checkOccludedRooms.
        let rooms = st.cutaway_room_ids.clone();
        for w in &mut st.all_walls {
            if rooms.iter().any(|r| w.occluded_room_ids.contains(r)) {
                w.occluded_mask = rooms.iter().fold(0, |m, r| m | w.occluded_squares_mask(world, pz, *r));
            }
        }
        // doCutawayVisitSquares.
        for (x, y, flags) in cutaway_visit(world, &st) {
            st.add_flag(x, y, pz, flags);
        }
        // FBORenderCell.calculateOccludingSquares.
        if let (true, Some(bounds)) = (self.occlusion_enabled, player.occlusion_bounds) {
            let mut grid = OccludedGrid::new(bounds);
            for &((wx, wy), ref facts) in &chunks {
                for (i, f) in facts.levels.iter().enumerate() {
                    let z = facts.min + i as i32;
                    let render = st.levels[&(wx, wy)].levels[i].render;
                    for i in bits(render & f.occluders) {
                        grid.add_occluder(wx * 8 + (i as i32 & 7), wy * 8 + (i as i32 >> 3), z);
                    }
                }
            }
            st.occlusion = Some(grid);
        }
        let covers = st.occlusion.as_ref().map(OccludedGrid::covers);
        for (&(wx, wy), c) in st.levels.iter_mut() {
            for (i, l) in c.levels.iter_mut().enumerate() {
                let z = c.min + i as i32;
                l.visible = l.render;
                let Some(covers) = &covers else { continue };
                for i in bits(l.render) {
                    if covers.hide(wx * 8 + (i as i32 & 7), wy * 8 + (i as i32 >> 3), z) {
                        l.visible &= !(1 << i);
                    }
                }
            }
        }
        st
    }

    /// The facts of the on-screen chunks, in their order: last frame's
    /// where neither the chunk nor one around it changed.
    fn chunk_facts(&mut self, world: &dyn CutawayWorld) -> Vec<((i32, i32), Rc<ChunkFacts>)> {
        let mut last = std::mem::take(&mut self.facts);
        let mut orphans = OrphanCache::default();
        let mut out = Vec::new();
        for (wx, wy) in world.on_screen_chunks() {
            let Some(levels) = world.chunk_levels(wx, wy) else { continue };
            let around = revisions_around(world, wx, wy);
            let facts = last
                .remove(&(wx, wy))
                .filter(|f| around.is_some() && f.around == around)
                .unwrap_or_else(|| Rc::new(ChunkFacts::new(world, &mut orphans, (wx, wy), levels, around)));
            self.facts.insert((wx, wy), facts.clone());
            out.push(((wx, wy), facts));
        }
        out
    }
}

/// The revisions of the chunk and the eight around it: nothing read of
/// further squares goes into [`ChunkFacts`].
fn revisions_around(world: &dyn CutawayWorld, wx: i32, wy: i32) -> Option<[u64; 9]> {
    let mut out = [0; 9];
    for (i, o) in (0..).zip(&mut out) {
        *o = world.revision(wx + i % 3 - 1, wy + i / 3 - 1)?;
    }
    Some(out)
}

/// What a frame's state takes from a chunk's squares whoever looks at
/// them, from level `min` up.
#[derive(Clone, Debug)]
struct ChunkFacts {
    around: Option<[u64; 9]>,
    min: i32,
    levels: Vec<LevelFacts>,
}

/// One level's [`ChunkFacts`]; the squares are bits `lx + ly * 8`.
#[derive(Clone, Debug, Default)]
struct LevelFacts {
    squares: u64,
    /// The squares of each associated building.
    buildings: Vec<(BuildingId, u64)>,
    /// The squares with a multi-level object, and the object's position in
    /// its sprite grid (`getSpriteGridPosZ`).
    multi_level: Vec<(usize, i32)>,
    /// `hasFloorAtTopOfStairs`.
    stairs_top: u64,
    /// `OrphanStructures`: the orphan squares and those next to one, when
    /// the level has an orphan square.
    near_orphan: u64,
    /// The squares nothing shows through, or with nothing below.
    occluders: u64,
    /// It has a raised floor or a roof, that a collapsed building on the
    /// player's level hides (`shouldHideElevatedFloor`,
    /// `CanBuildingSquareOccludePlayer`).
    follows_player: bool,
    walls: std::cell::OnceCell<LevelWalls>,
}

/// `ChunkLevelData`'s wall and slope runs.
#[derive(Clone, Debug)]
struct LevelWalls {
    exterior: Vec<CutawayWall>,
    all: Vec<CutawayWall>,
    sloped: Vec<SlopedSurface>,
}

impl ChunkFacts {
    fn new(world: &dyn CutawayWorld, orphans: &mut OrphanCache, (wx, wy): (i32, i32), (min, max): (i32, i32), around: Option<[u64; 9]>) -> Self {
        let levels = (min..=max).map(|z| LevelFacts::new(world, orphans, (wx, wy, z), z == min)).collect();
        ChunkFacts { around, min, levels }
    }

    fn level(&self, z: i32) -> Option<&LevelFacts> {
        self.levels.get(usize::try_from(z - self.min).ok()?)
    }
}

impl LevelFacts {
    fn new(world: &dyn CutawayWorld, orphans: &mut OrphanCache, (wx, wy, z): (i32, i32, i32), lowest: bool) -> Self {
        let mut f = LevelFacts::default();
        // OrphanStructures.shouldCutaway never checks the levels below 1.
        let has_orphans = z >= 1 && orphans.level(world, wx, wy, z) != 0;
        for i in 0..64 {
            let (x, y) = (wx * 8 + (i & 7), wy * 8 + (i >> 3));
            let Some(sq) = world.square(x, y, z) else { continue };
            let bit = 1u64 << i;
            f.squares |= bit;
            if let Some(b) = sq.cut.associated_building {
                match f.buildings.iter_mut().find(|(id, _)| *id == b) {
                    Some((_, m)) => *m |= bit,
                    None => f.buildings.push((b, bit)),
                }
            }
            if let Some(o) = first_multi_level_object(sq) {
                f.multi_level.push((i as usize, o.sprite.as_ref().map_or(0, |s| s.grid_pos_z)));
            }
            if has_floor_at_top_of_stairs(world, sq) {
                f.stairs_top |= bit;
            }
            if has_orphans && (orphans.is_orphan(world, Some(sq)) || Dir8::ALL.iter().any(|&d| orphans.is_orphan(world, adjacent(world, sq, d)))) {
                f.near_orphan |= bit;
            }
            if sq.cut.vision_blocked_below || lowest || world.square(x, y, z - 1).is_none() {
                f.occluders |= bit;
            }
            f.follows_player |= sq.objects.iter().any(|o| {
                matches!(o.tile_type(), TileType::WestRoofB | TileType::WestRoofM | TileType::WestRoofT)
                    || o.sprite.as_ref().is_some_and(|s| s.flags.floor_height_one_third || s.flags.floor_height_two_thirds)
            });
        }
        f
    }

    /// `shouldRenderBuildingSquare` for every square of the level, `(wx,
    /// wy, z)`, and `isForceRenderSquare`.
    fn rendered(&self, st: &mut CutawayState, (wx, wy, z): (i32, i32, i32)) -> (u64, u64) {
        let pz = st.player_z;
        if z <= pz {
            return (self.squares, 0);
        }
        let collapsed = self.buildings.iter().filter(|(b, _)| st.is_building_collapsed(*b)).fold(0, |m, (_, b)| m | b);
        let mut forced = 0;
        for &(i, pos_z) in &self.multi_level {
            if collapsed & (1 << i) != 0 && z - pos_z <= pz {
                forced |= 1 << i;
                st.force_render.insert((wx * 8 + (i as i32 & 7), wy * 8 + (i as i32 >> 3), z));
            }
        }
        if pz < 0 {
            return (forced, forced);
        }
        let mut shown = self.squares & !collapsed;
        if st.occluded_by_orphan_structures {
            let stairs = if z == pz + 1 { self.stairs_top } else { 0 };
            shown &= !self.near_orphan | stairs;
        }
        (forced | shown, forced)
    }

    fn walls(&self, world: &dyn CutawayWorld, wx: i32, wy: i32, z: i32) -> &LevelWalls {
        self.walls.get_or_init(|| LevelWalls {
            exterior: exterior_walls(world, wx, wy, z),
            all: all_walls(world, wx, wy, z),
            sloped: sloped_surfaces(world, wx, wy, z),
        })
    }
}

/// `CalculatePointsOfInterest`.
fn points_of_interest(world: &dyn CutawayWorld, player: &CutawayPlayer, psq: Option<&RenderSquare>) -> Vec<PointOfInterest> {
    let poi = |x: f32, y: f32, z: f32, mouse_pointer: bool| PointOfInterest { x: fastfloor(x), y: fastfloor(y), z: fastfloor(z), mouse_pointer };
    let mut out = vec![poi(player.x, player.y, player.z, false)];
    if let Some([mx, my]) = player.mouse_poi {
        out.push(poi(mx, my, player.z, true));
    }
    let Some(psq) = psq else { return out };
    let (left, right) = squares_around_player(world, player, psq.z);
    for sq in left.into_iter().chain(right) {
        if !sq.cut.could_see || (sq.cut.building.is_some() && sq.cut.building != psq.cut.building) {
            continue;
        }
        out.push(poi(sq.x as f32, sq.y as f32, sq.z as f32, false));
    }
    out
}

/// `IsoCell.GetSquaresAroundPlayerSquare`: the squares in a band in front
/// of the player, split into those left and right of the player's screen
/// column.
fn squares_around_player<'w>(world: &'w dyn CutawayWorld, player: &CutawayPlayer, z: i32) -> (Vec<&'w RenderSquare>, Vec<&'w RenderSquare>) {
    let start_x = fastfloor(player.x - 4.0);
    let start_y = fastfloor(player.y - 4.0);
    let (px, py) = (fastfloor(player.x), fastfloor(player.y));
    let mut left = Vec::new();
    let mut right = Vec::new();
    for y in start_y..start_y + 10 {
        for x in start_x..start_x + 10 {
            if (x < px && y < py) || (x == px && y == py) {
                continue;
            }
            let dx = x as f32 - player.x;
            let dy = y as f32 - player.y;
            if !((dy as f64) < dx as f64 + 4.5 && (dy as f64) > dx as f64 - 4.5) {
                continue;
            }
            let Some(sq) = world.square(x, y, z) else { continue };
            if dy >= dx {
                left.push(sq);
            }
            if dy <= dx {
                right.push(sq);
            }
        }
    }
    (left, right)
}

/// `CalculateBuildingsToCollapse`.
fn calculate_buildings_to_collapse(world: &dyn CutawayWorld, seen: &mut Occluders, st: &mut CutawayState) {
    seen.renew(world);
    let mut out = Vec::new();
    let mut orphan = false;
    for poi in st.points_of_interest.iter().filter(|p| !p.mouse_pointer) {
        let sq = world.square(poi.x, poi.y, poi.z);
        let (mut b, o) = in_front_of_character(world, seen, sq, false);
        orphan |= o;
        if b.is_empty() {
            let (b2, o2) = in_front_of_character(world, seen, sq, true);
            b = b2;
            orphan |= o2;
        }
        for id in b {
            push_unique(&mut out, id);
        }
    }
    if let Some(p) = st.peeking {
        push_unique(&mut out, p.building);
    }
    st.occluded_by_orphan_structures = orphan;
    st.collapse_defs = out.iter().filter_map(|&id| world.building(id).map(|d| (id, d))).collect();
    st.buildings_to_collapse = out;
}

/// `IsoCell.SetCutawayRoomsForPlayer`: the rooms around the player (within
/// 1.5 squares, visible, ahead of the player) whose walls get cut away.
fn cutaway_rooms_for_player(world: &dyn CutawayWorld, player: &CutawayPlayer, psq: Option<&RenderSquare>) -> Vec<RoomId> {
    let mut out = Vec::new();
    let Some(psq) = psq else { return out };
    let Some(_) = room_or_roof(world, psq, psq.z) else {
        if let Some(p) = player.peeking {
            out.push(p.room);
        }
        return out;
    };
    let range = 1.5f32;
    let (min_x, min_y) = ((player.x - range) as i32, (player.y - range) as i32);
    let (max_x, max_y) = ((player.x + range) as i32, (player.y + range) as i32);
    for x in min_x..=max_x {
        for y in min_y..=max_y {
            let Some(sq) = world.square(x, y, psq.z) else { continue };
            let is_player = sq.x == psq.x && sq.y == psq.y;
            let Some(room) = room_or_roof(world, sq, sq.z) else { continue };
            if (!sq.cut.can_see && !is_player) || out.contains(&room) {
                continue;
            }
            let v = [sq.x as f32 + 0.5 - player.x, sq.y as f32 + 0.5 - player.y];
            if !is_player && player.forward[0] * v[0] + player.forward[1] * v[1] <= 0.0 {
                continue;
            }
            out.push(room);
        }
    }
    out.sort();
    out
}

/// Per chunk level `OrphanStructures.isOrphanStructureSquare` bits.
#[derive(Default)]
struct OrphanCache {
    levels: HashMap<(i32, i32, i32), u64>,
}

impl OrphanCache {
    /// `OrphanStructures.calculate` for a chunk level.
    fn level(&mut self, world: &dyn CutawayWorld, wx: i32, wy: i32, z: i32) -> u64 {
        if let Some(m) = self.levels.get(&(wx, wy, z)) {
            return *m;
        }
        let mut m = 0u64;
        if world.chunk_levels(wx, wy).is_some_and(|(lo, hi)| z >= lo && z <= hi) {
            for i in 0..64 {
                if let Some(sq) = world.square(wx * 8 + (i % 8), wy * 8 + (i / 8), z) {
                    if is_orphan_structure_square_calc(world, sq) {
                        m |= 1 << i;
                    }
                }
            }
        }
        self.levels.insert((wx, wy, z), m);
        m
    }

    /// `isOrphanStructureSquare`.
    fn is_orphan(&mut self, world: &dyn CutawayWorld, sq: Option<&RenderSquare>) -> bool {
        let Some(sq) = sq else { return false };
        let ((wx, wy), i) = key(sq.x, sq.y);
        self.level(world, wx, wy, sq.z) & (1 << i) != 0
    }
}

/// `isPlayerBuiltSquare`.
fn is_player_built_square(sq: &RenderSquare) -> bool {
    sq.cut.player_built_floor || sq.cut.has_stairs || sq.cut.stair_pillar
}

/// `calculateOrphanStructureSquare`: a player-built structure above ground
/// that belongs to no building.
fn is_orphan_structure_square_calc(world: &dyn CutawayWorld, sq: &RenderSquare) -> bool {
    let mut building = sq.cut.building;
    if building.is_none() {
        building = sq.cut.roof_hide_building;
        if building.is_some_and(|b| world.building(b).is_some_and(|d| d.entirely_empty_outside)) {
            return true;
        }
    }
    let mut drop_z = sq.z - 1;
    while drop_z >= 0 && building.is_none() {
        if let Some(d) = world.square(sq.x, sq.y, drop_z) {
            building = d.cut.building;
            if building.is_none() {
                building = d.cut.roof_hide_building;
            }
        }
        drop_z -= 1;
    }
    if building.is_some() || sq.cut.associated_building.is_some() {
        return false;
    }
    if is_player_built_square(sq) {
        return true;
    }
    let neighbour = |d: Dir8| adjacent(world, sq, d).filter(|n| n.cut.building.is_none()).is_some_and(|n| is_player_built_square(n) || has_stairs_below(world, n));
    if neighbour(Dir8::N) || neighbour(Dir8::W) {
        return true;
    }
    has(sq, |f| f.wall_se) && neighbour(Dir8::NW)
}

/// `ChunkLevelsData.hasRoomBelow`.
fn has_room_below(world: &dyn CutawayWorld, sq: &RenderSquare) -> bool {
    if sq.z == 0 {
        return false;
    }
    let (wx, wy) = chunk_of(sq.x, sq.y);
    let Some((lo, _)) = world.chunk_levels(wx, wy) else { return false };
    (lo..sq.z).rev().any(|z| world.square(sq.x, sq.y, z).is_some_and(|s| s.cut.building.is_some() || s.cut.roof_hide_building.is_some()))
}

/// `ChunkLevelsData.isAdjacentToRoom`.
fn is_adjacent_to_room(world: &dyn CutawayWorld, sq: &RenderSquare, d: Dir8) -> bool {
    if let Some(adj) = adjacent(world, sq, d) {
        if adj.cut.building.is_some() || adj.cut.roof_hide_building.is_some() || has_room_below(world, adj) {
            return true;
        }
    }
    sq.cut.room.is_some() || sq.cut.roof_hide_building.is_some() || has_room_below(world, sq)
}

/// `recreateLevel_ExteriorWalls`: wall runs that are not part of any
/// building (fences, walls of yards).
pub fn exterior_walls(world: &dyn CutawayWorld, wx: i32, wy: i32, level: i32) -> Vec<CutawayWall> {
    let mut out = Vec::new();
    for north in [true, false] {
        let pick = |x: i32, y: i32| {
            world.square(x, y, level).is_some_and(|sq| {
                get_wall(sq, north).is_some()
                    && if north { has(sq, |f| f.wall_n || f.wall_nw || f.door_wall_n || f.window_n) } else { has(sq, |f| f.wall_w || f.wall_nw || f.door_wall_w || f.window_w) }
                    && !is_adjacent_to_room(world, sq, if north { Dir8::N } else { Dir8::W })
            })
        };
        for (x1, y1, x2, y2) in runs(wx, wy, north, pick) {
            out.push(CutawayWall { x2, y2, ..CutawayWall::new(x1, y1, level) });
        }
    }
    out
}

/// `recreateLevel_AllWalls`: every wall run, with the rooms behind it.
pub fn all_walls(world: &dyn CutawayWorld, wx: i32, wy: i32, level: i32) -> Vec<CutawayWall> {
    let mut out = Vec::new();
    for north in [true, false] {
        let pick = |x: i32, y: i32| {
            let Some(sq) = world.square(x, y, level) else { return false };
            let window = has(sq, |f| if north { f.window_n } else { f.window_w });
            let wall_like = (get_wall(sq, north).is_some() || window)
                && if north { has(sq, |f| f.wall_n || f.wall_nw || f.door_wall_n || f.window_n) } else { has(sq, |f| f.wall_w || f.wall_nw || f.door_wall_w || f.window_w) };
            wall_like || get_garage_door(sq, north).is_some()
        };
        for (x1, y1, x2, y2) in runs(wx, wy, north, pick) {
            let mut w = CutawayWall { x2, y2, ..CutawayWall::new(x1, y1, level) };
            w.calculate_occluded_rooms(world);
            out.push(w);
        }
    }
    out
}

/// `recreateLevel_SlopedSurfaces`.
pub fn sloped_surfaces(world: &dyn CutawayWorld, wx: i32, wy: i32, level: i32) -> Vec<SlopedSurface> {
    let mut out = Vec::new();
    for horizontal in [true, false] {
        let pick = |x: i32, y: i32| {
            world.square(x, y, level).and_then(|s| s.cut.sloped).is_some_and(|d| if horizontal { matches!(d, SlopeDir::W | SlopeDir::E) } else { matches!(d, SlopeDir::N | SlopeDir::S) })
        };
        for (x1, y1, x2, y2) in runs(wx, wy, horizontal, pick) {
            out.push(SlopedSurface { x1, y1, x2, y2 });
        }
    }
    out
}

/// A point of interest whose square is seen, and how far from it
/// `shouldCutawayFence` and `SlopedSurface.shouldCutaway` look: 6 squares
/// for the first (two when aiming), 3 for the rest.
struct SeenPoint {
    x: i32,
    y: i32,
    range: i32,
}

fn poi_seen(world: &dyn CutawayWorld, st: &CutawayState, player: &CutawayPlayer) -> Vec<SeenPoint> {
    let far = if player.aiming { 2 } else { 1 };
    let points = st.points_of_interest.iter().enumerate();
    points
        .filter(|(_, p)| world.square(p.x, p.y, p.z).is_some_and(|sq| sq.cut.can_see))
        .map(|(i, p)| SeenPoint { x: p.x, y: p.y, range: if i >= far { 3 } else { 6 } })
        .collect()
}

/// How far along a fence from who looks over it the fence is still cut: what
/// is further does not hide them.
const ALONG_A_FENCE: i32 = 5;

/// `CutawayWall.shouldCutawayFence`, for the stretch of the fence nearby
/// (the original cuts all of it, up to the edge of the screen).
fn should_cutaway_fence(seen: &[SeenPoint], w: &CutawayWall) -> bool {
    let near = |at: i32, from: i32, to: i32| at >= from - ALONG_A_FENCE && at < to + ALONG_A_FENCE;
    seen.iter().any(|p| {
        if w.is_horizontal() {
            p.y < w.y1 && p.y >= w.y1 - p.range && near(p.x, w.x1, w.x2)
        } else {
            p.x < w.x1 && p.x >= w.x1 - p.range && near(p.y, w.y1, w.y2)
        }
    })
}

/// `SlopedSurface.shouldCutaway`.
fn sloped_should_cutaway(seen: &[SeenPoint], psq: Option<&RenderSquare>, s: &SlopedSurface) -> bool {
    if psq.is_some_and(|ps| ps.cut.sloped.is_some()) {
        return false;
    }
    seen.iter().any(|p| {
        if s.is_horizontal() {
            p.y < s.y1 && p.y >= s.y1 - p.range
        } else {
            p.x < s.x1 && p.x >= s.x1 - p.range && p.y >= s.y1 && p.y < s.y2
        }
    })
}

/// `doCutawayVisitSquares` / `cutawayVisit`: the wall squares of the
/// player's level to cut, `(x, y, flags)`.
///
/// The original visits every wall from each point of interest, but a square
/// only once: the first point on the player's level does it all.
fn cutaway_visit(world: &dyn CutawayWorld, st: &CutawayState) -> Vec<(i32, i32, u8)> {
    let pz = st.player_z;
    let mut out = Vec::new();
    if !st.points_of_interest.iter().any(|p| p.z == pz && world.square(p.x, p.y, p.z).is_some()) {
        return out;
    }
    for w in &st.all_walls {
        // `IsCollapsibleBuildingSquare`: the collapsed buildings the wall
        // is part of.
        let part_of: Vec<BuildingDef> = if st.cutaway_room_ids.is_empty() {
            st.collapse_defs.iter().filter(|(id, def)| w.is_part_of_building(world, *id, def)).map(|(_, def)| *def).collect()
        } else {
            Vec::new()
        };
        for (x, y) in w.squares() {
            let Some(test) = world.square(x, y, pz) else { continue };
            if !st.should_render_square(x, y, w.level) || test.objects.is_empty() || !is_cutaway_square(st, w, test, &part_of) {
                continue;
            }
            let flag = if w.is_horizontal() { CUTAWAY_N } else { CUTAWAY_W };
            out.push((x, y, if has(test, |f| f.wall_se) { CUTAWAY_N | CUTAWAY_W } else { flag }));
        }
    }
    // Exterior walls not out of range are added as visited results
    // (setVisitedSquares); checkExteriorWalls already set their flags.
    out
}

/// `IsCutawaySquare`.
fn is_cutaway_square(st: &CutawayState, w: &CutawayWall, sq: &RenderSquare, part_of: &[BuildingDef]) -> bool {
    if st.cutaway_room_ids.is_empty() {
        return is_collapsible_building_square(st, sq, part_of);
    }
    if is_cutaway_due_to_peeking(st, w, sq) {
        return true;
    }
    for room in &st.cutaway_room_ids {
        if !w.occluded_room_ids.contains(room) {
            continue;
        }
        let bit = if w.is_horizontal() { sq.x - w.x1 } else { sq.y - w.y1 };
        return w.occluded_mask & (1 << bit) != 0;
    }
    false
}

/// `isCutawayDueToPeeking`: the wall squares in front of a player peeking
/// in from outside, or the whole garage door they stand at.
fn is_cutaway_due_to_peeking(st: &CutawayState, w: &CutawayWall, sq: &RenderSquare) -> bool {
    if st.peeking.is_none() {
        return false;
    }
    let (px, py) = (fastfloor(st.player_x), fastfloor(st.player_y));
    let garage = has(sq, |f| f.garage_door);
    if w.is_horizontal() {
        if py == w.y1 - 1 || py == w.y1 {
            if garage {
                if let Some(g) = get_garage_door(sq, true) {
                    return sq.x >= g.first && sq.x <= g.last;
                }
            }
            if sq.x >= px && sq.x <= px + 1 {
                return true;
            }
        }
    } else if px == w.x1 - 1 || px == w.x1 {
        if garage {
            if let Some(g) = get_garage_door(sq, false) {
                return sq.y >= g.first && sq.y <= g.last;
            }
        }
        if sq.y >= py && sq.y <= py + 1 {
            return true;
        }
    }
    false
}

/// `IsCollapsibleBuildingSquare`, of a wall of the buildings `part_of`.
fn is_collapsible_building_square(st: &CutawayState, sq: &RenderSquare, part_of: &[BuildingDef]) -> bool {
    st.player_square && part_of.iter().any(|def| def.expanded_contains(sq.x, sq.y)) && !has(sq, |f| f.force_render)
}

/// Square-level `cutN`/`cutW` (`square.has(IsoFlagType.cutN/cutW)`).
pub fn square_cut(sq: &RenderSquare) -> (bool, bool) {
    (has_cut_n(sq), has_cut_w(sq))
}

#[cfg(test)]
mod tests;
