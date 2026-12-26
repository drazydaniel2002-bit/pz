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

/// What recording a horde costs the processor. For profiling:
/// `cargo test --release -p pz-gpu horde -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement"]
fn recording_a_horde() {
    let mut g = Gpu::new_headless(64, 64).expect("a GPU");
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
