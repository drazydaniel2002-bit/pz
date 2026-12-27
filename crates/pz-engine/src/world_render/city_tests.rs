//! A synthetic city: what a frame costs in the middle of streets full of
//! buildings, standing still, walking and driving, and a fingerprint of
//! what was loaded and drawn, so that an optimisation can be shown to
//! change nothing.
//!
//! No game files: two cells (512 x 256 squares) of hand-built blocks, each
//! a street with pavements around a building of three to six storeys with
//! rooms, windows, doors, lamps and furniture, written as `.lotheader` and
//! `.lotpack` files and loaded by the real streamer. Run the measurements
//! with
//! `cargo test --release -p pz-engine city_ -- --ignored --nocapture`.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use pz_core::thumbnail::stbi_write_png;
use pz_lua_api::bind_world::{set_cell, set_meta_grid, with_world};
use pz_world::meta_grid::{CreateParams, IsoMetaGrid, WorldGenBounds};
use pz_world::streamer::ChunkStreamer;
use pz_world::{IsoCell, IsoSpriteManager, ObjectTables, SpriteTables};
use pz_world_render::{ClimateInput, PlayerRenderInput};

use super::*;
use crate::horde_tests::{Horde, FLAGS, OBJECT_TYPES};
use crate::sim::FrameSim;

/// Squares of a block: a street six wide, pavements and one building.
const BLOCK: i32 = 32;
const STREET: i32 = 6;
const PAVEMENT: i32 = 2;
/// The building's side: 24 squares, rooms of six by six.
const HOUSE: i32 = BLOCK - STREET - PAVEMENT;
const ROOM: i32 = 6;
const CELLS: i32 = 2;

/// The city's tiles: name suffix, flags, properties and object type.
const TILES: &[(&str, &str, &str, &str)] = &[
    ("floor", "solidfloor", "", ""),
    ("street", "solidfloor exterior", "", ""),
    ("pavement", "solidfloor exterior", "", ""),
    ("line", "FloorOverlay", "", ""),
    ("wall_n", "collideN cutN WallN", "", "wall"),
    ("wall_w", "collideW cutW WallW", "", "wall"),
    ("wall_nw", "collideN cutN collideW cutW WallNW", "", "wall"),
    ("frame_n", "cutN WindowN", "WindowN", ""),
    ("frame_w", "cutW WindowW", "WindowW", ""),
    ("window_n", "windowN", "", "windowFN"),
    ("window_w", "windowW", "", "windowFW"),
    ("arch_n", "cutN DoorWallN", "DoorWallN", ""),
    ("arch_w", "cutW DoorWallW", "DoorWallW", ""),
    ("door_n", "doorN", "", "doorN"),
    ("door_w", "doorW", "", "doorW"),
    ("switch", "", "", "lightswitch"),
    ("table", "solidtrans", "", ""),
    ("chair", "", "", ""),
    ("shelf", "solidtrans", "", ""),
    ("bed", "solidtrans", "", ""),
    ("poster_n", "WallOverlay attachedN", "", ""),
    ("poster_w", "WallOverlay attachedW", "", ""),
    ("rubbish", "", "", ""),
    ("tree", "", "tree", "tree"),
    ("lamp", "", "", ""),
    ("roof", "solidfloor exterior", "", ""),
];

fn tile(name: &str) -> i32 {
    TILES.iter().position(|t| t.0 == name).unwrap() as i32
}

/// A fixed scramble of a place, for furniture that is not all the same.
fn dice(x: i32, y: i32, z: i32) -> u32 {
    let mut h = (x as u32).wrapping_mul(0x9E37_79B1) ^ (y as u32).wrapping_mul(0x85EB_CA77) ^ (z as u32).wrapping_mul(0xC2B2_AE3D);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2545_F491);
    h ^ (h >> 13)
}

/// `CITY_ZOMBIES`: the map's zombie intensity, 0 without it.
fn zombies() -> u8 {
    std::env::var("CITY_ZOMBIES").map_or(0, |n| n.parse().unwrap())
}

/// Storeys of the building of the block at `(bx, by)`.
fn storeys(bx: i32, by: i32) -> i32 {
    3 + (dice(bx, by, 7) % 4) as i32
}

