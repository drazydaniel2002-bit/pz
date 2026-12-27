//! Desktop client entry point (`zombie.gameStates.MainScreenState.main` /
//! `GameWindow`).
//!
//! `--headless-frames N` runs the boot sequence and N main-menu frames
//! without a window and prints Lua errors and UI statistics; it is the
//! menu development harness. The PNG path also renders through the GPU.
//!
//! `--new-game <name>` / `--load-game <mode>/<name>` skip the main menu:
//! they set `Core.gameMode` / `gameSaveWorld` (and for a new game
//! `createWorld` and the player setup) as the menu's Lua does, then go
//! through `LoadingQueueState` and `GameLoadingState` into `IngameState`.
//! The save lives under `<cache dir>/Saves`. `--game-mode` (default
//! `Sandbox`), `--map` (default `Muldraugh, KY`), `--spawn x,y,z` (default:
//! a point of the map's `spawnpoints.lua`) and `--seed` shape a new game.
//! With `--headless-frames N` (and optionally `--png`) the frames run
//! without a window.
//!
//! `--frame-gen N` shows N images for each frame of the world drawn (the
//! ones between are generated), `--world-scale PERCENT` draws the world
//! small and enlarges it, `--dlss QUALITY` does so with NVIDIA's DLSS where
//! there is an RTX card (and the build has it), `--show-fps` puts the frame
//! rate in the window title and `--fullscreen` covers the monitor without a
//! border.
//! `--size WIDTHxHEIGHT`, `--vsync on|off` and `--max-fps N` (0: no limit)
//! replace what the game's own options say.

mod install;
mod main_screen;

use std::path::{Path, PathBuf};

/// The game asks for memory many thousands of times a second, from many
/// threads; the system's allocator, above all the one of Windows, is slower.
#[global_allocator]
static MEMORY: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn write_png(path: &Path, width: u32, height: u32, rgba: &[u8]) -> Result<(), png::EncodingError> {
    let file = std::fs::File::create(path)?;
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(rgba)?;
    writer.finish()
}

fn usage_error(message: &str) -> ! {
    eprintln!("{message}");
    std::process::exit(2);
}

fn option_value(args: &mut impl Iterator<Item = String>, name: &str) -> String {
    args.next()
        .filter(|value| (name == "--seed" || !value.is_empty()) && !value.starts_with("--"))
        .unwrap_or_else(|| usage_error(&format!("{name} requires a value")))
}

fn parse_spawn(value: &str) -> Option<(i32, i32, i32)> {
    let mut coordinates = value.split(',');
    let x = coordinates.next()?.trim().parse().ok()?;
    let y = coordinates.next()?.trim().parse().ok()?;
    let z = coordinates.next()?.trim().parse().ok()?;
    coordinates.next().is_none().then_some((x, y, z))
}

