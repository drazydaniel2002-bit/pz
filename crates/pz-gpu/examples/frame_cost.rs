//! The processor time one frame costs outside the graphics card: a frame
//! the size of a town street (ground, walls and furniture as small quads,
//! rows of fog and the UI over them), recorded and submitted without a
//! window. The card's own work is waited for outside the measurement.
//!
//! `cargo run --release -p pz-gpu --example frame_cost -- [world quads]
//! [frames]`

use std::time::{Duration, Instant};

use pz_gpu::{FrameParams, Gpu};
use pz_render::{DrawCmd, DrawList, FogDraw, FogRect, Rgba, ScreenParams, Sprite, TextureManager, WorldShader};

/// `GL_DEPTH_TEST`.
const DEPTH_TEST: u32 = 0x0B71;

fn quad(i: usize) -> Sprite {
    let (x, y) = ((i % 200) as f32, (i / 200 % 200) as f32);
    Sprite { texture: None, x: [x, x + 1.0, x + 1.0, x], y: [y, y, y + 1.0, y + 1.0], u: [0.0; 4], v: [0.0; 4], color: [0xFF00_0000 | i as u32; 4], flipped: false }
}

fn frame(quads: usize) -> DrawList {
    let mut dl = DrawList::default();
    dl.cmds.push(DrawCmd::OffscreenBegin { width: 256, height: 256 });
    dl.cmds.push(DrawCmd::GlEnable(DEPTH_TEST));
    for i in 0..quads {
        // Walls and floors change the depth write now and then.
        if i % 16 == 0 {
            dl.cmds.push(DrawCmd::DepthMask(i % 32 == 0));
        }
        dl.cmds.push(DrawCmd::WorldSprite(quad(i), WorldShader::Default { z: 0.5 - i as f32 * 1e-6 }));
    }
    dl.cmds.push(DrawCmd::GlDisable(DEPTH_TEST));
    let rects = (0..120).map(|i| FogRect { pos: [0.0, i as f32, 200.0, i as f32 + 1.0], uv: [0.0, 0.0, 1.0, 1.0], depth: [0.5; 4], offset: i as f32, layer_alpha: 0.5, z_layer: 0 }).collect();
    dl.cmds.push(DrawCmd::ImprovedFog(Box::new(FogDraw { noise: None, screen: [256.0, 256.0, 1.0], texture_info: [0.0; 4], world_offset: [0.0; 4], scaling: [0.0; 3], color_info: [1.0; 4], param_info: [0.0; 4], camera: [0.0; 3], alpha: 1.0, rects })));
    dl.cmds.push(DrawCmd::OffscreenEnd);
    dl.cmds.push(DrawCmd::ScreenPass { x: 0.0, y: 0.0, w: 256.0, h: 256.0, tex: [0.0, 0.0, 256.0, 256.0], params: ScreenParams::default() });
    // Text and panels.
    for i in 0..4000 {
        if i % 40 == 0 {
            dl.cmds.push(DrawCmd::Clip(Some([0, 0, 200 + (i / 40 % 5), 200])));
        }
        dl.render_rect(i % 200, i / 200, 1, 1, Rgba(1.0, 1.0, 1.0, 0.5));
    }
    dl.cmds.push(DrawCmd::Clip(None));
    dl
}

fn main() {
    let mut args = std::env::args().skip(1).map(|a| a.parse::<usize>().expect("a number"));
    let (quads, frames) = (args.next().unwrap_or(20_000), args.next().unwrap_or(200));
    let mut gpu = Gpu::new_headless(256, 256).expect("gpu");
    let mut textures = TextureManager::new();
    let list = frame(quads);
    let mut times: Vec<Duration> = (0..frames + 10)
        .map(|_| {
            let start = Instant::now();
            gpu.render_frame(&[(FrameParams::ui(256, 256), &list)], &mut textures);
            let took = start.elapsed();
            gpu.read_pixels();
            took
        })
        .skip(10)
        .collect();
    times.sort();
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    println!("{quads} world quads: median {:.2} ms, 1% slowest {:.2} ms per frame", ms(times[frames / 2]), ms(times[frames * 99 / 100]));
    assert!(gpu.error().is_none(), "{:?}", gpu.error());
}