/// The tiles of a square of the city, and the room it is in (cell-wide
/// numbering is [`write_header`]'s).
fn square_tiles(x: i32, y: i32, z: i32, out: &mut Vec<i32>) {
    out.clear();
    let (bx, by) = (x.div_euclid(BLOCK), y.div_euclid(BLOCK));
    let (lx, ly) = (x.rem_euclid(BLOCK) - STREET - PAVEMENT, y.rem_euclid(BLOCK) - STREET - PAVEMENT);
    let d = dice(x, y, z);
    let top = storeys(bx, by);
    if lx < 0 || ly < 0 {
        if z != 0 {
            // The walls that close the building on the far side need no
            // square here: each building starts at its own north-west.
            return;
        }
        let street = lx < -PAVEMENT || ly < -PAVEMENT;
        out.push(tile(if street { "street" } else { "pavement" }));
        if street && (lx == -PAVEMENT - STREET / 2 || ly == -PAVEMENT - STREET / 2) {
            out.push(tile("line"));
        }
        if !street && d % 17 == 0 {
            out.push(tile("tree"));
        } else if !street && d % 23 == 0 {
            out.push(tile("lamp"));
        } else if d % 9 == 0 {
            out.push(tile("rubbish"));
        }
        return;
    }
    if z == top {
        out.push(tile("roof"));
        return;
    }
    if z > top {
        return;
    }
    out.push(tile("floor"));
    let outer = lx == 0 || ly == 0;
    let (north, west) = (ly % ROOM == 0, lx % ROOM == 0);
    let middle = |v: i32| v % ROOM == ROOM / 2;
    match (north, west) {
        (true, true) => out.push(tile("wall_nw")),
        (true, false) if middle(lx) && outer && z > 0 => out.extend([tile("frame_n"), tile("window_n")]),
        (true, false) if middle(lx) => out.extend([tile("arch_n"), tile("door_n")]),
        (true, false) => out.push(tile("wall_n")),
        (false, true) if middle(ly) && outer && z > 0 => out.extend([tile("frame_w"), tile("window_w")]),
        (false, true) if middle(ly) => out.extend([tile("arch_w"), tile("door_w")]),
        (false, true) => out.push(tile("wall_w")),
        _ => {}
    }
    if north && !west && !middle(lx) && d % 3 == 0 {
        out.push(tile("poster_n"));
    }
    if west && !north && !middle(ly) && d % 3 == 0 {
        out.push(tile("poster_w"));
    }
    if (lx % ROOM, ly % ROOM) == (1, 1) {
        out.push(tile("switch"));
    } else if !north && !west {
        match d % 8 {
            0 => out.push(tile("table")),
            1 => out.push(tile("chair")),
            2 => out.push(tile("shelf")),
            3 => out.push(tile("bed")),
            _ => {}
        }
    }
}

fn ints(v: &mut Vec<u8>, xs: &[i32]) {
    for x in xs {
        v.extend(x.to_le_bytes());
    }
}

/// The highest level any building reaches, its roof included.
const TOP: i32 = 6;