fn parse_size(value: &str) -> Option<(u32, u32)> {
    let (width, height) = value.split_once('x')?;
    let (width, height) = (width.parse().ok()?, height.parse().ok()?);
    ((640..=16384).contains(&width) && (480..=16384).contains(&height)).then_some((width, height))
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mut game_dir = None;
    let mut headless_frames = None;
    let mut cache_dir = None;
    let mut png_out: Option<PathBuf> = None;
    let mut new_game: Option<String> = None;
    let mut load_game: Option<String> = None;
    let mut game_mode = "Sandbox".to_string();
    let mut map = "Muldraugh, KY".to_string();
    let mut spawn = None;
    let mut seed = String::new();
    let mut display = pz_engine::game_window::Display::default();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--new-game" => new_game = Some(option_value(&mut args, &a)),
            "--load-game" => load_game = Some(option_value(&mut args, &a)),
            "--game-mode" => game_mode = option_value(&mut args, &a),
            "--map" => map = option_value(&mut args, &a),
            "--seed" => seed = args.next().unwrap_or_default(),
            "--spawn" => {
                let value = option_value(&mut args, &a);
                spawn = Some(parse_spawn(&value).unwrap_or_else(|| usage_error("--spawn takes x,y,z")));
            }
            "--game-dir" => game_dir = Some(PathBuf::from(option_value(&mut args, &a))),
            "--png" => png_out = Some(PathBuf::from(option_value(&mut args, &a))),
            "--cache-dir" => cache_dir = Some(PathBuf::from(option_value(&mut args, &a))),
            "--headless-frames" => {
                let value = option_value(&mut args, &a);
                headless_frames = Some(value.parse::<u32>()
                    .unwrap_or_else(|_| usage_error("--headless-frames takes a nonnegative integer")));
            }
            "--frame-gen" => {
                let value = option_value(&mut args, &a);
                display.images_per_frame = (value != "auto").then(|| {
                    value.parse().ok().filter(|n| (1..=pz_engine::game_window::MAX_IMAGES_PER_FRAME).contains(n))
                        .unwrap_or_else(|| usage_error(&format!("--frame-gen takes auto or a number from 1 (off) to {}", pz_engine::game_window::MAX_IMAGES_PER_FRAME)))
                });
            }
            "--world-scale" => {
                let value = option_value(&mut args, &a);
                display.world_scale = value.parse::<u32>().ok().filter(|n| (50..=100).contains(n)).map(|n| n as f32 / 100.0)
                    .unwrap_or_else(|| usage_error("--world-scale takes a percentage from 50 to 100 (the screen's own size)"));
            }
            "--dynamic-scale" => {
                display.dynamic_scale = match option_value(&mut args, &a).as_str() {
                    "on" => true,
                    "off" => false,
                    _ => usage_error("--dynamic-scale takes on or off"),
                };
            }
            "--dlss" => {
                use pz_engine::game_window::UpscaleQuality::*;
                display.dlss = match option_value(&mut args, &a).as_str() {
                    "off" => None,
                    "native" => Some(Native),
                    "quality" => Some(Quality),
                    "balanced" => Some(Balanced),
                    "performance" => Some(Performance),
                    "ultra" => Some(UltraPerformance),
                    _ => usage_error("--dlss takes off, native, quality, balanced, performance or ultra"),
                };
            }
            "--show-fps" => display.show_fps = true,
            "--size" => {
                let value = option_value(&mut args, &a);
                display.size = Some(parse_size(&value).unwrap_or_else(|| usage_error("--size takes WIDTHxHEIGHT, at least 640x480")));
            }
            "--vsync" => {
                display.vsync = Some(match option_value(&mut args, &a).as_str() {
                    "on" => true,
                    "off" => false,
                    _ => usage_error("--vsync takes on or off"),
                });
            }
            "--max-fps" => {
                let value = option_value(&mut args, &a);
                display.max_fps = Some(value.parse().ok().filter(|n| *n == 0 || (24..=244).contains(n))
                    .unwrap_or_else(|| usage_error("--max-fps takes a number from 24 to 244, or 0 for no limit")));
            }
            "--view" => {
                display.full_view = match option_value(&mut args, &a).as_str() {
                    "all" => true,
                    "cone" => false,
                    _ => usage_error("--view takes all or cone"),
                };
            }
            "--fullscreen" => display.fullscreen = true,
            "--help" | "-h" => {
                println!(
                    "pz-client [--game-dir DIR] [--cache-dir DIR] [--headless-frames N] [--png OUT] \
                     [--frame-gen auto|N] [--world-scale PERCENT] [--dynamic-scale on|off] [--dlss off|native|quality|balanced|performance|ultra] [--show-fps] [--fullscreen] [--size WxH] [--vsync on|off] [--max-fps N] [--view all|cone] \
                     [--new-game NAME [--game-mode MODE] [--map MAP] [--spawn X,Y,Z] [--seed S] | --load-game MODE/NAME]"
                );
                return;
            }
            other => {
                eprintln!("unknown argument {other}");
                std::process::exit(2);
            }
        }
    }
    if png_out.is_some() && headless_frames.is_none() {
        usage_error("--png requires --headless-frames");
    }
    let Some(dir) = install::find_game_dir(game_dir) else {
        eprintln!("Cannot find the Project Zomboid install (a directory containing media/) in the Steam libraries. Use --game-dir or PZ_GAME_DIR.");
        std::process::exit(2);
    };
    // Development cache dir: ~/Zomboid-rs unless --cache-dir is given. The
    // original game's ~/Zomboid is never written.
    let cache_dir = cache_dir.unwrap_or_else(|| {
        install::home_dir().join("Zomboid-rs")
    });
    let _ = std::fs::create_dir_all(&cache_dir);
    use pz_engine::game_window::{DevGame, Launch, Start};
    let start = match (new_game, load_game) {
        (Some(_), Some(_)) => {
            eprintln!("--new-game and --load-game exclude each other");
            std::process::exit(2);
        }
        (Some(world), None) => Start::Game(DevGame {
            game_mode,
            world,
            new_game: Some(pz_engine::iso_world::NewGameSetup { spawn, seed }),
            map,
        }),
        (None, Some(path)) => {
            let Some((mode, world)) = path.trim_end_matches('/').rsplit_once('/') else {
                eprintln!("--load-game takes <game mode>/<save name> (under <cache dir>/Saves)");
                std::process::exit(2);
            };
            let mode = mode.rsplit('/').next().unwrap_or(mode).to_string();
            if !cache_dir.join("Saves").join(&mode).join(world).is_dir() {
                eprintln!("no save {mode}/{world} under {}", cache_dir.join("Saves").display());
                std::process::exit(2);
            }
            Start::Game(DevGame { game_mode: mode, world: world.to_string(), new_game: None, map })
        }
        (None, None) => Start::MainMenu,
    };
    let in_game = matches!(start, Start::Game(_));
    if let (Some(out), Some(frames)) = (png_out.clone(), headless_frames) {
        let cache = cache_dir.clone();
        match pz_engine::game_window::render_headless(Launch { game_dir: dir, cache_dir: cache, start }, frames) {
            Ok((w, h, px)) => {
                if let Err(error) = write_png(&out, w, h, &px) {
                    eprintln!("could not write {}: {error}", out.display());
                    std::process::exit(1);
                }
                println!("wrote {} ({w}x{h})", out.display());
            }
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        return;
    }
    if let (true, Some(frames)) = (in_game, headless_frames) {
        match pz_engine::game_window::run_headless(Launch { game_dir: dir, cache_dir, start }, frames) {
            Ok(state) => println!("state after {frames} frames: {}", state.unwrap_or("none")),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        return;
    }
    if let Some(frames) = headless_frames {
        if let Err(e) = main_screen::run_headless(&dir, &cache_dir, frames) {
            eprintln!("{e}");
            std::process::exit(1);
        }
        return;
    }
    if let Err(e) = pz_engine::game_window::run(Launch { game_dir: dir, cache_dir, start }, display) {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
