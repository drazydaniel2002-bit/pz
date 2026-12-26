//! End-to-end: a zombie stored in an unloaded chunk becomes real when the
//! chunk loads, goes back to the library when it unloads, and the
//! population files are written. Invented bounds, no map data.

use pz_popman::manager::{ChunkZombie, RealZombieInfo, SquareInfo, SquarePlace};
use pz_sandbox::ZombieConfig;
use pz_popman::native::Native;
use pz_popman::state_flags::{ZombieStateFlag, ZombieStateFlags, ZombieStateSource};
use pz_popman::{PopulationHost, ZombiePopulationManager};
use pz_world::java::GameRand;
use pz_world::square::IsoDirections;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicI64, Ordering::Relaxed};
use std::sync::Arc;

struct SeqRand(u32);

impl GameRand for SeqRand {
    fn next(&mut self, max: i32) -> i32 {
        self.0 = self.0.wrapping_mul(1103515245).wrapping_add(12345);
        if max <= 0 {
            0
        } else {
            ((self.0 >> 8) % max as u32) as i32
        }
    }
}

struct Host {
    rand: SeqRand,
    created: Vec<(i32, i32, (i32, i32, i32))>,
    positions: Vec<(u32, f32, f32)>,
    removed: Vec<u32>,
    crawlers: Vec<(u32, bool)>,
    registered: Vec<(u32, i32)>,
    next: u32,
}

impl PopulationHost for Host {
    type Zombie = u32;

    fn square(&self, x: i32, y: i32, _z: i32) -> Option<SquareInfo> {
        Some(SquareInfo { solid_floor: true, room_id: -1, place: SquarePlace { x, y, building: None, room: None } })
    }

    fn sitting_wall_type(&self, _x: i32, _y: i32, _z: i32, _fx: f32, _fy: f32) -> Option<i32> {
        None
    }

    fn rand(&mut self) -> &mut dyn GameRand {
        &mut self.rand
    }

    fn create_real_zombie(&mut self, outfit: i32, _dir: IsoDirections, persistent_id: i32, square: (i32, i32, i32)) -> Result<Option<u32>, String> {
        self.created.push((outfit, persistent_id, square));
        self.next += 1;
        Ok(Some(self.next))
    }

    fn real_zombie_info(&self, z: u32) -> Option<RealZombieInfo<u32>> {
        let (outfit, persistent_id, (x, y, l)) = self.created[z as usize - 1];
        Some(RealZombieInfo {
            handle: z,
            persistent_id,
            x: x as f32 + 0.25,
            y: y as f32 + 0.25,
            z: l as f32,
            dir: IsoDirections::S,
            outfit,
            state: ZombieStateSource::default(),
            path_target_x: 0,
            path_target_y: 0,
            dead: false,
            reanimated_player: false,
            walking: false,
        })
    }

    fn set_persistent_id(&mut self, z: u32, id: i32) {
        self.registered.push((z, id));
    }

    fn set_position(&mut self, z: u32, x: f32, y: f32) {
        self.positions.push((z, x, y));
    }

    fn sit_against_wall(&mut self, _z: u32, _x: f32, _y: f32, _dir: Option<IsoDirections>) {}

    fn make_fake_dead(&mut self, _z: u32, _health: f32) {}

    fn make_crawler(&mut self, z: u32, can_walk: bool) {
        self.crawlers.push((z, can_walk));
    }

    fn set_can_crawl_under_vehicle(&mut self, _z: u32, _v: bool) {}

    fn set_reanimated_for_grapple_only(&mut self, _z: u32, _v: bool) {}

    fn path_to(&mut self, _z: u32, _x: i32, _y: i32) {}

    fn die(&mut self, _z: u32) {}

    fn remove_zombie(&mut self, z: u32) {
        self.removed.push(z);
    }
}