fn write_city(root: &Path) {
    let dir = root.join("media/maps/City");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("map.info"), "title=City\nfixed2x=true\n").unwrap();
    if zombies() > 0 {
        // Zombies are only read where the next cell down and right is there.
        let mut h = b"LOTH".to_vec();
        ints(&mut h, &[1, 0, 8, 8, 0, 0, 0, 0]);
        h.extend([0; 1024]);
        std::fs::write(dir.join(format!("{}_1.lotheader", CELLS - 1)), h).unwrap();
    }
    for cx in 0..CELLS {
        let mut rooms = Vec::new();
        let mut buildings = Vec::new();
        let mut count = 0;
        for by in 0..256 / BLOCK {
            for bx in 0..256 / BLOCK {
                let (gx, z1) = (cx * 256 / BLOCK + bx, storeys(cx * 256 / BLOCK + bx, by));
                let first = count;
                for z in 0..z1 {
                    for ry in 0..HOUSE / ROOM {
                        for rx in 0..HOUSE / ROOM {
                            let x = bx * BLOCK + STREET + PAVEMENT + rx * ROOM;
                            let y = by * BLOCK + STREET + PAVEMENT + ry * ROOM;
                            rooms.extend(format!("room{}\n", dice(gx * 8 + rx, by * 8 + ry, z) % 5).bytes());
                            // One rectangle and one light switch (type 7).
                            ints(&mut rooms, &[z, 1, x, y, ROOM, ROOM, 1, 7, x + 1, y + 1]);
                            count += 1;
                        }
                    }
                }
                ints(&mut buildings, &[count - first]);
                ints(&mut buildings, &(first..count).collect::<Vec<_>>());
            }
        }
        let mut h = b"LOTH".to_vec();
        ints(&mut h, &[1, TILES.len() as i32]);
        for i in 0..TILES.len() {
            h.extend(format!("city_01_{i}\n").bytes());
        }
        ints(&mut h, &[8, 8, 0, TOP]);
        ints(&mut h, &[count]);
        h.extend(rooms);
        ints(&mut h, &[256 / BLOCK * (256 / BLOCK)]);
        h.extend(buildings);
        h.extend(std::iter::repeat_n(zombies(), 1024));
        std::fs::write(dir.join(format!("{cx}_0.lotheader")), h).unwrap();

        let mut p = b"LOTP".to_vec();
        ints(&mut p, &[1, 0]);
        let mut bodies: Vec<u8> = Vec::new();
        let start = 8 + 4 + 1024 * 8;
        let mut tiles = Vec::new();
        for wx in 0..32 {
            for wy in 0..32 {
                ints(&mut p, &[(start + bodies.len()) as i32, 0]);
                let mut skip = 0;
                for z in 0..=TOP {
                    for x in 0..8 {
                        for y in 0..8 {
                            square_tiles(cx * 256 + wx * 8 + x, wy * 8 + y, z, &mut tiles);
                            if tiles.is_empty() {
                                skip += 1;
                                continue;
                            }
                            if skip > 0 {
                                ints(&mut bodies, &[-1, skip]);
                                skip = 0;
                            }
                            ints(&mut bodies, &[tiles.len() as i32 + 1, -1]);
                            ints(&mut bodies, &tiles);
                        }
                    }
                }
                if skip > 0 {
                    ints(&mut bodies, &[-1, skip]);
                }
            }
        }
        p.extend(bodies);
        std::fs::write(dir.join(format!("world_{cx}_0.lotpack")), p).unwrap();
    }
    // The depth sheets the renderer cannot draw without.
    let depth = root.join("media/depthmaps");
    std::fs::create_dir_all(&depth).unwrap();
    let columns = pz_render::tile_depth::TileDepthPreset::MAX;
    for (name, w) in [("DEPTH_preset_depthmaps_01", columns * 128), ("DEPTH_whole_tile", 128), ("DEPTH_billboard", 128), ("SEAMS_01", 1024)] {
        let png = stbi_write_png(&vec![128u8; w * 256 * 4], w, 256, 4, false);
        std::fs::write(depth.join(format!("{name}.png")), png).unwrap();
    }
}

fn city_sprites() -> IsoSpriteManager {
    let words = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
    let flags = format!("{FLAGS} WallNW");
    let tables = SpriteTables::new(words(&flags), words(OBJECT_TYPES), words("North West")).unwrap();
    let mut manager = IsoSpriteManager::new(tables);
    let mut names = pz_world::sprite::PropertyValueMap::default();
    for name in ["WindowN", "WindowW", "DoorWallN", "DoorWallW", "WallSE", "tree", "lightR", "lightG", "lightB", "ItemHeight", "Surface", "Bush", "forceLocked"] {
        names.entry(name).push(String::new());
    }
    names.entry("tree").push("2".into());
    for f in words(&flags) {
        names.entry(&f).push(String::new());
    }
    manager.generate_alias_map(names, &[]).unwrap();
    let (tables, alias) = (manager.tables.clone(), manager.alias.clone());
    for (i, (what, flags, props, ty)) in TILES.iter().enumerate() {
        let name = format!("city_01_{i}");
        let s = manager.add_sprite(&name, 500 + i as i32);
        let sprite = &mut manager.sprites[s];
        sprite.name = Some(name);
        sprite.tileset_name = Some("city_01".into());
        sprite.tile_sheet_index = i as i32;
        for f in words(flags) {
            sprite.properties.set(&tables, &alias, &f, "", true);
        }
        for p in words(props) {
            sprite.properties.set(&tables, &alias, &p, if p == "tree" { "2" } else { "" }, true);
        }
        sprite.cut_n = flags.contains("cutN");
        sprite.cut_w = flags.contains("cutW");
        sprite.solidfloor = flags.contains("solidfloor");
        sprite.solid_trans = flags.contains("solidtrans");
        sprite.render_layer = u8::from(sprite.solidfloor || *what == "line");
        if !ty.is_empty() {
            sprite.tile_type = tables.object_type_from_string(ty);
        }
    }
    manager
}

