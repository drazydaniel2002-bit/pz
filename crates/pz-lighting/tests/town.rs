//! A town of buildings with walls, doors, curtains, stairs and lamps, in
//! which someone walks, drives and turns up somewhere else while things
//! change: the light worked out bit by bit must be that of a session that
//! gets everything as it is in the end.

use std::collections::{BTreeMap, HashMap};

use pz_lighting::jni::*;
use pz_lighting::LightingSession;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn f(&mut self) -> f32 {
        (self.next() % 10000) as f32 / 10000.0
    }
}

fn hash(a: i32, b: i32, c: i32) -> u32 {
    let mut h = (a as u32).wrapping_mul(0x9E37_79B1) ^ (b as u32).wrapping_mul(0x85EB_CA77) ^ (c as u32).wrapping_mul(0xC2B2_AE3D);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2545_F491);
    h ^= h >> 13;
    h
}

fn wall(dx: i32, dy: i32, dz: i32) -> i32 {
    1 << ((dx + 1) + (dy + 1) * 3 + (dz + 1) * 9)
}

type Level = Box<[Option<GridSquare>; 64]>;

/// The squares of the town, made as the chunks arrive.
#[derive(Default)]
struct Town {
    seed: i32,
    levels: HashMap<(i32, i32, i32), Level>,
}

impl LightingWorld for Town {
    fn square(&self, x: i32, y: i32, z: i32) -> Option<&GridSquare> {
        self.levels.get(&(x >> 3, y >> 3, z))?[((x & 7) + (y & 7) * 8) as usize].as_ref()
    }
}

const BLOCK: i32 = 24;
const SIDE: i32 = 16;

impl Town {
    /// `(building, stories, local x, local y)` of the building at a square.
    fn building(&self, x: i32, y: i32) -> Option<(i32, i32, i32, i32)> {
        let (bx, by) = (x.div_euclid(BLOCK), y.div_euclid(BLOCK));
        let (lx, ly) = (x.rem_euclid(BLOCK) - 5, y.rem_euclid(BLOCK) - 5);
        let h = hash(bx, by, self.seed);
        if h.is_multiple_of(7) || !(0..SIDE).contains(&lx) || !(0..SIDE).contains(&ly) {
            return None;
        }
        let stories = 1 + (h >> 8) as i32 % if h & 64 == 0 { 2 } else { 6 };
        Some(((h >> 4) as i32 & 0xffff, stories, lx, ly))
    }

    /// Room number inside a building of a square.
    fn room(lx: i32, ly: i32) -> i32 {
        (lx / 5).min(2) + (ly / 6).min(2) * 3
    }

    fn is_wall(&self, x: i32, y: i32, z: i32, dx: i32, dy: i32) -> bool {
        let inside = |x: i32, y: i32| self.building(x, y).filter(|b| z < b.1).map(|b| (b.0, Self::room(b.2, b.3)));
        let (a, b) = (inside(x, y), inside(x + dx, y + dy));
        if a == b {
            return false;
        }
        // Openings between some rooms and streets.
        let (ox, oy) = (x.max(x + dx), y.max(y + dy));
        !hash(ox * 2 + dx.abs(), oy, z ^ self.seed).is_multiple_of(11)
    }

