//! The world drawn with fewer pixels than the screen: everything stays where
//! it was, the UI keeps its own, and the enlarged image is close to the one
//! drawn whole.

use super::*;
use pz_render::{FogDraw, FogRect, Rgba, ScreenParams, Sprite, SurfaceDraw, SurfaceProgram, SurfaceUniforms, SurfaceVertex, VisibilityPolygonDraw};

const W: u32 = 512;
const H: u32 = 256;

fn gpu() -> Option<Gpu> {
    Gpu::new_headless(W, H).map_err(|e| eprintln!("skipping: {e}")).ok()
}

/// `world` through the offscreen buffer and the screen pass, then `ui`.
fn frame(world: Vec<DrawCmd>, ui: &[(i32, i32, i32, i32, Rgba)]) -> DrawList {
    let mut dl = DrawList::default();
    dl.cmds.push(DrawCmd::OffscreenBegin { width: W, height: H });
    dl.cmds.extend([
        DrawCmd::DepthMask(true),
        DrawCmd::Clear(gl::COLOR_BUFFER_BIT | gl::DEPTH_BUFFER_BIT | gl::STENCIL_BUFFER_BIT),
    ]);
    // The ground, with a depth: the vision cone darkens what is behind it.
    let (w, h) = (W as f32, H as f32);
    let ground = Sprite { texture: None, x: [0.0, w, w, 0.0], y: [0.0, 0.0, h, h], u: [0.0; 4], v: [0.0; 4], color: [0xFF80_8080; 4], flipped: false };
    dl.cmds.extend([
        DrawCmd::GlEnable(gl::DEPTH_TEST),
        DrawCmd::DepthFunc(gl::ALWAYS),
        DrawCmd::WorldSprite(ground, WorldShader::Default { z: 0.8 }),
        DrawCmd::GlDisable(gl::DEPTH_TEST),
    ]);
    dl.cmds.extend(world);
    dl.cmds.extend([
        DrawCmd::OffscreenEnd,
        DrawCmd::Viewport { x: 0, y: 0, width: W, height: H },
        DrawCmd::Ortho { left: 0.0, right: W as f32, bottom: H as f32, top: 0.0, width: W, height: H },
        DrawCmd::ScreenPass { x: 0.0, y: 0.0, w: W as f32, h: H as f32, tex: [0.0, 0.0, W as f32, H as f32], params: ScreenParams::default() },
    ]);
    for &(x, y, w, h, c) in ui {
        dl.render_rect(x, y, w, h, c);
    }
    dl
}

fn draw(g: &mut Gpu, tm: &mut TextureManager, scale: f32, dl: &DrawList) -> Vec<u8> {
    g.set_world_scale(scale);
    g.render_frame(&[(FrameParams { clear: Some([0.0, 0.0, 0.0, 1.0]), ..FrameParams::ui(W, H) }, dl)], tm);
    assert!(g.error().is_none(), "{:?}", g.error());
    g.read_pixels()
}

/// The mean difference of a channel, of 255.
fn mean_difference(a: &[u8], b: &[u8]) -> f64 {
    a.iter().zip(b).map(|(x, y)| f64::from(x.abs_diff(*y))).sum::<f64>() / a.len() as f64
}

fn decibels(a: &[u8], b: &[u8]) -> f64 {
    let mse = a.iter().zip(b).map(|(x, y)| (f64::from(*x) - f64::from(*y)).powi(2)).sum::<f64>() * 4.0 / 3.0 / a.len() as f64;
    10.0 * (255.0f64 * 255.0 / mse.max(1e-9)).log10()
}