pub(crate) struct City {
    horde: Horde,
    /// Time as the renderer reads it, one sixtieth of a second a frame.
    ticks: i64,
    out: Vec<DrawCmd>,
    /// Whether a frame runs `IngameState.UpdateStuff`'s world systems too.
    stuff: bool,
}

/// What a frame took.
#[derive(Clone, Copy, Default)]
struct FrameTime {
    /// Sounds, hearths, population, path finding, flies.
    stuff: Duration,
    /// Moving the chunk map and loading its chunks.
    stream: Duration,
    /// The rest of the simulation.
    update: Duration,
    /// Recording the frame.
    render: Duration,
    commands: usize,
}

impl FrameTime {
    fn total(&self) -> Duration {
        self.stuff + self.stream + self.update + self.render
    }
}

impl City {
    /// The city with one player at `(x, y)` and every chunk around loaded.
    pub(crate) fn new(x: f32, y: f32) -> Self {
        let mut horde = Horde::new(0);
        let dir = horde.dir.clone();
        write_city(&dir);
        let mut fs = pz_fs::GameFs::new(&dir);
        fs.set_cache_dir(&dir);
        struct Zero;
        impl pz_world::GameRand for Zero {
            fn next(&mut self, _: i32) -> i32 {
                0
            }
        }
        let meta = IsoMetaGrid::create(
            &fs,
            CreateParams { game_map: "City", world_gen: WorldGenBounds::default(), rand: &mut Zero, voronois: Vec::new() },
        )
        .unwrap();
        assert!(meta.buildings.len() as i32 >= 64 * CELLS, "{}", meta.buildings.len());
        let world = &mut horde.world;
        world.sprites = Some(Rc::new(RefCell::new(city_sprites())));
        world.object_tables = Some(ObjectTables::new(vec![1; 8], vec![(0, 0)]).unwrap());
        world.save_tables = Some(pz_world::save::SaveTables { factory: vec![(0, "IsoObject".into())], blood_body_parts: 18, character_stats: Vec::new() });
        world.door_tables = Some(Rc::new(pz_world::square_mutation::DoorTables { x_offset: [[[0; 4]; 2]; 2], y_offset: [[[0; 4]; 2]; 2] }));
        world.regions = Some(Rc::new(RefCell::new(IsoRegions::new(19))));
        world.pathfind = Some(pz_pathfind::host::PathHost::new(pz_pathfind::service::PathfindService::new(meta.min_x, meta.min_y, meta.width, meta.height, false)));
        let width = pz_world::streamer::calc_chunk_width(1920, 1080);
        world.streamer = Some(ChunkStreamer::new(1, width));
        world.streamer.as_mut().unwrap().set_deferred_world_activation(true);
        set_meta_grid(Some(meta));
        set_cell(Some(IsoCell::default()));
        with_world(|w| {
            w.regions = world.regions.clone();
            w.geometry.pathfind = world.pathfind.as_ref().map(|p| p.service().square_changes());
        });
        world.install_floor_world().unwrap();
        {
            let shared = pz_lua_api::bind_render::textures();
            let mut textures = shared.borrow_mut();
            for i in 0..TILES.len() {
                let name = format!("city_01_{i}");
                let mut t = textures.texture_from_pixels(&name, 4, 4, vec![200; 64], 0);
                (t.width, t.height) = (128, 256);
                textures.share(&name, t);
            }
        }
        let mut city = City { horde, ticks: 0, out: Vec::new(), stuff: false };
        city.place(x, y);
        let (wx, wy) = ((x / 8.0) as i32, (y / 8.0) as i32);
        let world = &mut city.horde.world;
        world.with_stream(|s, cell, ctx| {
            s.stage_initial_world(wx, wy, cell, ctx);
            s.process_all_load_grid_square(cell, ctx);
            s.chunk_map_update(0, cell, ctx);
        });
        world.activate_streamed_chunks(&mut city.horde.lua).unwrap();
        world.hand_off_events();
        city
    }