    fn make(&self, x: i32, y: i32, z: i32) -> Option<GridSquare> {
        let b = self.building(x, y);
        let stories = b.map_or(0, |b| b.1);
        if z != 0 && z > stories {
            return None;
        }
        if z < 0 {
            return None;
        }
        let indoors = z < stories;
        let mut s = GridSquare { x, y, z, exterior: !indoors, ..Default::default() };
        let h = hash(x, y, z * 31 + self.seed);
        if let (Some(b), true) = (b, indoors) {
            s.building_id = Some(i64::from(b.0));
            s.room_id = Some(i64::from(b.0) * 100 + i64::from(z) * 10 + i64::from(Self::room(b.2, b.3)));
        }
        for dy in -1..=1 {
            for dx in -1..=1 {
                if dx == 0 && dy == 0 {
                    continue;
                }
                let blocked = if dx == 0 || dy == 0 {
                    self.is_wall(x, y, z, dx, dy)
                } else {
                    let first = self.is_wall(x, y, z, dx, 0) || self.is_wall(x + dx, y, z, 0, dy);
                    let second = self.is_wall(x, y, z, 0, dy) || self.is_wall(x, y + dy, z, dx, 0);
                    first || second
                };
                if blocked {
                    s.vision_matrix |= wall(dx, dy, 0);
                }
            }
        }
        // Floors and roofs shut the way up and down, but for the stairs.
        let stairs = b.is_some_and(|b| (6..9).contains(&b.2) && b.3 == 7);
        for dy in -1..=1 {
            for dx in -1..=1 {
                if indoors && !(stairs && z + 1 < stories) {
                    s.vision_matrix |= wall(dx, dy, 1);
                }
                if z == 0 || !(stairs && z < stories) {
                    s.vision_matrix |= wall(dx, dy, -1);
                }
            }
        }
        s.elevated_floor = stairs && indoors && h & 1 == 0;
        // Doors, windows and curtains on some of the open edges.
        for (dx, dy, north) in [(-1, 0, false), (0, -1, true)] {
            if h.is_multiple_of(5) && !self.is_wall(x, y, z, dx, dy) && (indoors || self.building(x + dx, y + dy).is_some_and(|b| z < b.1)) {
                match h >> 8 & 3 {
                    0 => s.special_objects.push(SpecialObject::Door(Door { north, open: h & 1024 != 0, door_trans: h & 2048 != 0, ..Default::default() })),
                    1 => s.special_objects.push(SpecialObject::Window(Window { north, open: h & 1024 != 0, ..Default::default() })),
                    2 => s.special_objects.push(SpecialObject::Curtain(Curtain {
                        kind: if north { CurtainType::N } else { CurtainType::W },
                        north,
                        open: h & 1024 != 0,
                        light_filter_r: Some("120".into()),
                        light_filter_g: Some("200".into()),
                        light_filter_b: Some("40".into()),
                        light_filter_intensity: Some("60".into()),
                        light_filter_mix: None,
                    })),
                    _ => s.special_objects.push(SpecialObject::Thumpable(Thumpable { north, is_door: h & 1024 != 0, is_window: h & 1024 == 0, open: h & 2048 != 0, ..Default::default() })),
                }
            }
        }
        Some(s)
    }

    fn top(&self, wx: i32, wy: i32) -> i32 {
        let mut top = 0;
        for y in 0..8 {
            for x in 0..8 {
                top = top.max(self.building(wx * 8 + x, wy * 8 + y).map_or(0, |b| b.1));
            }
        }
        top
    }

    fn arrive(&mut self, wx: i32, wy: i32) -> i32 {
        let top = self.top(wx, wy);
        for z in 0..=top {
            let l: Level = Box::new(std::array::from_fn(|i| self.make(wx * 8 + i as i32 % 8, wy * 8 + i as i32 / 8, z)));
            self.levels.insert((wx, wy, z), l);
        }
        top
    }
}

struct Now {
    x: f32,
    y: f32,
    z: f32,
    look: f32,
    sky: i32,
    torches: Vec<TorchInfo>,
}

struct Game {
    town: Town,
    session: LightingSession,
    sync: LightSync,
    grid: (i32, i32, i32),
    chunks: BTreeMap<(i32, i32), ChunkInfo>,
    levels: BTreeMap<(i32, i32, i32), ChunkLevelLight>,
    lamps: Vec<LightSource>,
    rooms: Vec<RoomLightSource>,
    done: Vec<(i32, i32)>,
    cleared: bool,
    lsu: f32,
    counter: i32,
}

