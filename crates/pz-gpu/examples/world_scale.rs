//! What a frame costs the graphics card with the world drawn at the
//! screen's size and smaller (`Gpu::set_world_scale`): layers of blended
//! ground over the whole screen, then the screen pass.
//!
//! `cargo run --release -p pz-gpu --example world_scale -- [width] [height]`

use std::time::{Duration, Instant};

use pz_gpu::{FrameParams, Gpu};
use pz_render::{DrawCmd, DrawList, ScreenParams, Sprite, TextureManager};

const FRAMES: usize = 20;
const LAYERS: usize = 6;

fn main() {
    let mut args = std::env::args().skip(1).map(|a| a.parse::<u32>().expect("a number"));
    let (width, height) = (args.next().unwrap_or(1920), args.next().unwrap_or(1080));
    let mut gpu = Gpu::new_headless(width, height).expect("gpu");
    println!("{}, {width}x{height}", gpu.adapter());
    let mut textures = TextureManager::new();
    let noise = (0..256 * 256u32).flat_map(|i| [(i.wrapping_mul(0x9E37_79B1) >> 24) as u8, (i % 251) as u8, (i / 256) as u8, 200]).collect();
    let ground = textures.texture_from_pixels("ground", 256, 256, noise, 0);
    let (w, h) = (width as f32, height as f32);
    let mut dl = DrawList::default();
    dl.cmds.push(DrawCmd::OffscreenBegin { width: width.next_power_of_two(), height: height.next_power_of_two() });
    for i in 0..LAYERS {
        let u = i as f32 * 0.1;
        dl.cmds.push(DrawCmd::Sprite(Sprite { texture: Some(ground.clone()), x: [0.0, w, w, 0.0], y: [0.0, 0.0, h, h], u: [u, u + 1.0, u + 1.0, u], v: [0.0, 0.0, 1.0, 1.0], color: [u32::MAX; 4], flipped: false }));
    }
    dl.cmds.push(DrawCmd::OffscreenEnd);
    dl.cmds.push(DrawCmd::ScreenPass { x: 0.0, y: 0.0, w, h, tex: [0.0, 0.0, w, h], params: ScreenParams::default() });
    for percent in [100, 83, 67, 50] {
        gpu.set_world_scale(percent as f32 / 100.0);
        let mut times: Vec<Duration> = (0..FRAMES + 3)
            .map(|_| {
                let start = Instant::now();
                gpu.render_frame(&[(FrameParams::ui(width, height), &dl)], &mut textures);
                // Waits for the card.
                gpu.read_pixels();
                start.elapsed()
            })
            .skip(3)
            .collect();
        times.sort();
        println!("{percent:3} %: {:.1} ms", times[FRAMES / 2].as_secs_f64() * 1000.0);
    }
    assert!(gpu.error().is_none(), "{:?}", gpu.error());
}