    /// The threads and the frame's shares of the game, and a second for it
    /// to settle.
    fn as_the_game(&mut self) {
        // The light in its own thread. `CITY_LIGHT=frame` works it out within
        // each frame.
        if std::env::var_os("CITY_LIGHT").is_none() {
            self.horde.world.render.borrow_mut().as_mut().unwrap().lighting.run_in_thread();
        }
        self.horde.world.streamer_time = Some(Duration::from_millis(3));
        // And saving what is left behind, from another thread. `CITY_SAVE=wait`
        // writes it within each frame, `CITY_SAVE=no` leaves it out.
        let save = std::env::var("CITY_SAVE").unwrap_or_default();
        pz_lua_api::bind_core::shared_core().borrow_mut().set_no_save(save == "no");
        let world = &mut self.horde.world;
        if save.is_empty() {
            world.save_in_background();
            world.streamer.as_mut().unwrap().write_with(world.files.clone().unwrap());
        }
        // `CITY_AHEAD=no` builds each row of the map once it is asked for.
        if std::env::var_os("CITY_AHEAD").is_none() {
            world.streamer.as_mut().unwrap().look_ahead().unwrap();
        }
        world.pathfind.as_mut().unwrap().service_mut().run_in_thread();
        self.start_stuff();
        for _ in 0..60 {
            self.frame(0.0, 0.0);
        }
    }

    fn place(&mut self, x: f32, y: f32) {
        let player = pz_lua_api::bind_players::player(0).unwrap();
        let mut p = player.borrow_mut();
        (p.vars.last_x, p.vars.last_y) = (p.vars.x, p.vars.y);
        (p.vars.x, p.vars.y) = (x, y);
        p.path.current_square = Some((x as i32, y as i32, 0));
    }

    fn position(&self) -> (f32, f32) {
        let p = pz_lua_api::bind_players::player(0).unwrap();
        let p = p.borrow();
        (p.vars.x, p.vars.y)
    }

    fn frame(&mut self, dx: f32, dy: f32) -> FrameTime {
        let (x, y) = self.position();
        self.place(x + dx, y + dy);
        self.ticks += 1;
        let mut time = FrameTime::default();
        if self.stuff {
            let t = Instant::now();
            self.update_stuff();
            time.stuff = t.elapsed();
        }
        let Horde { world, lua, .. } = &mut self.horde;
        let t = Instant::now();
        world.process_chunk_pos(lua);
        time.stream = t.elapsed();
        let sim = FrameSim::capture();
        let t = Instant::now();
        world.update(lua, &sim).unwrap();
        time.update = t.elapsed();
        self.place(x + dx, y + dy);
        time.render = self.render();
        time.commands = self.out.len();
        time
    }

    /// The population `IngameState` starts with, of a map without zombies.
    fn start_stuff(&mut self) {
        let world = &mut self.horde.world;
        let config = pz_sandbox::ZombieConfig {
            population_multiplier: 1.0,
            population_start_multiplier: 1.0,
            population_peak_multiplier: 1.0,
            population_peak_day: 28,
            ..Default::default()
        };
        let mut state = pz_world_popman::world::save_game_state(&self.horde.dir.join("Saves/Sandbox/city"));
        state.zombies_disabled = zombies() == 0;
        state.no_save = true;
        world.population = with_world(|w| {
            Some(pz_world_popman::WorldPopulation::init_with_spawn_origins(
                pz_popman::native::Native::new(1),
                w.meta_grid.as_ref().unwrap(),
                &state,
                &config,
                &[],
                &[],
            ))
        });
        if zombies() > 0 {
            let chars = pz_lua_api::bind_characters::shared_characters();
            let mut chars = chars.borrow_mut();
            chars.add_surname("Doe");
            chars.add_female_forename("Jane");
            chars.add_male_forename("John");
            drop(chars);
            // As if they had come in with the population already there.
            let sprites = world.sprites.clone().unwrap();
            with_world(|w| {
                let (cell, meta) = (w.cell.as_ref().unwrap(), w.meta_grid.as_ref().unwrap());
                for &(wx, wy) in cell.chunks.keys() {
                    world.population.as_mut().unwrap().add_chunk_to_world(cell, meta, &sprites.borrow(), wx, wy);
                }
            });
        }
        // As the game.
        if let Some(p) = world.population.as_mut() {
            p.run_in_thread();
            p.manager.creation_time = Some(crate::iso_world::ZOMBIE_CREATION_TIME);
        }
        world.start_population(&FrameSim::capture());
        if zombies() > 0 {
            assert!(world.errors.is_empty(), "{:?}", world.errors);
        }
        self.stuff = true;
    }

