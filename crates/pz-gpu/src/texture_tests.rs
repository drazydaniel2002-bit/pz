//! Texture packs on their way to the card: decoded by other threads, and
//! compressed where it reads that.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::*;
use pz_fs::GameFs;
use pz_render::{flags, Rgba, Texture};

const TILE: u32 = 128;

struct Game(PathBuf);

impl Drop for Game {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A page of invented tiles: planks, bricks and grass with some noise, cut
/// out in circles.
fn page_png(side: u32, seed: u32) -> Vec<u8> {
    let mut noise = seed | 1;
    let mut px = Vec::with_capacity((side * side * 4) as usize);
    for y in 0..side as i32 {
        for x in 0..side as i32 {
            noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let (tx, ty) = (x % TILE as i32, y % TILE as i32);
            let base = match (x / TILE as i32 + y / TILE as i32 + seed as i32) % 3 {
                0 if ty % 16 < 2 => [70, 50, 35],
                0 => [140, 100, 65],
                1 if ty % 12 == 0 || (tx + ty / 12 * 9) % 24 == 0 => [170, 165, 160],
                1 => [150, 62, 50],
                _ => [90, 120, 60],
            };
            let reach = 60.0 - (((tx - 64) * (tx - 64) + (ty - 64) * (ty - 64)) as f32).sqrt();
            px.extend(base.map(|v| (v + (noise >> 28) as i32 - 8) as u8));
            px.push((reach.clamp(0.0, 1.0) * 255.0) as u8);
        }
    }
    let mut out = Vec::new();
    let mut e = png::Encoder::new(&mut out, side, side);
    e.set_color(png::ColorType::Rgba);
    e.set_depth(png::BitDepth::Eight);
    e.write_header().unwrap().write_image_data(&px).unwrap();
    out
}

/// A game with a pack `Tiles` of `pages` pages, tiles `t_<page>_<n>`.
fn game(tag: &str, pages: u32, side: u32) -> (Game, GameFs) {
    let dir = std::env::temp_dir().join(format!("pz-gpu-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut b = b"PZPK".to_vec();
    let int = |v: u32, b: &mut Vec<u8>| b.extend_from_slice(&v.to_le_bytes());
    let text = |v: String, b: &mut Vec<u8>| {
        b.extend_from_slice(&(v.len() as u32).to_le_bytes());
        b.extend_from_slice(v.as_bytes());
    };
    int(1, &mut b);
    int(pages, &mut b);
    let across = side / TILE;
    for page in 0..pages {
        text(format!("page{page}"), &mut b);
        int(across * across, &mut b);
        int(1, &mut b);
        for n in 0..across * across {
            text(format!("t_{page}_{n}"), &mut b);
            for v in [n % across * TILE, n / across * TILE, TILE, TILE, 0, 0, TILE, TILE] {
                int(v, &mut b);
            }
        }
        let png = page_png(side, page);
        int(png.len() as u32, &mut b);
        b.extend_from_slice(&png);
    }
    let write = |path: &Path| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, &b).unwrap();
    };
    write(&dir.join("media/texturepacks/Tiles.pack"));
    let fs = GameFs::new(&dir);
    (Game(dir), fs)
}

fn manager(fs: &GameFs, compression: bool) -> TextureManager {
    let mut tm = TextureManager::new();
    tm.card_compression = compression;
    tm.load_texture_pack(fs, "Tiles", flags::COMPRESS | flags::MIPMAPS, None);
    tm.set_texture_pack_lookup(&[]);
    tm
}

fn list(tiles: &[Texture], size: f32) -> DrawList {
    let mut list = DrawList::default();
    for (n, t) in tiles.iter().enumerate() {
        let (x, y) = ((n % 4) as f32 * size, (n / 4) as f32 * size);
        list.cmds.push(DrawCmd::Quad { texture: Some(t.clone()), x, y, w: size, h: size, color: Rgba(1.0, 1.0, 1.0, 1.0) });
    }
    list
}

fn draw(gpu: &mut Gpu, tm: &mut TextureManager, tiles: &[Texture], size: f32) -> Vec<u8> {
    let side = (size * 4.0) as u32;
    let params = FrameParams { clear: Some([0.2, 0.2, 0.2, 1.0]), ..FrameParams::ui(side, side) };
    gpu.render_frame(&[(params, &list(tiles, size))], tm);
    gpu.read_pixels()
}

fn likeness(a: &[u8], b: &[u8]) -> f64 {
    let sum: f64 = a.iter().zip(b).map(|(x, y)| (f64::from(*x) - f64::from(*y)).powi(2)).sum();
    10.0 * (255.0f64.powi(2) / (sum / a.len() as f64).max(1e-9)).log10()
}

/// Compressed, the tiles look the same, at their size and far away (the
/// smaller levels), in a quarter of the memory.
#[test]
fn a_compressed_page_looks_like_the_whole_one() {
    let (_dir, fs) = game("bc3", 1, 512);
    for size in [128.0, 37.0, 16.0, 5.0] {
        let side = (size * 4.0) as u32;
        let mut images = Vec::new();
        for compression in [false, true] {
            let Ok(mut gpu) = Gpu::new_headless(side, side) else { return eprintln!("skipping: no GPU") };
            if !gpu.has_compression() {
                return eprintln!("skipping: the card has no compression");
            }
            let mut tm = manager(&fs, compression);
            let tiles: Vec<Texture> = (0..16).map(|n| tm.shared_texture(&fs, &format!("t_0_{n}")).unwrap()).collect();
            images.push(draw(&mut gpu, &mut tm, &tiles, size));
            let format = gpu.views[&tiles[0].id.unwrap()].texture().format();
            assert_eq!(format == wgpu::TextureFormat::Bc3RgbaUnorm, compression);
        }
        let alike = likeness(&images[0], &images[1]);
        assert!(alike > 36.0, "{alike:.1} dB at {size}");
    }
}

/// A page nobody has drawn yet is uploaded once it is there, one a frame.
#[test]
fn pages_are_uploaded_before_they_are_drawn() {
    let (_dir, fs) = game("early", 3, 256);
    let Ok(mut gpu) = Gpu::new_headless(64, 64) else { return eprintln!("skipping: no GPU") };
    let mut tm = manager(&fs, gpu.has_compression());
    let tiles: Vec<Texture> = (0..3).map(|n| tm.shared_texture(&fs, &format!("t_{n}_0")).unwrap()).collect();
    let ids: Vec<u32> = tiles.iter().map(|t| t.id.unwrap()).collect();
    let there = |gpu: &Gpu| ids.iter().filter(|id| gpu.textures.contains_key(id)).count();
    let since = Instant::now();
    while there(&gpu) < 3 {
        let before = there(&gpu);
        draw(&mut gpu, &mut tm, &[], 16.0);
        assert!(there(&gpu) <= before + 1);
        assert!(since.elapsed() < Duration::from_secs(60));
    }
    assert!(tm.next_arrived().is_none());
    // Drawn, they are what they were.
    let early = draw(&mut gpu, &mut tm, &tiles, 16.0);
    let mut late = manager(&fs, gpu.has_compression());
    let tiles: Vec<Texture> = (0..3).map(|n| late.shared_texture(&fs, &format!("t_{n}_0")).unwrap()).collect();
    let mut other = Gpu::new_headless(64, 64).unwrap();
    assert!(early == draw(&mut other, &mut late, &tiles, 16.0));
}

/// A car drawn before one of its textures is there has it once it is.
#[test]
fn a_car_gets_the_texture_that_comes_late() {
    let (_dir, fs) = game("car", 1, 256);
    let Ok(mut gpu) = Gpu::new_headless(64, 64) else { return eprintln!("skipping: no GPU") };
    let mut tm = manager(&fs, gpu.has_compression());
    let tile = tm.shared_texture(&fs, "t_0_0").unwrap();
    let mut ids = [NO_TEXTURE; 10];
    ids[0] = tile.id.unwrap();
    gpu.ensure_vehicle_textures(ids);
    gpu.ensure_vehicle_textures([NO_TEXTURE; 10]);
    let since = Instant::now();
    while !gpu.views.contains_key(&ids[0]) {
        assert!(gpu.vehicles.bind_groups.contains_key(&ids));
        draw(&mut gpu, &mut tm, std::slice::from_ref(&tile), 16.0);
        assert!(since.elapsed() < Duration::from_secs(60));
    }
    assert_eq!(gpu.vehicles.bind_groups.keys().collect::<Vec<_>>(), [&[NO_TEXTURE; 10]]);
}

/// The card forgets a destroyed texture though nobody draws it again, and
/// keeps one that has another image by then.
#[test]
fn a_destroyed_texture_leaves_the_card() {
    let Ok(mut gpu) = Gpu::new_headless(64, 64) else { return eprintln!("skipping: no GPU") };
    let mut tm = TextureManager::new();
    let tiles: Vec<Texture> = (0..2).map(|n| tm.texture_from_pixels(&format!("map{n}"), 8, 8, vec![0x80; 256], 0)).collect();
    let ids: Vec<u32> = tiles.iter().map(|t| t.id.unwrap()).collect();
    draw(&mut gpu, &mut tm, &tiles, 16.0);
    assert!(ids.iter().all(|id| gpu.textures.contains_key(id)));
    ids.iter().for_each(|id| tm.destroy_data(*id));
    tm.tex_image(ids[1], 8, 8, vec![0xFF; 256]);
    draw(&mut gpu, &mut tm, &tiles[1..], 16.0);
    assert!(!gpu.textures.contains_key(&ids[0]) && !gpu.views.contains_key(&ids[0]) && !gpu.versions.contains_key(&ids[0]));
    assert!(gpu.textures.contains_key(&ids[1]));
}

/// How long the game stops for a page of 2048 x 2048, drawn at once and
/// a while after asking for it.
#[test]
#[ignore = "a measurement, not a check"]
fn how_long_a_page_stops_the_game() {
    let pages = 8;
    let (_dir, fs) = game("stop", pages, 2048);
    for (what, ahead, compression) in [("at once, whole", 0, false), ("at once", 0, true), ("asked for 2 s before", 2000, true)] {
        let mut gpu = Gpu::new_headless(64, 64).unwrap();
        let mut tm = manager(&fs, compression && gpu.has_compression());
        draw(&mut gpu, &mut tm, &[], 16.0);
        let mut worst = [0.0f64; 2];
        for page in 0..pages {
            let since = Instant::now();
            let tile = tm.shared_texture(&fs, &format!("t_{page}_0")).unwrap();
            worst[0] = worst[0].max(since.elapsed().as_secs_f64() * 1000.0);
            let asked = Instant::now();
            loop {
                let since = Instant::now();
                let late = asked.elapsed() >= Duration::from_millis(ahead);
                draw(&mut gpu, &mut tm, if late { std::slice::from_ref(&tile) } else { &[] }, 16.0);
                worst[1] = worst[1].max(since.elapsed().as_secs_f64() * 1000.0);
                if late {
                    break;
                }
                std::thread::sleep(Duration::from_millis(8));
            }
        }
        println!("{what}: asking {:.2} ms, worst frame {:.2} ms", worst[0], worst[1]);
    }
}