#[test]
fn chunk_load_makes_zombies_real_and_unload_stores_them() {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("popman_manager");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("w/zpop")).unwrap();
    std::fs::create_dir_all(dir.join("w/chunkdata")).unwrap();

    let clock = Arc::new(AtomicI64::new(1_000_000i64));
    let mut native = Native::new(1234);
    let c = clock.clone();
    native.gs.clock = Arc::new(move || c.load(Relaxed));
    let mut m: ZombiePopulationManager<u32> = ZombiePopulationManager::new(native);
    {
        let n = m.library.get();
        n.mcd_set_game_state_string("Core.GameSaveWorld", "w").unwrap();
        n.mcd_set_game_state_string("GameWindow.GameModeCacheDir", &format!("{}/", dir.display())).unwrap();
        n.mcd_set_game_state_string("SavefileNaming.SUBDIR_CHUNKDATA", "chunkdata").unwrap();
        n.mcd_set_game_state_string("SavefileNaming.SUBDIR_ZPOP", "zpop").unwrap();
        n.mcd_set_game_state_bool("PAUSED", false).unwrap();
        n.mcd_init_meta_grid(0, 0, 2, 2);
        n.mcd_init(0, 0, 2, 2);
    }
    // Invented values; a zero multiplier keeps the cells empty.
    let cfg = ZombieConfig {
        population_multiplier: 0.0,
        population_start_multiplier: 1.0,
        population_peak_multiplier: 2.0,
        population_peak_day: 10,
        respawn_hours: 5.0,
        respawn_unseen_hours: 3.0,
        respawn_multiplier: 0.5,
        redistribute_hours: 6.0,
        follow_sound_distance: 50,
        ..Default::default()
    };
    m.init((0, 0, 2, 2), &cfg, &["Generic01".to_string()]);
    let mut host = Host {
        rand: SeqRand(7),
        created: Vec::new(),
        positions: Vec::new(),
        removed: Vec::new(),
        crawlers: Vec::new(),
        registered: Vec::new(),
        next: 0,
    };
    let reals: Vec<RealZombieInfo<u32>> = Vec::new();

    // A crawler waits in chunk (3, 3) while it is unloaded.
    let state = ZombieStateFlags::from_flags(&[ZombieStateFlag::Initialized, ZombieStateFlag::Crawling]).as_int();
    m.library.get().n_add_zombie(28.5, 29.5, 0.0, 4, 0, state, i32::MIN, i32::MIN, 0);
    let tick = |m: &mut ZombiePopulationManager<u32>, host: &mut Host| {
        clock.fetch_add(50, Relaxed);
        m.update_main(host, 1.0, 10.0, &[(0, 0)], 10, Some(&reals)).unwrap();
        m.thread_step();
    };
    for _ in 0..3 {
        tick(&mut m, &mut host);
    }
    assert!(host.created.is_empty());

    m.add_chunk_to_world(3, 3, false);
    for _ in 0..3 {
        tick(&mut m, &mut host);
    }
    assert_eq!(host.created.len(), 1, "{:?}", host.created);
    let (_, id, sq) = host.created[0];
    assert_ne!(id, 0);
    assert_eq!(sq, (28, 29, 0));
    assert_eq!(host.positions, vec![(1, 28.5, 29.5)]);
    assert_eq!(host.crawlers, vec![(1, false)]);

    // `createRealZombieAlways` registered it under its record's id.
    assert_eq!(host.registered, vec![(1, id)]);
    assert!(m.real_zombies().is_live(id));

    // Unload its chunk.
    let info = RealZombieInfo {
        handle: 1u32,
        persistent_id: id,
        x: 28.5,
        y: 29.5,
        z: 0.0,
        dir: IsoDirections::S,
        outfit: 0,
        state: ZombieStateSource { crawling: true, ..Default::default() },
        path_target_x: i32::MIN,
        path_target_y: i32::MIN,
        dead: false,
        reanimated_player: false,
        walking: false,
    };
    m.remove_chunk_from_world(&mut host, 3, 3, &[ChunkZombie { info, level: 0, in_room: false }]);
    assert_eq!(host.removed, vec![1]);
    for _ in 0..3 {
        tick(&mut m, &mut host);
    }
    assert_eq!(host.created.len(), 1);

    m.save();
    assert!(dir.join("w/zpop/zpop_0_0.bin").exists());
    assert!(dir.join("w/zpop/zpop_ids.bin").exists());
    m.stop();
}

/// How long the passes took and the main thread's part of each, how many
/// zombies became real, a fingerprint of where they all are, and the most
/// that became real in one update.
type City = (Vec<(std::time::Duration, std::time::Duration)>, usize, u64, usize);

/// The zombies of a big city nobody sees yet, on their way somewhere: a
/// noise in the middle, and a player who arrives where some of them are.
fn city(count: u32, thread: bool, creation_time: Option<std::time::Duration>) -> City {
    city_dressed(count, thread, creation_time, std::time::Duration::ZERO)
}