    /// `IngameState.UpdateStuff`'s systems of the world.
    fn update_stuff(&mut self) {
        let world = &mut self.horde.world;
        let sim = FrameSim::capture();
        world.update_world_sounds(2);
        world.update_hearths(&sim);
        world.update_meta(&sim);
        world.update_population(&sim).unwrap();
        world.update_pathfinding();
        world.update_flies_sound(&sim, 3, false);
        pz_lua_api::loot_respawn::update_from_sandbox(&mut self.horde.lua.thread);
    }

    fn render(&mut self) -> Duration {
        let (x, y) = self.position();
        let Horde { world, lua, .. } = &mut self.horde;
        let s = world.streamer.as_ref().unwrap();
        let m = s.chunk_map(0);
        let mut view = RenderView {
            player: 0,
            x,
            y,
            z: 0.0,
            dir: IsoDirections::E,
            chunk_map: (m.world_x - s.width / 2, m.world_y - s.width / 2, s.width),
            width: 1920,
            height: 1080,
            split_view: None,
            zoom: 1.5,
            climate: ClimateSettings {
                climate: ClimateInput {
                    global_light_exterior: [1.0; 4],
                    global_light_interior: [1.0; 4],
                    ambient: 0.8,
                    day_light_strength: 0.8,
                    night_strength: 0.2,
                    desaturation: 0.0,
                    view_distance: 20.0,
                    fog_intensity: 0.0,
                    moon_float: 0.0,
                    game_night: 0.0,
                    night_darkness: 3,
                    weather_shader: false,
                    last_stand: false,
                },
                players: [PlayerRenderInput::default(); MAX_PLAYERS],
            },
            screen: ScreenParams::default(),
            right_click_pan: (0.0, 0.0),
            aiming: false,
            mouse: None,
            tick: self.ticks,
            multiplier: 1.0,
        };
        self.out.clear();
        let fs = lua.fs.clone();
        let textures = pz_lua_api::bind_render::textures();
        if let Some(r) = world.render.borrow_mut().as_mut() {
            r.fixed_nanos = Some(self.ticks as u64 * 16_666_667);
        }
        let t = Instant::now();
        world.render(&mut view, &mut fs.borrow_mut(), &textures, &mut self.out).unwrap();
        let took = t.elapsed();
        assert!(!world.render.borrow().as_ref().unwrap().lighting_error);
        took
    }

    /// Loaded squares and objects.
    fn size(&self) -> (usize, usize, usize) {
        with_world(|w| {
            let cell = w.cell.as_ref().unwrap();
            let (mut squares, mut objects) = (0, 0);
            for c in cell.chunks.values() {
                for s in c.squares() {
                    squares += 1;
                    objects += s.borrow().objects.len();
                }
            }
            (cell.chunks.len(), squares, objects)
        })
    }

    /// The light has every square as it is now, though of the chunks around
    /// one that comes only the edges are looked at again.
    fn assert_light_squares(&self) {
        let sprites = self.horde.world.sprites.as_ref().unwrap().borrow();
        let render = self.horde.world.render.borrow();
        with_world(|w| {
            let view = WorldView { cell: w.cell.as_ref().unwrap(), meta: w.meta_grid.as_ref().unwrap(), sprites: &sprites };
            let stale = render.as_ref().unwrap().lighting.stale_square(&view, &NoWorldHooks).unwrap();
            assert!(stale.is_none(), "{stale:?}");
        })
    }

    /// Everything the frame drew, and the light it was drawn with. The
    /// textures it frees come in no particular order.
    fn fingerprint(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        #[allow(deprecated)]
        let hash = |text: &str| {
            let mut h = std::hash::SipHasher::new();
            text.hash(&mut h);
            h.finish()
        };
        let (mut frees, rest): (Vec<_>, Vec<_>) = self.out.iter().partition(|c| matches!(c, DrawCmd::ChunkFree(_)));
        frees.sort_by_key(|c| format!("{c:?}"));
        let lines: Vec<String> = frees.into_iter().chain(rest).map(|c| format!("{c:?}")).collect();
        // `CITY_DUMP`: a line per command, to compare two builds.
        if let Some(path) = std::env::var_os("CITY_DUMP") {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap();
            for l in &lines {
                writeln!(f, "{} {:016x} {}", self.ticks, hash(l), l.chars().take(240).collect::<String>()).unwrap();
            }
        }
        hash(&lines.join("\n"))
    }
}

