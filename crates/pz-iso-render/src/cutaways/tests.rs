//! The frame's state against the one recomputed square by square, over
//! worlds of random rooms, roofs, walls, stairs and player-built floors.

use super::*;
use crate::world::{ObjectKind, SpriteInfo};

/// [`Cutaways::update`] with nothing kept and nothing shared.
#[derive(Default)]
struct Naive {
    render: HashMap<(i32, i32, i32), u64>,
    visible: HashMap<(i32, i32, i32), u64>,
    flags: HashMap<(i32, i32, i32), [u8; 64]>,
    force_render: HashSet<(i32, i32, i32)>,
}

fn key(x: i32, y: i32, z: i32) -> ((i32, i32, i32), usize) {
    let (wx, wy) = chunk_of(x, y);
    ((wx, wy, z), ((x - wx * 8) + (y - wy * 8) * 8) as usize)
}

impl Naive {
    fn rendered(&self, x: i32, y: i32, z: i32) -> bool {
        let (k, i) = key(x, y, z);
        self.render.get(&k).is_some_and(|m| m & (1 << i) != 0)
    }

    fn add_flag(&mut self, x: i32, y: i32, z: i32, flag: u8) {
        let (k, i) = key(x, y, z);
        self.flags.entry(k).or_insert([0; 64])[i] |= flag;
    }
}