fn puddle(ground: pz_render::Texture) -> DrawCmd {
    let v = |x, y| SurfaceVertex { attr: [0.0; 4], pos: [x, y], color: u32::MAX, depth: 0.5 };
    DrawCmd::Surface(Box::new(SurfaceDraw {
        program: SurfaceProgram::PuddlesHq,
        quads: vec![[v(40.0, 40.0), v(470.0, 40.0), v(470.0, 220.0), v(40.0, 220.0)]],
        uniforms: SurfaceUniforms { time: 1.0, offset: [0.0, 0.0, W as f32, H as f32], viewport: [0.0, 0.0, W as f32, H as f32], reflection_param: 0.5, params: [[0.0; 4], [0.0, 1.0, 0.7, 0.0]] },
        ground: Some(ground),
        reflection: [None, None],
        depth_func: gl::ALWAYS,
        blend_func: [gl::SRC_ALPHA, gl::ONE_MINUS_SRC_ALPHA, gl::SRC_ALPHA, gl::ONE_MINUS_SRC_ALPHA],
    }))
}

fn fog() -> DrawCmd {
    let screen = [W as f32, H as f32, 1.0];
    let rects = vec![FogRect { pos: [60.0, 50.0, 400.0, 200.0], uv: [0.0, 0.0, 1.0, 1.0], depth: [0.5; 4], offset: 0.0, layer_alpha: 1.0, z_layer: 0 }];
    DrawCmd::ImprovedFog(Box::new(FogDraw { noise: None, screen, texture_info: [0.0, 0.0, 1.0, 1.0], world_offset: [0.0; 4], scaling: [1.0; 3], color_info: [1.0; 4], param_info: [0.3, 0.3, 0.0, 1.2], camera: [0.0; 3], alpha: 1.0, rects }))
}

fn vision() -> DrawCmd {
    let v = |x: f32, y: f32| [x, y, 0.0, 1.0, 0.5];
    DrawCmd::VisibilityPolygon(Box::new(VisibilityPolygonDraw {
        vertices: vec![v(100.0, 40.0), v(420.0, 60.0), v(140.0, 230.0)],
        blur_size: [W, H],
        screen: [0, 0, W as i32, H as i32],
        display_size: [W as f32, H as f32],
        zoom: 1.0,
        opacity_scale: 25,
    }))
}

fn outline(texture: pz_render::Texture) -> Vec<DrawCmd> {
    vec![
        DrawCmd::OutlineBegin { width: W, height: H, clear: true },
        DrawCmd::OutlineSprite { texture: Some(texture), atlas: None, pos: [[300.0, 60.0], [380.0, 60.0], [380.0, 170.0], [300.0, 170.0]], uv: [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]], color: [1.0, 0.0, 0.0, 1.0] },
        DrawCmd::OutlineEnd,
        DrawCmd::OutlineThicken { color: [1.0, 0.0, 0.0, 1.0], radius: 2.0, resolution: [W as f32, H as f32] },
        DrawCmd::OutlineBlit,
    ]
}

/// What reads its own place on the screen (puddles, fog, the vision cone,
/// outlines) and what is cut by a rectangle land where they do at the
/// screen's own size.
#[test]
fn everything_stays_in_its_place() {
    let Some(mut g) = gpu() else { return };
    let mut tm = TextureManager::new();
    let solid = tm.texture_from_pixels("solid", 4, 4, [200u8, 150, 100, 255].repeat(16), 0);
    let mut clipped = DrawList::default();
    clipped.cmds.push(DrawCmd::Clip(Some([90, 31, 251, 77])));
    clipped.render_rect(0, 0, W as i32, H as i32, Rgba(0.0, 0.0, 1.0, 1.0));
    clipped.cmds.push(DrawCmd::Clip(None));
    let quarter = {
        let mut dl = DrawList::default();
        dl.cmds.push(DrawCmd::Viewport { x: 256, y: 0, width: 256, height: 128 });
        dl.render_rect(0, 0, W as i32, H as i32, Rgba(0.0, 1.0, 0.0, 1.0));
        dl.cmds.push(DrawCmd::Viewport { x: 0, y: 0, width: W, height: H });
        dl.cmds
    };
    let empty = draw(&mut g, &mut tm, 1.0, &frame(Vec::new(), &[]));
    let mut moved = Vec::new();
    for (what, world) in [
        ("puddle", vec![puddle(solid.clone())]),
        ("fog", vec![fog()]),
        ("vision", vec![vision()]),
        ("outline", outline(solid)),
        ("clip", clipped.cmds),
        ("viewport", quarter),
    ] {
        let dl = frame(world, &[]);
        let whole = draw(&mut g, &mut tm, 1.0, &dl);
        let shown = mean_difference(&whole, &empty);
        assert!(shown > 0.5, "{what} is not in the frame: {shown:.2}");
        for scale in [0.75, 0.5] {
            let small = draw(&mut g, &mut tm, scale, &dl);
            let off = mean_difference(&whole, &small);
            if off > shown * 0.1 {
                moved.push(format!("{what} at {scale}: {off:.3} off, of {shown:.2} it changes"));
            }
        }
    }
    assert!(moved.is_empty(), "{moved:#?}");
}