fn report(name: &str, times: &mut [FrameTime]) {
    let ms = |d: Duration| d.as_secs_f64() * 1e3;
    let n = times.len() as u32;
    let mean = |f: fn(&FrameTime) -> Duration| ms(times.iter().map(f).sum::<Duration>() / n);
    let (stuff, stream, update, render) = (mean(|t| t.stuff), mean(|t| t.stream), mean(|t| t.update), mean(|t| t.render));
    let commands = times.iter().map(|t| t.commands).sum::<usize>() / times.len();
    times.sort_by_key(|t| std::cmp::Reverse(t.total()));
    let worst = times[0];
    println!(
        "print {name}: mean {:.2} ms (systems {stuff:.2}, loading {stream:.2}, update {update:.2}, drawing {render:.2}), 1 % slowest {:.2}, worst {:.2} (systems {:.2}, loading {:.2}, update {:.2}, drawing {:.2}), {commands} commands",
        stuff + stream + update + render,
        ms(times[times.len() / 100].total()),
        ms(worst.total()),
        ms(worst.stuff),
        ms(worst.stream),
        ms(worst.update),
        ms(worst.render),
    );
}

#[test]
#[ignore = "a measurement"]
fn city_measure() {
    let t = Instant::now();
    let mut city = City::new(180.0, 130.0);
    let (chunks, squares, objects) = city.size();
    println!("print loaded {chunks} chunks, {squares} squares, {objects} objects in {:?}", t.elapsed());
    let t = Instant::now();
    city.frame(0.0, 0.0);
    println!("print first frame {:?}", t.elapsed());
    city.as_the_game();
    for (name, speed, frames) in [("standing", 0.0, 120), ("running", 0.09, 300), ("driving", 0.4, 300)] {
        let mut times: Vec<FrameTime> = (0..frames).map(|_| city.frame(speed, 0.0)).collect();
        if std::env::var_os("CITY_TRACE").is_some() {
            for (i, t) in times.iter().enumerate() {
                println!("trace {name} {i} {:?} {:?} {:?} {:?}", t.stuff, t.stream, t.update, t.render);
            }
        }
        report(name, &mut times);
        if zombies() > 0 {
            println!("print {name}: {} zombies", city.horde.world.zombies.len());
        }
    }
}

/// A shot in the middle of a full city (`CITY_ZOMBIES`): everybody who
/// hears it looks for a way there through the streets.
#[test]
#[ignore = "a measurement"]
fn city_shot() {
    use pz_lua_api::bind_zombie::{emit_world_sound, NoiseKind};
    let mut city = City::new(180.0, 130.0);
    city.frame(0.0, 0.0);
    city.as_the_game();
    for second in 0..10 {
        // As the shots of a real fight.
        if second % 3 == 0 {
            let request = pz_characters::character::context::WorldSoundRequest {
                source: None, x: 180, y: 130, z: 0, radius: 80, volume: 80, stress_humans: false, zombie_ignore_dist: 0.0, stress_mod: 1.0,
            };
            emit_world_sound(&mut city.horde.lua.thread, request, pz_kahlua::Value::Nil, NoiseKind::Once).unwrap();
        }
        let mut times: Vec<FrameTime> = (0..60).map(|_| city.frame(0.0, 0.0)).collect();
        report(&format!("second {second}"), &mut times);
        let near = |d: f32| city.horde.world.zombies.iter().filter(|z| (z.vars.x - 180.0).hypot(z.vars.y - 130.0) < d).count();
        println!("print {} zombies, {} within 40, {} within 15", city.horde.world.zombies.len(), near(40.0), near(15.0));
    }
}

/// The whole map around the player, as when a game starts.
#[test]
#[ignore = "a measurement"]
fn city_load() {
    let t = Instant::now();
    let city = City::new(180.0, 130.0);
    println!("print loaded {:?} in {:?}", city.size(), t.elapsed());
}