fn from_scratch(world: &dyn CutawayWorld, player: &CutawayPlayer) -> Naive {
    let mut naive = Naive::default();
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
    calculate_buildings_to_collapse(world, &mut Occluders::default(), &mut st);
    st.cutaway_room_ids = cutaway_rooms_for_player(world, player, psq);
    let chunks = world.on_screen_chunks();
    let mut orphans = OrphanCache::default();
    for &(wx, wy) in &chunks {
        let Some((lo, hi)) = world.chunk_levels(wx, wy) else { continue };
        for z in lo..=hi {
            let mut mask = 0u64;
            for i in 0..64 {
                let Some(sq) = world.square(wx * 8 + (i % 8), wy * 8 + (i / 8), z) else { continue };
                if should_render_building_square(world, &st, &mut naive.force_render, &mut orphans, sq) {
                    mask |= 1 << i;
                }
            }
            naive.render.insert((wx, wy, z), mask);
        }
    }
    // Walls and sloped surfaces of the player's level.
    for &(wx, wy) in &chunks {
        let Some((lo, hi)) = world.chunk_levels(wx, wy) else { continue };
        if pz < lo || pz > hi {
            continue;
        }
        st.exterior_walls.extend(exterior_walls(world, wx, wy, pz));
        st.all_walls.extend(all_walls(world, wx, wy, pz));
        st.sloped_surfaces.extend(sloped_surfaces(world, wx, wy, pz));
    }
    // checkExteriorWalls: fences and other walls outside buildings.
    let fences: Vec<CutawayWall> = st.exterior_walls.iter().filter(|w| should_cutaway_fence(world, &st, player, w)).cloned().collect();
    for w in &fences {
        let flag = if w.is_horizontal() { CUTAWAY_N } else { CUTAWAY_W };
        for (x, y) in w.squares() {
            if world.square(x, y, w.level).is_some() {
                naive.add_flag(x, y, w.level, flag);
            }
        }
    }
    // checkSlopedSurfaces.
    let slopes: Vec<SlopedSurface> = st.sloped_surfaces.iter().copied().filter(|s| sloped_should_cutaway(world, &st, player, psq, s)).collect();
    for s in slopes {
        if s.is_horizontal() {
            for x in s.x1..=s.x2 {
                if world.square(x, s.y1, pz).is_some() {
                    naive.add_flag(x, s.y1, pz, CUTAWAY_N);
                }
            }
        } else {
            for y in s.y1..=s.y2 {
                if world.square(s.x1, y, pz).is_some() {
                    naive.add_flag(s.x1, y, pz, CUTAWAY_W);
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
    let (north, west) = cutaway_visit(world, &st, &naive);
    for (x, y) in north {
        naive.add_flag(x, y, pz, CUTAWAY_N);
    }
    for (x, y) in west {
        naive.add_flag(x, y, pz, CUTAWAY_W);
    }
    // FBORenderCell.calculateOccludingSquares.
    if let (true, Some(bounds)) = (true, player.occlusion_bounds) {
        let mut grid = OccludedGrid::new(bounds);
        for &(wx, wy) in &chunks {
            let Some((lo, hi)) = world.chunk_levels(wx, wy) else { continue };
            for z in lo..=hi {
                for i in 0..64 {
                    let (x, y) = (wx * 8 + (i % 8), wy * 8 + (i / 8));
                    let Some(sq) = world.square(x, y, z) else { continue };
                    if !naive.rendered(x, y, z) {
                        continue;
                    }
                    let below = if z > lo { world.square(x, y, z - 1) } else { None };
                    if !sq.cut.vision_blocked_below && below.is_some() {
                        continue;
                    }
                    grid.add_occluder(x, y, z);
                }
            }
        }
        st.occlusion = Some(grid);
    }
    let mut visible = HashMap::new();
    for (&(wx, wy, z), &mask) in &naive.render {
        let mut v = mask;
        for i in 0..64 {
            if v & (1 << i) != 0 && st.is_occluded(wx * 8 + (i % 8), wy * 8 + (i / 8), z) {
                v &= !(1 << i);
            }
        }
        visible.insert((wx, wy, z), v);
    }
    naive.visible = visible;
    naive
}

fn should_render_building_square(world: &dyn CutawayWorld, st: &CutawayState, force_render: &mut HashSet<(i32, i32, i32)>, orphans: &mut OrphanCache, sq: &RenderSquare) -> bool {
    let pz = st.player_z;
    if sq.cut.associated_building.is_some_and(|b| st.is_building_collapsed(b)) && sq.z > pz {
        if let Some(o) = first_multi_level_object(sq) {
            let pos_z = o.sprite.as_ref().map_or(0, |s| s.grid_pos_z);
            if sq.z - pos_z <= pz {
                force_render.insert((sq.x, sq.y, sq.z));
                return true;
            }
        }
        return false;
    }
    if sq.z > pz && pz < 0 {
        return false;
    }
    if sq.z == pz + 1 && has_floor_at_top_of_stairs(world, sq) {
        return true;
    }
    if sq.z > pz {
        let (wx, wy) = chunk_of(sq.x, sq.y);
        let has_orphans = orphans.level(world, wx, wy, sq.z) != 0;
        // OrphanStructures.shouldCutaway: the orphan flag and a level
        // above the player (true here); levels below 1 are never checked.
        let in_range = st.occluded_by_orphan_structures && sq.z >= 1;
        if has_orphans && in_range {
            if orphans.is_orphan(world, Some(sq)) {
                return false;
            }
            for d in Dir8::ALL {
                if orphans.is_orphan(world, adjacent(world, sq, d)) {
                    return false;
                }
            }
        }
    }
    true
}

fn poi_ranges<'a>(st: &'a CutawayState, player: &CutawayPlayer) -> impl Iterator<Item = (&'a PointOfInterest, i32)> + 'a {
    let max = if player.aiming { 2 } else { 1 }.min(st.points_of_interest.len());
    st.points_of_interest.iter().enumerate().map(move |(i, p)| (p, if i >= max { 3 } else { 6 }))
}

/// `CutawayWall.shouldCutawayFence`.
fn should_cutaway_fence(world: &dyn CutawayWorld, st: &CutawayState, player: &CutawayPlayer, w: &CutawayWall) -> bool {
    poi_ranges(st, player).any(|(p, range)| {
        let Some(sq) = world.square(p.x, p.y, p.z) else { return false };
        if !sq.cut.can_see {
            return false;
        }
        let near = |at: i32, from: i32, to: i32| (from - ALONG_A_FENCE..to + ALONG_A_FENCE).contains(&at);
        if w.is_horizontal() {
            sq.y < w.y1 && sq.y >= w.y1 - range && near(sq.x, w.x1, w.x2)
        } else {
            sq.x < w.x1 && sq.x >= w.x1 - range && near(sq.y, w.y1, w.y2)
        }
    })
}

/// `SlopedSurface.shouldCutaway`.
fn sloped_should_cutaway(world: &dyn CutawayWorld, st: &CutawayState, player: &CutawayPlayer, psq: Option<&RenderSquare>, s: &SlopedSurface) -> bool {
    poi_ranges(st, player).any(|(p, range)| {
        let Some(sq) = world.square(p.x, p.y, p.z) else { return false };
        if psq.is_some_and(|ps| ps.cut.sloped.is_some()) || !sq.cut.can_see {
            return false;
        }
        if s.is_horizontal() {
            sq.y < s.y1 && sq.y >= s.y1 - range
        } else {
            sq.x < s.x1 && sq.x >= s.x1 - range && sq.y >= s.y1 && sq.y < s.y2
        }
    })
}


fn cutaway_visit(world: &dyn CutawayWorld, st: &CutawayState, naive: &Naive) -> (HashSet<(i32, i32)>, HashSet<(i32, i32)>) {
    let pz = st.player_z;
    let mut north = HashSet::new();
    let mut west = HashSet::new();
    let mut visited_n = HashSet::new();
    let mut visited_w = HashSet::new();
    for poi in &st.points_of_interest {
        if poi.z != pz || world.square(poi.x, poi.y, poi.z).is_none() || visited_n.contains(&(poi.x, poi.y)) || visited_w.contains(&(poi.x, poi.y)) {
            continue;
        }
        for w in &st.all_walls {
            let horizontal = w.is_horizontal();
            for (x, y) in w.squares() {
                let Some(test) = world.square(x, y, pz) else { continue };
                let first = if horizontal { visited_n.insert((x, y)) } else { visited_w.insert((x, y)) };
                if !naive.rendered(x, y, w.level) || test.objects.is_empty() || !first || !is_cutaway_square(world, st, w, test) {
                    continue;
                }
                let wall_se = has(test, |f| f.wall_se);
                if horizontal {
                    north.insert((x, y));
                    if wall_se {
                        west.insert((x, y));
                    }
                } else {
                    west.insert((x, y));
                    if wall_se {
                        north.insert((x, y));
                    }
                }
            }
        }
    }
    // Exterior walls not out of range are added as visited results
    // (setVisitedSquares); checkExteriorWalls already set their flags.
    (north, west)
}

fn is_cutaway_square(world: &dyn CutawayWorld, st: &CutawayState, w: &CutawayWall, sq: &RenderSquare) -> bool {
    if st.cutaway_room_ids.is_empty() {
        return is_collapsible_building_square(world, st, w, sq);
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

fn is_collapsible_building_square(world: &dyn CutawayWorld, st: &CutawayState, w: &CutawayWall, sq: &RenderSquare) -> bool {
    if has(sq, |f| f.force_render) || !st.player_square {
        return false;
    }
    st.collapse_defs.iter().any(|(id, def)| w.is_part_of_building(world, *id, def) && def.expanded_contains(sq.x, sq.y))
}

struct Rand(u32);

impl Rand {
    fn below(&mut self, n: u32) -> u32 {
        self.0 = self.0.wrapping_mul(1_103_515_245).wrapping_add(12345);
        (self.0 >> 16) % n
    }

    fn one_in(&mut self, n: u32) -> bool {
        self.below(n) == 0
    }
}

/// A [`GridWorld`] that keeps track of its changes.
struct Tracked {
    grid: GridWorld,
    revisions: HashMap<(i32, i32), u64>,
    next: u64,
}

impl CutawayWorld for Tracked {
    fn square(&self, x: i32, y: i32, z: i32) -> Option<&RenderSquare> {
        CutawayWorld::square(&self.grid, x, y, z)
    }
    fn building(&self, id: BuildingId) -> Option<BuildingDef> {
        self.grid.building(id)
    }
    fn chunk_levels(&self, wx: i32, wy: i32) -> Option<(i32, i32)> {
        self.grid.chunk_levels(wx, wy)
    }
    fn on_screen_chunks(&self) -> Vec<(i32, i32)> {
        self.grid.on_screen_chunks()
    }
    fn revision(&self, wx: i32, wy: i32) -> Option<u64> {
        Some(self.revisions.get(&(wx, wy)).copied().unwrap_or(0))
    }
}

impl Tracked {
    fn touch(&mut self, x: i32, y: i32) {
        self.next += 1;
        self.revisions.insert((x >> 3, y >> 3), self.next);
    }

    fn random_square(&mut self, rand: &mut Rand, (x, y, z): (i32, i32, i32)) {
        self.touch(x, y);
        if rand.one_in(if z == 0 { 20 } else { 4 }) {
            self.grid.squares.remove(&(x, y, z));
            return;
        }
        let mut sq = RenderSquare::new(x, y, z);
        // Buildings of 7 squares with a street between, rooms of 3.
        let (bx, by) = (x.div_euclid(9), y.div_euclid(9));
        let inside = x.rem_euclid(9) < 7 && y.rem_euclid(9) < 7;
        let id = BuildingId((bx + 4 + (by + 4) * 8) as u32);
        if inside && !rand.one_in(6) {
            sq.cut.associated_building = Some(id);
            if z < 2 {
                sq.cut.building = Some(id);
                sq.cut.room = Some(i64::from(id.0) * 100 + i64::from(x.rem_euclid(9) / 3 + y.rem_euclid(9) / 3 * 3));
            } else {
                sq.cut.roof_hide_building = Some(id);
            }
        }
        sq.cut.player_built_floor = rand.one_in(15);
        sq.cut.has_stairs = rand.one_in(25);
        sq.cut.stair_pillar = rand.one_in(40);
        sq.cut.vision_blocked_below = rand.one_in(2);
        sq.cut.sloped = [Some(SlopeDir::N), Some(SlopeDir::W)][rand.below(2) as usize].filter(|_| rand.one_in(20));
        let mut object = |flags: SpriteFlags, info: SpriteInfo| {
            sq.objects.push(RenderObject::new(ObjectKind::Plain, Some(Rc::new(SpriteInfo { flags, ..info }))));
        };
        if !rand.one_in(8) {
            object(SpriteFlags { solidfloor: true, ..Default::default() }, SpriteInfo::default());
        }
        if rand.one_in(3) {
            let (n, w) = (rand.one_in(2), rand.one_in(2));
            let flags = SpriteFlags { wall_n: n && !w, wall_w: w && !n, wall_nw: n && w, wall_se: rand.one_in(6), force_render: rand.one_in(30), ..Default::default() };
            object(flags, SpriteInfo { cut_n: n, cut_w: w, ..Default::default() });
        }
        if rand.one_in(15) {
            object(SpriteFlags::default(), SpriteInfo { grid_levels: 2, grid_pos_z: rand.below(3) as i32, ..Default::default() });
        }
        self.grid.insert(sq);
        self.see(rand, (x, y, z));
    }

    /// What is seen changes without a word.
    fn see(&mut self, rand: &mut Rand, (x, y, z): (i32, i32, i32)) {
        if let Some(sq) = self.grid.squares.get_mut(&(x, y, z)) {
            sq.cut.can_see = !rand.one_in(3);
            sq.cut.could_see = !rand.one_in(4);
        }
    }
}

#[test]
fn the_state_is_that_of_every_square_looked_at_again() {
    let (mut cut, mut hidden, mut forced, mut occluded) = (0, 0, 0, 0);
    let mut kept = 0;
    for seed in 0..12 {
        let mut rand = Rand(seed * 7919 + 1);
        let mut world = Tracked { grid: GridWorld::default(), revisions: HashMap::new(), next: 0 };
        for id in 0..64 {
            let (x, y) = ((id as i32 % 8 - 4) * 9, (id as i32 / 8 - 4) * 9);
            let def = BuildingDef { x, y, x2: x + 7, y2: y + 7, entirely_empty_outside: id % 9 == 0 };
            world.grid.buildings.insert(BuildingId(id), def);
        }
        let all: Vec<_> = (-1..4).flat_map(|z| (-20..28).flat_map(move |y| (-20..28).map(move |x| (x, y, z)))).collect();
        for &p in &all {
            world.random_square(&mut rand, p);
        }
        // Not every chunk is on screen.
        world.grid.chunks = world.grid.on_screen_chunks().into_iter().filter(|_| !rand.one_in(8)).collect();
        for &(wx, wy) in &world.grid.chunks {
            world.grid.levels.insert((wx, wy), (-1, 3));
        }
        let mut cutaways = Cutaways::new();
        let (mut drawn, mut textures) = (Drawn::default(), HashMap::new());
        for step in 0..12 {
            for _ in 0..rand.below(6) {
                let p = all[rand.below(all.len() as u32) as usize];
                world.random_square(&mut rand, p);
            }
            for _ in 0..200 {
                let p = all[rand.below(all.len() as u32) as usize];
                world.see(&mut rand, p);
            }
            let coord = |rand: &mut Rand| rand.below(240) as f32 / 10.0 - 8.0;
            let mut player = CutawayPlayer::at(coord(&mut rand), coord(&mut rand), [0.0, 0.0, 1.0, -1.0][step % 4]);
            player.aiming = rand.one_in(3);
            player.mouse_poi = rand.one_in(3).then(|| [player.x + 3.0, player.y - 2.0]);
            player.peeking = rand.one_in(4).then_some(PeekedRoom { room: 3604, building: BuildingId(36) });
            player.occlusion_bounds = (!rand.one_in(4)).then_some([-18, -18, 22, 26]);
            let state = cutaways.update(&world, &player);
            kept += keep_textures(&mut drawn, &mut textures, &state);
            let naive = from_scratch(&world, &player);
            for &(x, y, z) in &all {
                let at = format!("seed {seed} step {step} at {x} {y} {z}");
                let (k, i) = key(x, y, z);
                let bit = |m: &HashMap<(i32, i32, i32), u64>| m.get(&k).is_some_and(|m| m >> i & 1 != 0);
                assert_eq!(state.should_render_square(x, y, z), bit(&naive.render), "drawn: {at}");
                assert_eq!(state.is_visible(x, y, z), bit(&naive.visible), "visible: {at}");
                assert_eq!(state.cutaway_flags(x, y, z), naive.flags.get(&k).map_or(0, |f| f[i]), "cut: {at}");
                assert_eq!(state.is_force_render_square(x, y, z), naive.force_render.contains(&(x, y, z)), "forced: {at}");
                cut += usize::from(state.cutaway_flags(x, y, z) != 0);
                hidden += usize::from(world.square(x, y, z).is_some() && !state.should_render_square(x, y, z));
                forced += usize::from(state.is_force_render_square(x, y, z));
                occluded += usize::from(state.should_render_square(x, y, z) && !state.is_visible(x, y, z));
            }
        }
    }
    // The worlds have some of everything.
    assert!(cut > 100 && hidden > 1000 && forced > 20 && occluded > 100, "{cut} {hidden} {forced} {occluded}");
    assert!(kept > 100, "{kept}");
}

/// The squares each texture was drawn with, those forced and the cuts.
type Textures = HashMap<(i32, i32, i32), (u64, u64, Option<Box<[u8; 64]>>)>;

/// Draws the levels outdated and those that have no texture; the others,
/// counted, are as if they had been drawn anew, but for what hides.
fn keep_textures(drawn: &mut Drawn, textures: &mut Textures, state: &CutawayState) -> usize {
    let mut kept = 0;
    let outdated = drawn.outdated(state);
    textures.retain(|&(wx, wy, _), _| state.levels.contains_key(&(wx, wy)));
    for (&(wx, wy), c) in state.levels.iter() {
        for (i, l) in c.levels.iter().enumerate() {
            let k = (wx, wy, c.min + i as i32);
            if outdated.contains(&k) || !textures.contains_key(&k) {
                drawn.record(state, k);
                textures.insert(k, (l.visible, l.forced, l.flags.clone()));
                continue;
            }
            kept += 1;
            let (visible, forced, flags) = &textures[&k];
            assert_eq!(l.visible & !visible, 0, "missing at {k:?}");
            assert_eq!(visible & !l.render, 0, "too much at {k:?}");
            assert_eq!(forced & visible, l.forced & visible, "{k:?}");
            let blank = [0; 64];
            assert_eq!(flags.as_deref().unwrap_or(&blank), l.flags.as_deref().unwrap_or(&blank), "{k:?}");
        }
    }
    kept
}

/// A level is redrawn when its squares or its walls' cuts change, with the
/// neighbours a cut on its edge shows in.
#[test]
fn a_changed_level_is_redrawn() {
    let level = |visible, flags: &[(usize, u8)]| {
        let mut st = CutawayState::default();
        let mut f = [0; 64];
        for &(i, v) in flags {
            f[i] = v;
        }
        let level = LevelCutaways { render: 0xff & (visible | 0xf0), visible, flags: (!flags.is_empty()).then(|| Box::new(f)), ..Default::default() };
        st.levels.insert((2, 3), ChunkCutaways { min: 1, levels: vec![level] });
        st
    };
    let outdated = |old: &CutawayState, new: &CutawayState| Drawn::all(old).outdated(new);
    let old = level(0xff, &[]);
    assert!(outdated(&level(0xff, &[(9, 0)]), &old).is_empty());
    assert_eq!(outdated(&old, &level(0xfe, &[])), [(2, 3, 1)], "a square gone");
    assert_eq!(outdated(&level(0xfe, &[]), &old), [(2, 3, 1)], "a square more");
    assert_eq!(outdated(&old, &level(0xff, &[(9, CUTAWAY_N)])), [(2, 3, 1)]);
    assert_eq!(outdated(&old, &level(0xff, &[(8, CUTAWAY_N)])), [(1, 3, 1), (2, 3, 1)]);
    assert_eq!(outdated(&level(0xff, &[(63, CUTAWAY_W)]), &old), [(2, 3, 1), (2, 4, 1)]);
    assert!(outdated(&old, &CutawayState::default()).is_empty(), "off the screen there is none");

    // What is only hidden stays in the texture, till it is drawn again.
    let hidden = level(0x7f, &[]);
    let mut drawn = Drawn::all(&old);
    assert!(drawn.outdated(&hidden).is_empty());
    assert!(drawn.outdated(&old).is_empty());
    drawn.record(&hidden, (2, 3, 1));
    assert_eq!(drawn.outdated(&old), [(2, 3, 1)]);
    // And a level not drawn yet is not outdated.
    assert!(Drawn::default().outdated(&old).is_empty());
}

/// What the player's room, level and buildings change of a level drawn.
#[test]
fn a_level_follows_the_player() {
    let state = |z, room, collapsed: &[u32], forced| {
        let mut st = CutawayState { player_z: z, player_square: true, player_room: Some(room), ..Default::default() };
        st.buildings_to_collapse = collapsed.iter().map(|&b| BuildingId(b)).collect();
        let level = LevelCutaways { render: 0xff, visible: 0xff, ..Default::default() };
        let cut = LevelCutaways { flags: Some(Box::new([CUTAWAY_N; 64])), ..level.clone() };
        let roof = LevelCutaways { follows_player: true, ..level.clone() };
        let top = LevelCutaways { forced, ..level.clone() };
        st.levels.insert((0, 0), ChunkCutaways { min: 0, levels: vec![level, cut, roof.clone(), roof, top] });
        st
    };
    let old = state(1, 5, &[1, 2], 1);
    let outdated = |new: &CutawayState| Drawn::all(&old).outdated(new);
    assert!(outdated(&state(1, 5, &[2, 1], 1)).is_empty());
    assert_eq!(outdated(&state(1, 6, &[1, 2], 1)), [(0, 0, 1)], "another room, with a wall cut");
    assert_eq!(outdated(&state(2, 5, &[1, 2], 1)), [(0, 0, 2)], "upstairs, with a roof");
    assert!(outdated(&state(1, 5, &[1], 1)).is_empty(), "no roof on this level");
    assert_eq!(Drawn::all(&state(3, 5, &[1], 0)).outdated(&state(3, 5, &[], 0)), [(0, 0, 3)]);
    assert_eq!(outdated(&state(1, 5, &[1, 2], 3)), [(0, 0, 4)]);
}