/// The UI is drawn over the enlarged world with the screen's own pixels.
#[test]
fn the_ui_keeps_its_pixels() {
    let Some(mut g) = gpu() else { return };
    let mut tm = TextureManager::new();
    let ui: Vec<_> = (0..40).map(|i| (100 + i * 3, 50 + i % 7, 1, 9, Rgba(1.0, 1.0, 0.0, 1.0))).collect();
    let (dl, bare) = (frame(Vec::new(), &ui), frame(Vec::new(), &[]));
    let whole = draw(&mut g, &mut tm, 1.0, &dl);
    assert!(whole != draw(&mut g, &mut tm, 1.0, &bare));
    assert!(whole == draw(&mut g, &mut tm, 0.5, &dl), "the UI changed with the world's size");
}

/// A save's picture, taken from the world's buffer, shows the same place.
#[test]
fn the_save_picture_shows_the_same() {
    let Some(mut g) = gpu() else { return };
    let mut tm = TextureManager::new();
    let mut world = DrawList::default();
    world.render_rect(150, 30, 90, 60, Rgba(1.0, 0.0, 0.0, 1.0));
    world.render_rect(280, 120, 70, 100, Rgba(0.0, 0.0, 1.0, 1.0));
    let (dl, bare) = (frame(world.cmds, &[]), frame(Vec::new(), &[]));
    let mut picture = |scale: f32, dl: &DrawList| {
        draw(&mut g, &mut tm, scale, dl);
        g.read_offscreen_thumbnail(128, 0, ScreenParams::default()).unwrap().expect("the world's buffer")
    };
    let whole = picture(1.0, &dl);
    let shown = mean_difference(&whole, &picture(1.0, &bare));
    for scale in [0.75, 0.5] {
        let off = mean_difference(&whole, &picture(scale, &dl));
        println!("picture at {scale}: {off:.3} off, of {shown:.2} it changes");
        assert!(off < shown * 0.1, "{scale}: {off:.3} off, of {shown:.2} it changes");
    }
}

/// The scale is held to what the buffer can take, and going back to the
/// whole size draws the same image as before.
#[test]
fn the_scale_can_change_and_come_back() {
    let Some(mut g) = gpu() else { return };
    let mut tm = TextureManager::new();
    let mut world = DrawList::default();
    for i in 0..30 {
        world.render_rect(i * 16 + 3, i * 7, 13, 21, Rgba(1.0, i as f32 / 30.0, 0.0, 1.0));
    }
    let dl = frame(world.cmds, &[]);
    let before = draw(&mut g, &mut tm, 1.0, &dl);
    for asked in [0.1, 0.5, 0.67, 0.99, 7.0, f32::NAN] {
        draw(&mut g, &mut tm, asked, &dl);
        assert!((MIN_WORLD_SCALE..=1.0).contains(&g.world_scale), "{asked} gave {}", g.world_scale);
    }
    assert!(before == draw(&mut g, &mut tm, 1.0, &dl));
}

/// A repeatable value per lattice point.
fn hash(x: i32, y: i32, seed: u32) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x9E37_79B1) ^ (y as u32).wrapping_mul(0x85EB_CA77) ^ seed.wrapping_mul(0xC2B2_AE3D);
    h = (h ^ (h >> 15)).wrapping_mul(0x2C1B_3C6D);
    h = (h ^ (h >> 12)).wrapping_mul(0x297A_2D39);
    ((h ^ (h >> 15)) & 0xFFFF) as f32 / 65535.0
}