impl Game {
    fn new(seed: i32, wide: i32, x: f32, y: f32) -> Game {
        let mut s = LightingSession::new();
        s.configure(0.005);
        let grid = ((x as i32 >> 3) - wide / 2, (y as i32 >> 3) - wide / 2, wide);
        Game {
            town: Town { seed, ..Default::default() },
            session: s,
            sync: LightSync::new(),
            grid,
            chunks: BTreeMap::new(),
            levels: BTreeMap::new(),
            lamps: vec![],
            rooms: vec![],
            done: vec![],
            cleared: true,
            lsu: 100.0,
            counter: 0,
        }
    }

    fn inside(&self, wx: i32, wy: i32) -> bool {
        let (x, y, n) = self.grid;
        (x..x + n).contains(&wx) && (y..y + n).contains(&wy)
    }

    /// Up to `most` chunks that are missing come in; those left behind go.
    fn stream(&mut self, most: usize) {
        let gone: Vec<_> = self.chunks.keys().copied().filter(|&(x, y)| !self.inside(x, y)).collect();
        for c in gone {
            let i = self.chunks.remove(&c).unwrap();
            for z in i.min_level..=i.max_level {
                self.town.levels.remove(&(c.0, c.1, z));
                self.levels.remove(&(c.0, c.1, z));
            }
            self.lamps.retain(|l| (l.x >> 3, l.y >> 3) != c);
            for r in self.rooms.iter_mut().filter(|r| (r.x >> 3, r.y >> 3) == c) {
                r.in_bounds = false;
            }
        }
        let (gx, gy, n) = self.grid;
        let mut came = 0;
        for wy in gy..gy + n {
            for wx in gx..gx + n {
                if came == most || self.chunks.contains_key(&(wx, wy)) {
                    continue;
                }
                came += 1;
                let top = self.town.arrive(wx, wy);
                self.chunks.insert(
                    (wx, wy),
                    ChunkInfo { wx, wy, min_level: 0, max_level: top, loaded: true, light_check: true, level_light_check: vec![u64::MAX; top as usize + 1] },
                );
                // The matrices of the neighbours' edges are checked again.
                for dy in -1..=1 {
                    for dx in -1..=1 {
                        if let Some(c) = self.chunks.get_mut(&(wx + dx, wy + dy)) {
                            c.light_check = true;
                            c.level_light_check.iter_mut().for_each(|l| *l |= seam(dx, dy));
                        }
                    }
                }
                let h = hash(wx, wy, self.town.seed);
                let key = ((wx as i64 as u64) << 32) ^ (wy as u32 as u64) << 4;
                if h.is_multiple_of(3) {
                    let (x, y) = (wx * 8 + (h >> 4) as i32 % 8, wy * 8 + (h >> 8) as i32 % 8);
                    let z = (h >> 12) as i32 % (top + 1);
                    let c = |s: u32| 0.2 + (h >> s & 255) as f32 / 255.0;
                    self.lamps.push(LightSource {
                        key: key + 1, x, y, z, radius: 3 + (h >> 16) as i32 % 9, r: c(3), g: c(9), b: c(14), active: h & 16 != 0,
                        life: -1, local_to_building: None, alive: true,
                    });
                }
                if h % 4 == 1 {
                    let z = (h >> 12) as i32 % (top + 1);
                    self.rooms.push(RoomLightSource {
                        key: key + 2, building_id: 1, room_id: 1, x: wx * 8 + (h >> 4) as i32 % 8, y: wy * 8 + (h >> 7) as i32 % 8, z,
                        width: 5, height: 6, active: h & 32 != 0, in_bounds: true,
                    });
                }
            }
        }
    }

    fn mark(&mut self, wx: i32, wy: i32) {
        if let Some(c) = self.chunks.get_mut(&(wx, wy)) {
            c.light_check = true;
            c.level_light_check.fill(u64::MAX);
        }
    }