/// Driving alone, for a profiler to collect in [`City::frame`]: it is much
/// slower there, and so is given longer to load. `CITY_SPEED=0` stands
/// still.
#[test]
#[ignore = "a measurement"]
fn city_drive() {
    let speed = std::env::var("CITY_SPEED").map_or(0.4, |s| s.parse().unwrap());
    let mut city = City::new(180.0, 130.0);
    city.horde.world.streamer_time = Some(Duration::from_millis(150));
    pz_lua_api::bind_core::shared_core().borrow_mut().set_no_save(true);
    city.frame(0.0, 0.0);
    city.horde.world.render.borrow_mut().as_mut().unwrap().lighting.run_in_thread();
    city.start_stuff();
    let mut times: Vec<FrameTime> = (0..160).map(|_| city.frame(speed, 0.0)).skip(40).collect();
    report("driving", &mut times);
    println!("print {} zombies", city.horde.world.zombies.len());
}

/// The same walk draws the same frames.
#[test]
#[ignore = "slow: prints the fingerprint of a walk"]
fn city_fingerprint() {
    let mut city = City::new(180.0, 130.0);
    let mut prints = Vec::new();
    for (speed, frames) in [(0.0, 20), (0.09, 60), (0.4, 60)] {
        for i in 0..frames {
            city.frame(speed, 0.0);
            if i % 10 == 9 {
                prints.push(city.fingerprint());
            }
        }
    }
    println!("huella {prints:016x?}");
    city.assert_light_squares();
}

/// The way to the player through the streets and the rooms, looked for by
/// zombies all around.
#[test]
#[ignore = "a measurement"]
fn city_paths() {
    use pz_pathfind::mover::{MoverClass, MoverId, MoverSnapshot};
    use std::hash::{Hash, Hasher};
    let mut city = City::new(180.0, 130.0);
    city.start_stuff();
    for _ in 0..60 {
        city.frame(0.0, 0.0);
    }
    let service = city.horde.world.pathfind.as_mut().unwrap().service_mut();
    let t = Instant::now();
    while service.has_thread_work() {
        service.update_thread();
    }
    println!("print the map in {:?}", t.elapsed());
    // The corner of a room of the nearest building, and a square of the
    // floor with nothing on it.
    let corner = |v: f32| (v / BLOCK as f32).round() as i32 * BLOCK + STREET + PAVEMENT + ROOM;
    let (rx, ry) = (corner(180.0), corner(130.0));
    let free = |z: i32| {
        let (x, y) = (1..ROOM)
            .flat_map(|y| (1..ROOM).map(move |x| (rx + x, ry + y)))
            .find(|&(x, y)| (x, y) != (rx + 1, ry + 1) && dice(x, y, z) % 8 > 3)
            .unwrap();
        (x as f32 + 0.5, y as f32 + 0.5, z as f32)
    };
    for (name, target) in [("in the street", (180.5, 130.5, 0.0)), ("in a room", free(0)), ("where there is no way", free(2))] {
        for reach in [15.0f32, 40.0, 70.0] {
            let (mut found, mut times) = (0, Vec::new());
            let mut paths = std::hash::DefaultHasher::new();
            for i in 0..60 {
                let a = i as f32 * 2.399_963;
                let r = reach * (0.7 + 0.3 * (i as f32 / 60.0));
                let start = (target.0 + r * a.cos(), target.1 + r * a.sin(), 0.0);
                let mover = MoverSnapshot {
                    id: MoverId(1000 + i),
                    class: MoverClass::Zombie,
                    is_npc: false,
                    can_crawl: false,
                    crawling: false,
                    ignore_crawl_cost: false,
                    can_thump: true,
                    can_climb_fences: true,
                    can_climb_tall_fences: false,
                    avoid_farming_plants: false,
                    has_target: true,
                    can_bend: false,
                    queue: 2,
                };
                let id = service.add_request(pz_pathfind::service::FinderId(i), mover, start, target, &[]);
                let t = Instant::now();
                service.update_thread();
                times.push(t.elapsed());
                let path = &service.request(id).unwrap().path;
                found += usize::from(path.len() > 1);
                for n in &path.nodes {
                    (n.x.to_bits(), n.y.to_bits(), n.z.to_bits(), n.flags).hash(&mut paths);
                }
            }
            times.sort_unstable();
            let mean = times.iter().sum::<Duration>() / times.len() as u32;
            println!("print {name}, {reach} squares away: mean {mean:?}, worst {:?}, {found} of 60 found, {:016x}", times.last().unwrap(), paths.finish());
        }
    }
}