/// A painted street: grainy ground, planks, thin wires and hard edges.
fn painted() -> Vec<u8> {
    let mut out = Vec::with_capacity((W * H * 4) as usize);
    for y in 0..H as i32 {
        for x in 0..W as i32 {
            let grain = 0.5 * hash(x / 9, y / 9, 1) + 0.3 * hash(x / 3, y / 3, 2) + 0.2 * hash(x, y, 3);
            let mut c = [0.2 + 0.3 * grain, 0.25 + 0.35 * grain, 0.15 + 0.2 * grain];
            if (x / 64 + y / 64) % 3 == 0 {
                let plank = if (x + 2 * y) % 24 < 2 { 0.1 } else { 0.45 + 0.15 * hash((x + 2 * y) / 24, 0, 4) + 0.06 * grain };
                c = [plank, plank * 0.75, plank * 0.5];
            }
            if (x - 2 * y).rem_euclid(150) < 2 {
                c = [0.05; 3];
            }
            out.extend(c.map(|v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8));
            out.push(255);
        }
    }
    out
}

/// How close the enlarged world is to the one drawn whole.
#[test]
fn the_enlarged_world_is_close_to_the_whole_one() {
    let Some(mut g) = gpu() else { return };
    let mut tm = TextureManager::new();
    let street = tm.texture_from_pixels("street", W as i32, H as i32, painted(), 0);
    let (w, h) = (W as f32, H as f32);
    let sprite = Sprite { texture: Some(street), x: [0.0, w, w, 0.0], y: [0.0, 0.0, h, h], u: [0.0, 1.0, 1.0, 0.0], v: [0.0, 0.0, 1.0, 1.0], color: [u32::MAX; 4], flipped: false };
    let dl = frame(vec![DrawCmd::Sprite(sprite)], &[]);
    let whole = draw(&mut g, &mut tm, 1.0, &dl);
    for (scale, least) in [(0.83, 28.0), (0.67, 26.0), (0.5, 25.5)] {
        let close = decibels(&whole, &draw(&mut g, &mut tm, scale, &dl));
        println!("{scale}: {close:.1} dB");
        assert!(close > least, "{scale}: {close:.1} dB");
    }
}

/// A card that cannot keep the pace draws fewer pixels of the world, and
/// only of the world; one that can, all of them.
#[test]
fn the_scale_follows_how_long_the_card_takes() {
    let Some(mut g) = gpu() else { return };
    let mut tm = TextureManager::new();
    let dl = frame(Vec::new(), &[(10, 10, 80, 40, Rgba(1.0, 0.5, 0.0, 1.0))]);
    let whole = draw(&mut g, &mut tm, 1.0, &dl);
    let show = |g: &mut Gpu, tm: &mut TextureManager| {
        g.render_frame(&[(FrameParams { clear: Some([0.0, 0.0, 0.0, 1.0]), ..FrameParams::ui(W, H) }, &dl)], tm);
        g.read_pixels()
    };
    if !g.set_dynamic_scale(Duration::from_secs(10)) {
        eprintln!("skipping: this card does not tell the time");
        return;
    }
    for _ in 0..100 {
        assert_eq!(show(&mut g, &mut tm), whole);
    }
    assert_eq!(g.world_scale, 1.0);
    // Nothing is this fast.
    assert!(g.set_dynamic_scale(Duration::from_nanos(1)));
    for _ in 0..100 {
        show(&mut g, &mut tm);
    }
    assert_eq!(g.world_scale, MIN_WORLD_SCALE);
    let small = show(&mut g, &mut tm);
    assert_eq!(small[(20 * W as usize + 20) * 4..][..4], whole[(20 * W as usize + 20) * 4..][..4]);
    assert!(g.error().is_none(), "{:?}", g.error());
    // A menu changes nothing.
    let menu = DrawList::default();
    g.render_frame(&[(FrameParams::ui(W, H), &menu)], &mut tm);
    assert!(g.dynamic.is_some());
    g.set_world_scale(1.0);
    assert_eq!(show(&mut g, &mut tm), whole);
}