    /// A level is to be sent, and those around that share its edges.
    fn mark_level(&mut self, wx: i32, wy: i32, z: i32) {
        for i in 0..27 {
            if let Some(c) = self.chunks.get_mut(&(wx + i % 3 - 1, wy + i / 3 % 3 - 1)) {
                if let Some(l) = c.level_light_check.get_mut((z + i / 9 - 1) as usize) {
                    c.light_check = true;
                    *l = u64::MAX;
                }
            }
        }
    }

    fn follow(&mut self, x: f32, y: f32) {
        let n = self.grid.2;
        let to = ((x as i32 >> 3) - n / 2, (y as i32 >> 3) - n / 2);
        let (dx, dy) = (to.0 - self.grid.0, to.1 - self.grid.1);
        if dx.abs() > 2 || dy.abs() > 2 {
            self.session.teleport(0, to.0, to.1).unwrap();
            for c in self.chunks.keys().copied().collect::<Vec<_>>() {
                self.mark(c.0, c.1);
            }
        } else {
            for _ in 0..dx {
                self.session.scroll_right(0).unwrap();
            }
            for _ in dx..0 {
                self.session.scroll_left(0).unwrap();
            }
            for _ in 0..dy {
                self.session.scroll_down(0).unwrap();
            }
            for _ in dy..0 {
                self.session.scroll_up(0).unwrap();
            }
        }
        (self.grid.0, self.grid.1) = to;
    }

    /// Doors open, lights go on: something changes somewhere.
    fn touch(&mut self, rng: &mut Rng) {
        let (gx, gy, n) = self.grid;
        let x = gx * 8 + rng.below(n as u64 * 8) as i32;
        let y = gy * 8 + rng.below(n as u64 * 8) as i32;
        match rng.below(6) {
            0 | 1 => {
                for z in 0..3 {
                    if let Some(l) = self.town.levels.get_mut(&(x >> 3, y >> 3, z)) {
                        for s in l.iter_mut().flatten() {
                            for o in &mut s.special_objects {
                                match o {
                                    SpecialObject::Door(d) => d.open = !d.open,
                                    SpecialObject::Window(d) => d.open = !d.open,
                                    SpecialObject::Curtain(d) => d.open = !d.open,
                                    _ => {}
                                }
                            }
                        }
                    }
                    self.mark_level(x >> 3, y >> 3, z);
                }
                self.cleared = true;
            }
            2 if !self.lamps.is_empty() => {
                let i = rng.below(self.lamps.len() as u64) as usize;
                self.lamps[i].active = !self.lamps[i].active;
                self.lsu = 100.0;
            }
            3 if !self.rooms.is_empty() => {
                let i = rng.below(self.rooms.len() as u64) as usize;
                self.rooms[i].active = !self.rooms[i].active;
            }
            4 => {
                // A wall falls.
                if let Some(l) = self.town.levels.get_mut(&(x >> 3, y >> 3, 0)) {
                    if let Some(s) = &mut l[((x & 7) + (y & 7) * 8) as usize] {
                        s.vision_matrix &= !0x3fe00 | 1 << 13;
                    }
                }
                self.mark_level(x >> 3, y >> 3, 0);
                self.cleared = true;
            }
            _ => {
                // A flash.
                self.lamps.push(LightSource {
                    key: 1 << 60 | rng.next() >> 8, x, y, z: 0, radius: 6, r: 1.0, g: 0.8, b: 0.3, active: true, life: 4, local_to_building: None, alive: true,
                });
            }
        }
    }