/// [`city`], where each new zombie also takes `dressing`.
fn city_dressed(count: u32, thread: bool, creation_time: Option<std::time::Duration>, dressing: std::time::Duration) -> City {
    // Its own folder: the tests run at the same time.
    static CITIES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("popman_city_{}", CITIES.fetch_add(1, Relaxed)));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("w/zpop")).unwrap();
    std::fs::create_dir_all(dir.join("w/chunkdata")).unwrap();
    let clock = Arc::new(AtomicI64::new(1_000_000i64));
    let mut native = Native::new(1234);
    let c = clock.clone();
    native.gs.clock = Arc::new(move || c.load(Relaxed));
    let mut m: ZombiePopulationManager<u32> = ZombiePopulationManager::new(native);
    let n = m.library.get();
    n.mcd_set_game_state_string("Core.GameSaveWorld", "w").unwrap();
    n.mcd_set_game_state_string("GameWindow.GameModeCacheDir", &format!("{}/", dir.display())).unwrap();
    n.mcd_set_game_state_string("SavefileNaming.SUBDIR_CHUNKDATA", "chunkdata").unwrap();
    n.mcd_set_game_state_string("SavefileNaming.SUBDIR_ZPOP", "zpop").unwrap();
    n.mcd_set_game_state_bool("PAUSED", false).unwrap();
    n.mcd_init_meta_grid(0, 0, 4, 4);
    n.mcd_init(0, 0, 4, 4);
    let cfg = ZombieConfig { population_multiplier: 0.0, follow_sound_distance: 50, ..Default::default() };
    m.init((0, 0, 4, 4), &cfg, &["Generic01".to_string()]);
    let mut host = Host { rand: SeqRand(7), created: Vec::new(), positions: Vec::new(), removed: Vec::new(), crawlers: Vec::new(), registered: Vec::new(), next: 0 };
    let mut rand = SeqRand(3);
    for i in 0..count {
        let (mut x, mut y) = (rand.next(1024), rand.next(1024));
        // Out of the player's chunks.
        if x < 160 && y < 160 {
            (x, y) = (x + 200, y + 200);
        }
        let to = if i % 2 == 0 { (rand.next(1024).max(200), rand.next(1024).max(200)) } else { (i32::MIN, i32::MIN) };
        m.library.get().n_add_zombie(x as f32 + 0.5, y as f32 + 0.5, 0.0, 4, 0, ZombieStateFlags::from_flags(&[ZombieStateFlag::Initialized]).as_int(), to.0, to.1, 0);
    }
    // Houses of all kinds: walls, water, solid blocks and open ground.
    for wx in 0..128 {
        for wy in 0..128 {
            let kind = rand.next(8);
            let bits: [u8; 64] = std::array::from_fn(|_| match (kind, rand.next(if kind == 7 { 6 } else { 40 })) {
                (0..4, _) => 0,
                (4, _) => if wx % 5 == 0 { 8 } else { 0 },
                (_, r) => [1, 2, 4, 0].get(r as usize).copied().unwrap_or(0),
            });
            m.library.get().mcd_chunk_update_task(wx, wy, &bits).unwrap();
        }
    }
    let mut times = Vec::new();
    let mut most = 0;
    if thread {
        m.library.run_in_thread();
    }
    m.creation_time = creation_time;
    m.dressed(1, dressing);
    for i in 0..100 {
        clock.fetch_add(100, Relaxed);
        // Said while the thread is at the pass before.
        if i == 50 {
            m.add_world_sound(500, 500, 600, 100, false, true, 1.0);
        }
        if i > 60 && i < 80 {
            for y in 40..56 {
                m.add_chunk_to_world(i, y, false);
            }
        }
        while m.is_pass_running() {
            std::thread::yield_now();
        }
        let before = host.created.len();
        let t = std::time::Instant::now();
        m.update_main(&mut host, 3.0, 10.0 + f64::from(i) * 0.01, &[(2, 2)], 19, Some(&[])).unwrap();
        let main = t.elapsed();
        most = most.max(host.created.len() - before);
        let t = std::time::Instant::now();
        m.begin_pass();
        times.push((t.elapsed(), main));
    }
    m.create_incoming(&mut host, None).unwrap();
    let mut places = std::hash::DefaultHasher::new();
    for z in &m.library.get().zombies {
        (z.x.to_bits(), z.y.to_bits(), z.path_x, z.path_y, z.id).hash(&mut places);
    }
    for r in &host.created {
        r.hash(&mut places);
    }
    m.stop();
    (times, host.created.len(), places.finish(), most)
}

#[test]
#[ignore = "a measurement"]
fn a_city_nobody_sees() {
    let sizes = match std::env::var("VIRTUAL") {
        Ok(n) => vec![n.parse().unwrap()],
        Err(_) => vec![5_000, 20_000, 60_000],
    };
    for thread in [false, true] {
        for &count in &sizes {
            let (times, real, places, _) = city(count, thread, None);
            let mean = times[2..].iter().map(|t| t.0).sum::<std::time::Duration>() / 98;
            println!("{count}, in a thread {thread}: first {:?}, then mean {mean:?}, worst {:?}, main worst {:?}, {real} real, {places:016x}", times[0].0 + times[1].0, times[2..].iter().map(|t| t.0).max().unwrap(), times.iter().map(|t| t.1).max().unwrap());
        }
    }
}

/// The passes in their own thread leave everybody in the same place.
#[test]
fn a_thread_moves_the_same_zombies() {
    let (_, real, places, _) = city(3_000, false, None);
    assert!(real > 0);
    let (_, real2, places2, _) = city(3_000, true, None);
    assert_eq!((real2, places2), (real, places));
}

/// Made real a few at a time, they all end up being so.
#[test]
fn zombies_become_real_little_by_little() {
    use std::time::Duration;
    let (_, real, _, most) = city(3_000, false, None);
    let (_, real2, _, few) = city(3_000, false, Some(Duration::ZERO));
    assert_eq!(real2, real);
    assert!(few < most, "{few} at once, {most} without a limit");
    // Dressing one takes all the time there is, then.
    let hour = Duration::from_secs(3600);
    let (_, real3, _, dressing) = city_dressed(3_000, false, Some(hour), hour);
    assert_eq!((real3, dressing), (real, few));
    let (_, _, _, no_dressing) = city(3_000, false, Some(hour));
    assert_eq!(no_dressing, most);
}
