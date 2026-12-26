use std::rc::Rc;

use pz_render::model::{MeshData, MeshKind, ModelDraw, ModelLight, ModelPass};
use pz_render::{DrawCmd, DrawList, Rgba, TextureManager};

use crate::{FrameParams, Gpu};

/// A square over the model's `-1..1`, following bone 1 if skinned.
fn square(id: u64, kind: MeshKind) -> Rc<MeshData> {
    let v = |x: f32, y: f32| match kind {
        MeshKind::Skinned => vec![x, y, 0.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        _ => vec![x, y, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0],
    };
    let vertices = [v(-1.0, -1.0), v(1.0, -1.0), v(1.0, 1.0), v(-1.0, 1.0)].concat();
    Rc::new(MeshData { id: u64::MAX - id, kind, vertices, indices: vec![0, 1, 2, 0, 2, 3] })
}

/// Moves and sizes `-1..1`.
fn at(x: f32, y: f32, s: f32) -> [[f32; 4]; 4] {
    [[s, 0.0, 0.0, 0.0], [0.0, s, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [x, y, 0.0, 1.0]]
}

fn model(mesh: &Rc<MeshData>, mvp: [[f32; 4]; 4], palette: &Rc<Vec<[[f32; 4]; 4]>>, tint: [f32; 3]) -> DrawCmd {
    DrawCmd::Model(Box::new(ModelDraw {
        mesh: mesh.clone(),
        texture: None,
        mvp,
        transform: at(0.0, 0.0, 1.0),
        palette: palette.clone(),
        target_depth: 0.5,
        final_scale: 1.0,
        uv_scale: [1.0, 1.0],
        lights: [ModelLight::default(); 5],
        ambient: [1.0; 3],
        tint,
        hue: 0.0,
        alpha: 1.0,
        pass: ModelPass::Character { cull: false },
    }))
}

/// Models and quads one after another in every order: each finds its own
/// mesh, bones and place, whatever the one before it left set.
#[test]
fn each_model_and_quad_draws_with_its_own_state() {
    const SIDE: u32 = 64;
    let mut g = match Gpu::new_headless(SIDE, SIDE) {
        Ok(g) => g,
        Err(e) => return eprintln!("skipping: {e}"),
    };
    let (a, b) = (square(1, MeshKind::Static), square(2, MeshKind::Static));
    let (body, shirt) = (square(3, MeshKind::Skinned), square(4, MeshKind::Skinned));
    let none = Rc::new(Vec::new());
    // Bones that move the model two and four of its own half sizes right.
    let bones: Vec<_> = [2.0, 4.0].iter().map(|x| Rc::new(vec![at(0.0, 0.0, 0.0), at(*x, 0.0, 1.0)])).collect();
    let mut dl = DrawList::default();
    // Clears the depth the models test.
    dl.cmds.push(DrawCmd::Scene3DBegin { view_proj: at(0.0, 0.0, 1.0), clear: Some([0.0, 0.0, 0.0, 1.0]) });
    dl.cmds.push(DrawCmd::Scene3DEnd);
    let mut expected = Vec::new();
    let mut lfsr = 0x5EEDu32;
    for cell in 0..64u32 {
        lfsr = lfsr.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        let kind = lfsr >> 16 & 7;
        let colour = [(cell * 37 % 256) as f32 / 255.0, (cell * 91 % 256) as f32 / 255.0, (cell * 153 % 256) as f32 / 255.0];
        let (cx, cy) = (cell % 8, cell / 8);
        if kind < 3 {
            dl.render_rect((cx * 8) as i32, (cy * 8) as i32, 8, 8, Rgba(colour[0], colour[1], colour[2], 1.0));
        } else {
            let s = 1.0 / 8.0;
            let (x, y) = ((cx as f32 + 0.5) / 4.0 - 1.0, 1.0 - (cy as f32 + 0.5) / 4.0);
            let (mesh, palette, moved) = match kind {
                3 => (&a, &none, 0.0),
                4 => (&b, &none, 0.0),
                5 => (&body, &bones[0], 2.0),
                6 => (&shirt, &bones[0], 2.0),
                _ => (&body, &bones[1], 4.0),
            };
            dl.cmds.push(model(mesh, at(x - moved * s, y, s), palette, colour));
        }
        expected.push(colour);
    }
    g.render_frame(&[(FrameParams::ui(SIDE, SIDE), &dl)], &mut TextureManager::new());
    let p = g.read_pixels();
    for (cell, colour) in expected.iter().enumerate() {
        for (dx, dy) in [(1, 1), (6, 1), (4, 4), (1, 6), (6, 6)] {
            let i = ((cell / 8 * 8 + dy) * SIDE as usize + cell % 8 * 8 + dx) * 4;
            let close = (0..3).all(|c| (f32::from(p[i + c]) - colour[c] * 255.0).abs() <= 1.0);
            assert!(close, "cell {cell} at {dx},{dy}: {:?} for {colour:?}", &p[i..i + 4]);
        }
    }
}

/// A crowd drawn from shared buffers and by number gives the pixels of its
/// models drawn one by one: every kind of mesh, texture and sampler, lights,
/// see-through models over others, and textures that change or are new from
/// one frame to the next.
#[test]
fn a_crowd_draws_what_its_models_draw_one_by_one() {
    use pz_render::flags;
    const SIDE: u32 = 96;
    let (Ok(mut crowd), Ok(mut single)) = (Gpu::new_headless(SIDE, SIDE), Gpu::new_headless(SIDE, SIDE)) else {
        return eprintln!("skipping: no GPU");
    };
    if crowd.crowd.is_none() {
        return eprintln!("skipping: a GPU without texture arrays");
    }
    single.crowd = None;
    let mut seed = 0x1D5Au32;
    let mut random = move |n: u32| {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        (seed >> 16) % n
    };
    let kinds = [MeshKind::Static, MeshKind::StaticUv2, MeshKind::Skinned, MeshKind::SkinnedUv2];
    let meshes: Vec<_> = (0..12u64)
        .map(|i| {
            let kind = kinds[i as usize % 4];
            let mut m = Rc::into_inner(square(100 + i, if i % 4 < 2 { MeshKind::Static } else { MeshKind::Skinned })).unwrap();
            let floats = if i % 4 < 2 { 8 } else { 16 };
            for (corner, v) in m.vertices.chunks_exact_mut(floats).enumerate() {
                let tilt = i as f32 * 0.13;
                v[3..6].copy_from_slice(&[tilt.sin(), corner as f32 * 0.2, tilt.cos()]);
                v[floats - 2] = v[0] * (0.5 + i as f32 * 0.2);
                v[floats - 1] = v[1] * 0.9;
            }
            if matches!(kind, MeshKind::StaticUv2 | MeshKind::SkinnedUv2) {
                m.vertices = m.vertices.chunks_exact(floats).flat_map(|v| [v, &[0.3, 0.7][..]].concat()).collect();
            }
            m.kind = kind;
            Rc::new(m)
        })
        .collect();
    let bones: Vec<_> = (0..4).map(|b| Rc::new(vec![at(0.0, 0.0, 0.5), at(b as f32 * 0.2, 0.1, 1.0 - b as f32 * 0.1)])).collect();
    let pixels = |n: u32, side: i32| -> Vec<u8> { (0..side * side).flat_map(|i| [(i as u32 * 37 + n * 50) as u8, (i as u32 * 91 + n * 13) as u8, (n * 77) as u8, 255 - (i % 3) as u8 * 60]).collect() };
    let filters = [0, flags::CLAMP_TO_EDGE, flags::MIPMAPS, flags::FILTER_MIN_NEAREST | flags::FILTER_MAG_NEAREST, flags::FILTER_MAG_NEAREST | flags::MIPMAPS | flags::CLAMP_TO_EDGE];
    let mut managers = [TextureManager::new(), TextureManager::new()];
    let mut textures = Vec::new();
    let (mut lit, mut differ) = (0, 0);
    for frame in 0..4u32 {
        for _ in 0..5 {
            let n = textures.len() as u32;
            let [a, b] = managers.each_mut().map(|m| m.texture_from_pixels(&format!("crowd {n}"), 8, 8, pixels(n, 8), filters[n as usize % 5]));
            assert_eq!(a.id, b.id);
            textures.push(a);
        }
        if frame == 2 {
            for m in &mut managers {
                m.tex_image(textures[1].id.unwrap(), 4, 4, pixels(40, 4));
                m.tex_image(textures[2].id.unwrap(), 8, 8, pixels(41, 8));
            }
        }
        let mut dl = DrawList::default();
        dl.cmds.push(DrawCmd::Scene3DBegin { view_proj: at(0.0, 0.0, 1.0), clear: Some([0.0, 0.0, 0.0, 1.0]) });
        dl.cmds.push(DrawCmd::Scene3DEnd);
        for i in 0..150 {
            let mut f = |a: f32, b: f32| a + (b - a) * random(1000) as f32 / 1000.0;
            let mvp = at(f(-1.0, 1.0), f(-1.0, 1.0), f(0.05, 0.4));
            let tint = [f(0.2, 1.0), f(0.2, 1.0), f(0.2, 1.0)];
            let (target_depth, hue, alpha, scale) = (f(0.1, 0.9), f(-0.5, 0.5), f(0.4, 1.0), f(0.8, 1.2));
            let mut lights = [ModelLight::default(); 5];
            for l in &mut lights[..3] {
                l.direction = [f(-1.0, 1.0), f(-1.0, 1.0), f(0.1, 1.0)];
                l.colour = [f(0.0, 1.0), f(0.0, 1.0), f(0.0, 1.0)];
            }
            let ambient = [f(0.1, 0.6); 3];
            let mesh = &meshes[random(12) as usize];
            let DrawCmd::Model(mut m) = model(mesh, mvp, &bones[random(4) as usize], tint) else { unreachable!() };
            m.texture = (random(6) > 0).then(|| textures[random(textures.len() as u32) as usize].clone());
            (m.target_depth, m.hue, m.alpha, m.final_scale, m.lights, m.ambient) = (target_depth, hue, alpha, scale, lights, ambient);
            m.pass = match random(5) {
                0 => ModelPass::Item { cull: false },
                1 => ModelPass::Character { cull: true },
                _ => ModelPass::Character { cull: false },
            };
            dl.cmds.push(DrawCmd::Model(m));
            if i % 40 == 7 {
                dl.render_rect(random(80) as i32, random(80) as i32, 9, 9, Rgba(0.4, 0.8, 0.1, 0.5));
            }
        }
        let [a, b] = [(&mut crowd, 0), (&mut single, 1)].map(|(g, m)| {
            g.render_frame(&[(FrameParams::ui(SIDE, SIDE), &dl)], &mut managers[m]);
            g.read_pixels()
        });
        lit += a.chunks_exact(4).filter(|p| p[..3] != [0; 3]).count();
        differ += a.chunks_exact(4).zip(b.chunks_exact(4)).filter(|(a, b)| a != b).count();
    }
    assert!(lit > 4 * (SIDE * SIDE) as usize / 2, "only {lit} pixels were drawn");
    assert_eq!(differ, 0, "pixels that differ");
    assert_eq!((crowd.models.meshes.len(), single.models.meshes.len()), (0, 12), "each drew its own way");
}

/// What recording a horde costs the processor. For profiling:
/// `cargo test --release -p pz-gpu horde -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement"]
fn recording_a_horde() {
    for by_number in [false, true] {
    let mut g = Gpu::new_headless(64, 64).expect("a GPU");
    if !by_number {
        g.crowd = None;
    }
    println!("{}", if g.crowd.is_some() { "as a crowd" } else { "one by one" });
    let meshes: Vec<_> = (10..16).map(|i| square(i, MeshKind::Skinned)).collect();
    for characters in [500, 2000] {
        let mut dl = DrawList::default();
        for c in 0..characters {
            let bones = Rc::new(vec![at(c as f32, 0.0, 1.0); 60]);
            for m in &meshes {
                // Off the screen: only the recording counts.
                dl.cmds.push(model(m, at(9.0, 9.0, 0.1), &bones, [1.0; 3]));
            }
        }
        let mut tm = TextureManager::new();
        let mut best = f64::MAX;
        for _ in 0..12 {
            let start = std::time::Instant::now();
            g.render_frame(&[(FrameParams::ui(64, 64), &dl)], &mut tm);
            best = best.min(start.elapsed().as_secs_f64() * 1e3);
            g.read_pixels();
        }
        println!("{characters} characters, {} draws: {best:.2} ms", dl.cmds.len());
    }
    }
}