    fn frame(&mut self, now: &Now, work: bool) {
        let s = &mut self.session;
        let r = self.sync.check_lights(s, &self.lamps, &self.rooms, &now.torches, 60).unwrap();
        self.lamps.retain(|l| l.life == -1);
        self.rooms.retain(|r| r.in_bounds);
        if r.light_source_update {
            self.lsu = 100.0;
        }
        let infos: Vec<ChunkInfo> = {
            let mut v: Vec<_> = self.chunks.values().cloned().collect();
            v.sort_by_key(|c| (c.wy, c.wx));
            v
        };
        let (lx, ly) = (now.look.cos(), now.look.sin());
        let f = PlayerFrame {
            index: 0,
            chunk_x_min: self.grid.0,
            chunk_y_min: self.grid.1,
            chunk_grid_width: self.grid.2,
            player: Some(PlayerInput {
                x: now.x, y: now.y, z: now.z, look_x: lx, look_y: ly, effective_fatigue: 0.1, detection_range: 2.0,
                forward: Some(IsoDirection::ALL[(now.look.rem_euclid(std::f32::consts::TAU) / std::f32::consts::FRAC_PI_4) as usize % 8]),
                ..Default::default()
            }),
            cone: -0.3,
            render: PlayerRenderSettings { rmod: 1.0, gmod: 1.0, bmod: 1.0, ambient: 0.8, night: 0.2, view_distance: 20.0 },
            cache_cleared: std::mem::take(&mut self.cleared),
            chunks: &infos,
        };
        let params = FrameParams { view_dist_max: 40.0, light_source_update: std::mem::take(&mut self.lsu), sky_light_level: now.sky };
        let res = update_player(s, &self.town, &f, &params).unwrap();
        self.counter = res.update_counter;
        for c in &res.chunks_sent {
            let c = self.chunks.get_mut(c).unwrap();
            c.light_check = false;
            c.level_light_check.fill(0);
        }
        self.done = res.lighting_never_done.iter().filter(|c| !c.1).map(|c| c.0).collect();
        let dp = DecodePlayer { x: now.x, y: now.y, z: now.z, forward: f.player.unwrap().forward };
        for c in &infos {
            for z in c.min_level..=c.max_level {
                let l = self.levels.entry((c.wx, c.wy, z)).or_insert_with(|| ChunkLevelLight::new(c.wx, c.wy, z));
                let squares = self.town.levels.get_mut(&(c.wx, c.wy, z)).unwrap();
                let there = (0..64).fold(0u64, |m, i| m | u64::from(squares[i].is_some()) << i);
                let dirty = s.get_level_dirty(0, c.wx, c.wy, z + 32).unwrap() & there;
                if dirty == 0 {
                    continue;
                }
                l.refresh(s, 0, res.update_counter, Some(&dp), true, |i| there & (1 << i) != 0).unwrap();
                for i in 0..64 {
                    if let Some(g) = &mut squares[i] {
                        g.light_level = l.squares[i].light_level;
                        g.seen_by |= u8::from(l.squares[i].seen());
                    }
                }
            }
        }
        if work {
            s.do_lighting_update(self.counter as u64, false);
        }
    }

    /// Everything of the squares with light: what was decoded, and what
    /// the library says now.
    fn all(&mut self) -> Vec<((i32, i32, i32), String)> {
        let mut out = vec![];
        for (&(wx, wy, z), l) in &self.levels {
            if !self.inside_done(wx, wy) {
                continue;
            }
            for i in 0..64 {
                let (x, y) = (wx * 8 + i as i32 % 8, wy * 8 + i as i32 / 8);
                if self.town.square(x, y, z).is_none() {
                    continue;
                }
                let raw = self.session.get_square_lighting(0, x, y, z + 32).unwrap().unwrap();
                let q = &l.squares[i];
                // Each session numbers the lights its own way.
                let mut lights: Vec<&[i32]> = raw[14..].chunks(6).take(raw[13] as usize).map(|l| &l[1..]).collect();
                lights.sort();
                out.push(((x, y, z), format!("{} {:?} {} {} {:?} {} {lights:?} | {:?}", q.vis, q.light_info, q.dark_multi, q.target_dark_multi, q.vert_light, q.light_level, &raw[..14])));
            }
        }
        out
    }

