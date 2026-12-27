//! What is left out of a frame because nobody would tell: the empty parts of
//! the chunk textures and the quads that clear a whole target.

use std::rc::Rc;

use pz_render::model::{MeshData, MeshKind, ModelDraw, ModelLight, ModelPass};
use pz_render::{gl, DrawCmd, DrawList, Rgba, ScreenParams, Texture, TextureManager, WorldShader};

use crate::{FrameParams, Gpu};

const ID: u64 = 7;
const SIDE: f32 = 1024.0;
const SCREEN: (u32, u32) = (640, 360);

fn sprite(tex: &Texture, x: f32, y: f32, w: f32, h: f32, z: f32) -> DrawCmd {
    let mut dl = DrawList::default();
    dl.render(Some(tex), x, y, w, h, Rgba(1.0, 1.0, 1.0, 1.0));
    let Some(DrawCmd::Sprite(s)) = dl.cmds.pop() else { unreachable!() };
    DrawCmd::WorldSprite(s, WorldShader::Default { z })
}

fn at(x: f32, y: f32, s: f32) -> [[f32; 4]; 4] {
    [[s, 0.0, 0.0, 0.0], [0.0, s, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [x, y, 0.0, 1.0]]
}

/// A body lying: a square that follows a bone of a mesh.
fn body(id: u64, x: f32, y: f32) -> DrawCmd {
    let v = |x: f32, y: f32| [x, y, 0.0, 0.0, 0.0, 1.0, 0.5, 0.5, 0.0, 0.0, 1.0, 2.0, 0.0, 0.0, 0.0, 0.0];
    let vertices = [v(-0.03, -0.1), v(0.03, -0.1), v(0.03, 0.1), v(-0.03, 0.1)].concat();
    let mesh = Rc::new(MeshData { id: u64::MAX - id, kind: MeshKind::Skinned, vertices, indices: vec![0, 1, 2, 0, 2, 3] });
    DrawCmd::Model(Box::new(ModelDraw {
        mesh,
        texture: None,
        mvp: at(x, y, 1.0),
        transform: at(0.0, 0.0, 1.0),
        palette: Rc::new(vec![at(0.0, 0.0, 1.0), at(0.1, 0.0, 1.0), at(0.0, 0.05, 1.5)]),
        target_depth: 0.5,
        final_scale: 1.0,
        uv_scale: [1.0, 1.0],
        lights: [ModelLight::default(); 5],
        ambient: [1.0; 3],
        tint: [0.9, 0.2, 0.7],
        hue: 0.0,
        alpha: 1.0,
        pass: ModelPass::Character { cull: false },
    }))
}

struct Random(u32);

impl Random {
    fn next(&mut self, n: u32) -> f32 {
        self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        ((self.0 >> 16) % n) as f32
    }
}

/// A chunk with things of all sizes here and there.
fn chunk(tm: &mut TextureManager, rand: &mut Random) -> Vec<DrawCmd> {
    let mut pixels = Vec::new();
    for i in 0..32 * 32 {
        // A hole here and there and edges half through.
        let a = [255, 255, 90, 0][((i % 32) / 4 + i / 256) as usize % 4];
        pixels.extend([rand.next(256) as u8, 120, rand.next(256) as u8, a].map(|c| (u32::from(c) * u32::from(a) / 255) as u8));
    }
    let tex = tm.texture_from_pixels("things", 32, 32, pixels, 0);
    let mut cmds = vec![
        DrawCmd::ChunkBegin { id: ID, width: SIDE as u32, height: SIDE as u32, clear: true },
        DrawCmd::Ortho { left: 0.0, right: SIDE, bottom: 0.0, top: SIDE, width: SIDE as u32, height: SIDE as u32 },
        DrawCmd::GlEnable(gl::BLEND),
        DrawCmd::GlEnable(gl::ALPHA_TEST),
        DrawCmd::AlphaFunc(gl::GREATER, 0.0),
        DrawCmd::BlendFuncSeparate(gl::ONE, gl::ONE_MINUS_SRC_ALPHA, gl::ONE_MINUS_DST_ALPHA, gl::ONE),
        DrawCmd::GlEnable(gl::DEPTH_TEST),
        DrawCmd::DepthFunc(gl::LEQUAL),
        DrawCmd::DepthMask(true),
    ];
    for i in 0..40 {
        let (w, h) = (4.0 + rand.next(150), 4.0 + rand.next(150));
        let (x, y) = (rand.next(700) - 40.0, 300.0 + rand.next(760));
        cmds.push(sprite(&tex, x, y, w, h, i as f32 / 50.0 - 0.5));
    }
    cmds.push(body(1, -0.5, 0.8));
    cmds.push(DrawCmd::ChunkEnd);
    // Another time, over what there was: the bodies of the dead.
    cmds.push(DrawCmd::ChunkBegin { id: ID, width: SIDE as u32, height: SIDE as u32, clear: false });
    cmds.push(body(2, 0.7, 0.2));
    cmds.push(DrawCmd::ChunkEnd);
    cmds
}

#[test]
fn a_chunk_without_its_empty_parts_looks_the_same() {
    let Ok(mut gpu) = Gpu::new_headless(SCREEN.0, SCREEN.1) else { return eprintln!("skipping: no GPU") };
    let mut tm = TextureManager::new();
    let mut rand = Random(5);
    let (w, h) = (SCREEN.0 as f32, SCREEN.1 as f32);
    let far = tm.texture_from_pixels("far", 1, 1, vec![0, 90, 200, 255], 0);
    let record = DrawList { cmds: chunk(&mut tm, &mut rand) };
    let ui = FrameParams::ui(SCREEN.0, SCREEN.1);
    gpu.render_frame(&[(ui, &record)], &mut tm);
    let trimmed = gpu.chunks[&ID].drawn.clone();
    let area: f32 = trimmed.parts().map(|p| (p.u[1] - p.u[0]) * (p.v[1] - p.v[0])).sum();
    assert!(area < 0.65, "{area}");
    let mut off = Vec::new();
    for (zoom, mag_linear) in [(0.5, false), (0.75, true), (1.0, false), (1.25, false), (1.5, false), (2.0, false), (2.5, false), (5.0, false)] {
        let mut dl = DrawList::default();
        dl.cmds.extend([
            DrawCmd::OffscreenBegin { width: SCREEN.0, height: SCREEN.1 },
            DrawCmd::Ortho { left: 0.0, right: w, bottom: h, top: 0.0, width: SCREEN.0, height: SCREEN.1 },
            DrawCmd::ColorMask(true, true, true, true),
            DrawCmd::GlEnable(gl::DEPTH_TEST),
            DrawCmd::DepthMask(true),
            DrawCmd::Clear(gl::COLOR_BUFFER_BIT | gl::DEPTH_BUFFER_BIT),
        ]);
        for (x, y) in [(-37.0, 10.0), (90.0, -40.0), (10.0, 75.0)] {
            let (x, y) = (x + 320.0 - 350.0 / zoom, y + 180.0 - 700.0 / zoom);
            dl.cmds.push(DrawCmd::ChunkComposite { id: ID, x, y, w: SIDE / zoom, h: SIDE / zoom, color: 0xFFFF_FFFF, chunk_depth: x / 5000.0, mag_linear });
        }
        // What is behind shows where the depth says.
        dl.cmds.push(sprite(&far, 0.0, 0.0, w, h, 0.1));
        dl.cmds.push(DrawCmd::GlDisable(gl::DEPTH_TEST));
        dl.cmds.push(DrawCmd::OffscreenEnd);
        dl.cmds.push(DrawCmd::ScreenPass { x: 0.0, y: 0.0, w, h, tex: [0.0, 0.0, w, h], params: ScreenParams::default() });
        let mut look = |gpu: &mut Gpu| {
            gpu.render_frame(&[(ui, &dl)], &mut tm);
            gpu.read_pixels()
        };
        // The smaller levels are made when they are first seen.
        let c = gpu.chunks.get_mut(&ID).unwrap();
        (c.drawn, c.stale) = (trimmed.clone(), true);
        let some = look(&mut gpu);
        assert_eq!(gpu.chunks[&ID].stale, zoom <= 1.0, "{zoom}");
        let c = gpu.chunks.get_mut(&ID).unwrap();
        c.drawn.all();
        c.stale = true;
        let all = look(&mut gpu);
        let worst = some.iter().zip(&all).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        let other = some.iter().zip(&all).filter(|(a, b)| a != b).count();
        // Where, for a card that nobody has at hand.
        let much = |i: &usize| some[i * 4..i * 4 + 4].iter().zip(&all[i * 4..i * 4 + 4]).any(|(a, b)| a.abs_diff(*b) > 2);
        let there: Vec<usize> = (0..some.len() / 4).filter(much).collect();
        off.push((zoom, worst, there.len(), other));
        for i in there.iter().step_by(there.len() / 40 + 1) {
            let at = |p: &[u8]| [p[i * 4], p[i * 4 + 1], p[i * 4 + 2]];
            eprintln!("{zoom}: {},{} {:?} without its empty parts, {:?} with them", i % SCREEN.0 as usize, i / SCREEN.0 as usize, at(&some), at(&all));
        }
        assert!(some.chunks(4).any(|p| p != &some[..4]), "{zoom}");
    }
    let values = (SCREEN.0 * SCREEN.1 * 4) as usize;
    // Windows' own renderer rounds the smaller levels in its own way where a
    // quad is cut. At twice the size, with nothing of the first level left,
    // that decides whether a dot too faint to be seen hides what is behind:
    // three dots here. A part left out is hundreds of pixels.
    let fine = |&(_, worst, much, other): &(f32, u8, usize, usize)| match cfg!(windows) {
        true => much <= 16 && other <= values / 20,
        false => worst <= 1 && other <= values / 10_000,
    };
    assert!(off.iter().all(fine), "of {values} (zoom, worst, pixels by more than 2, values): {off:?}");
}

/// Clearing as a pass begins, or not at all what is clear, is the same as
/// passing over it with quads: that is what a clip as large as the window
/// makes of it.
#[test]
fn clearing_at_once_is_clearing() {
    let Ok(mut gpu) = Gpu::new_headless(64, 32) else { return eprintln!("skipping: no GPU") };
    let mut tm = TextureManager::new();
    let tex = tm.texture_from_pixels("some", 1, 1, vec![200, 40, 90, 255], 0);
    let all = gl::COLOR_BUFFER_BIT | gl::DEPTH_BUFFER_BIT | gl::STENCIL_BUFFER_BIT;
    let clear = |by_quads: bool, mask: u32| -> Vec<DrawCmd> {
        match by_quads {
            true => vec![DrawCmd::Clip(Some([0, 0, 64, 32])), DrawCmd::Clear(mask), DrawCmd::Clip(None)],
            false => vec![DrawCmd::Clear(mask)],
        }
    };
    let frame = |by_quads: bool| {
        let tests = [DrawCmd::GlEnable(gl::DEPTH_TEST), DrawCmd::DepthFunc(gl::LEQUAL), DrawCmd::DepthMask(true)];
        let mut world = DrawList::default();
        // As the world's frame begins.
        world.cmds.push(DrawCmd::GlDisable(gl::ALPHA_TEST));
        world.cmds.extend(by_quads.then_some(DrawCmd::Clip(Some([0, 0, 64, 32]))));
        world.render_rect(0, 0, 64, 32, Rgba(0.0, 0.0, 0.0, 1.0));
        world.cmds.push(DrawCmd::Clip(None));
        world.cmds.push(DrawCmd::OffscreenBegin { width: 64, height: 32 });
        world.cmds.extend(tests.clone());
        world.cmds.extend(clear(by_quads, all));
        world.cmds.push(sprite(&tex, 5.0, 5.0, 30.0, 20.0, -0.5));
        // In the middle of a pass, with something drawn.
        world.cmds.extend(clear(by_quads, gl::DEPTH_BUFFER_BIT));
        world.cmds.push(sprite(&tex, 20.0, 8.0, 30.0, 10.0, 0.5));
        world.cmds.push(DrawCmd::GlDisable(gl::DEPTH_TEST));
        world.cmds.push(DrawCmd::OffscreenEnd);
        world.cmds.push(DrawCmd::ScreenPass { x: 0.0, y: 0.0, w: 64.0, h: 32.0, tex: [0.0, 0.0, 64.0, 32.0], params: ScreenParams::default() });
        let mut menus = DrawList::default();
        menus.cmds.extend(tests);
        menus.cmds.extend(clear(by_quads, 1280));
        menus.cmds.push(sprite(&tex, 40.0, 2.0, 9.0, 9.0, 0.2));
        menus.cmds.extend(clear(by_quads, 1280));
        menus.cmds.extend(clear(by_quads, 1280));
        menus.cmds.push(sprite(&tex, 45.0, 4.0, 9.0, 9.0, 0.4));
        menus.cmds.push(DrawCmd::GlDisable(gl::DEPTH_TEST));
        (world, menus)
    };
    let mut looks = Vec::new();
    for by_quads in [false, true, false] {
        let (world, menus) = frame(by_quads);
        let ui = FrameParams::ui(64, 32);
        gpu.render_frame(&[(FrameParams { clear: Some([0.1, 0.2, 0.3, 1.0]), ..ui }, &world), (ui, &menus)], &mut tm);
        looks.push(gpu.read_pixels());
    }
    assert!(looks[0] == looks[1] && looks[0] == looks[2]);
    assert!(looks[0].chunks(4).any(|p| p != &looks[0][..4]));
}