    fn inside_done(&self, wx: i32, wy: i32) -> bool {
        self.done.contains(&(wx, wy))
    }

    fn visible_rooms(&mut self) -> Vec<i64> {
        visible_room_ids(&mut self.session, 0).unwrap()
    }
}

fn torch(t: &(i32, f32, f32, f32, f32, f32)) -> TorchInfo {
    TorchInfo { id: t.0, x: t.1, y: t.2, z: t.3, r: 1.0, g: 0.9, b: 0.7, angle_x: t.4.cos(), angle_y: t.4.sin(), dist: 15.0, strength: t.5, cone: t.0 == 1, dot: 0.96 - 0.3, focusing: 0 }
}

/// The chunks, lamps and rooms of a game, as another would load them now.
fn again(g: &Game, seed: i32) -> Game {
    let (x, y, n) = g.grid;
    let mut h = Game::new(seed, n, ((x + n / 2) * 8) as f32, ((y + n / 2) * 8) as f32);
    h.town.levels.clone_from(&g.town.levels);
    h.chunks.clone_from(&g.chunks);
    for c in h.chunks.values_mut() {
        c.light_check = true;
        c.level_light_check.fill(u64::MAX);
    }
    (h.lamps, h.rooms) = (g.lamps.clone(), g.rooms.clone());
    h
}

#[test]
fn light_worked_out_bit_by_bit_is_the_light_of_everything_at_once() {
    for seed in 1..=12u64 {
        let (mut x, mut y, mut z, mut look, mut sky) = (4000.5f32, 4004.5f32, 0.0f32, 0.0f32, 0xd0d0d0);
        let mut g = Game::new(seed as i32, 3 + 2 * (seed % 3) as i32, x, y);
        let mut r = Rng(seed * 104_729 + 3);
        let (mut vx, mut vy) = (0.0f32, 0.0f32);
        for f in 0..40 {
            if r.below(12) == 0 {
                (vx, vy) = (r.f() * 3.0 - 1.5, r.f() * 3.0 - 1.5);
            }
            if r.below(40) == 0 && f > 0 {
                x += r.f() * 300.0 - 150.0;
                y += r.f() * 300.0 - 150.0;
            }
            if r.below(15) == 0 {
                z = r.below(4) as f32;
            }
            if r.below(9) == 0 {
                sky = (r.next() & 0xff) as i32 * 0x10101;
            }
            (x, y) = (x + vx, y + vy);
            look += r.f() * 0.4 - 0.15;
            g.follow(x, y);
            let last = f == 39;
            g.stream(if f == 0 || last { usize::MAX } else { r.below(6) as usize });
            for _ in 0..r.below(3) {
                g.touch(&mut r);
            }
            if g.town.square(x as i32, y as i32, z as i32).is_none() {
                z = 0.0;
            }
            let mut torches = vec![];
            if r.below(3) != 0 {
                torches.push(torch(&(1, x, y, z, look, 0.9)));
            }
            g.frame(&Now { x, y, z, look, sky, torches }, r.below(5) != 0);
        }
        let mut h = again(&g, seed as i32);
        // Lamps left behind with their chunk go without saying so.
        g.lsu = 100.0;
        // The flashes go out, and what was in sight darkens slowly.
        let now = Now { x, y, z, look, sky, torches: vec![torch(&(1, x, y, z, look, 0.9))] };
        for _ in 0..220 {
            g.frame(&now, true);
        }
        h.town.levels.clone_from(&g.town.levels);
        for _ in 0..220 {
            h.frame(&now, true);
        }
        let (a, b) = (g.all(), h.all());
        assert_eq!(a.len(), b.len());
        assert!(a.len() > 500, "seed {seed}: {} squares", a.len());
        for (a, b) in a.iter().zip(&b) {
            assert_eq!(a, b, "seed {seed}, player at {x} {y} {z}");
        }
        assert_eq!(g.visible_rooms(), h.visible_rooms(), "seed {seed}");
    }
}
