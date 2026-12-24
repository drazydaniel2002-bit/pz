//! Generated images against the ones the scene really has in between: a
//! textured ground sliding under the camera and sprites moving by
//! themselves, drawn at the two ends and at the wanted moment.

use super::frame_gen::{FrameGen, WorldView};
use super::*;
use pz_render::Rgba;

const W: u32 = 640;
const H: u32 = 384;

/// A repeatable value per lattice point.
fn hash(x: i32, y: i32, seed: u32) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x9E37_79B1) ^ (y as u32).wrapping_mul(0x85EB_CA77) ^ seed.wrapping_mul(0xC2B2_AE3D);
    h = (h ^ (h >> 15)).wrapping_mul(0x2C1B_3C6D);
    h = (h ^ (h >> 12)).wrapping_mul(0x297A_2D39);
    ((h ^ (h >> 15)) & 0xFFFF) as f32 / 65535.0
}

/// Smooth noise plus grain, as painted floor tiles have.
fn noise(x: f32, y: f32, seed: u32) -> f32 {
    let mut v = 0.0;
    for (size, weight) in [(24.0f32, 0.5f32), (7.0, 0.3), (2.0, 0.2)] {
        let (gx, gy) = (x / size, y / size);
        let (ix, iy) = (gx.floor(), gy.floor());
        let (fx, fy) = (gx - ix, gy - iy);
        let at = |dx: i32, dy: i32| hash(ix as i32 + dx, iy as i32 + dy, seed);
        let top = at(0, 0) * (1.0 - fx) + at(1, 0) * fx;
        let bottom = at(0, 1) * (1.0 - fx) + at(1, 1) * fx;
        v += weight * (top * (1.0 - fy) + bottom * fy);
    }
    v
}

#[derive(Clone, Copy)]
struct Mover {
    /// Screen position at t = 0 and motion until t = 1.
    at: [f32; 2],
    by: [f32; 2],
    half: [f32; 2],
    color: [f32; 3],
}

struct Scene {
    camera: [f32; 2],
    camera_by: [f32; 2],
    movers: Vec<Mover>,
}

impl Scene {
    fn image(&self, t: f32) -> Vec<u8> {
        let mut out = Vec::with_capacity((W * H * 4) as usize);
        let cam: [f32; 2] = std::array::from_fn(|i| self.camera[i] + (self.camera_by[i] * t).round_ties_even());
        for y in 0..H {
            for x in 0..W {
                let (sx, sy) = (x as f32, y as f32);
                let n = noise(sx + cam[0], sy + cam[1], 1);
                let mut c = [0.18 + 0.35 * n, 0.25 + 0.40 * n, 0.12 + 0.25 * n];
                for (i, m) in self.movers.iter().enumerate() {
                    let p: [f32; 2] = std::array::from_fn(|k| m.at[k].round() + (m.by[k] * t).round_ties_even());
                    let (dx, dy) = (sx - p[0], sy - p[1]);
                    // A standing capsule.
                    let over = (dy.abs() - (m.half[1] - m.half[0])).max(0.0);
                    if dx * dx + over * over < m.half[0] * m.half[0] {
                        let s = 0.55 + 0.45 * noise(dx + 100.0, dy + 100.0, 7 + i as u32);
                        c = m.color.map(|v| v * s);
                    }
                }
                out.extend(c.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8));
                out.push(255);
            }
        }
        out
    }

    fn view(&self, t: f32) -> WorldView {
        WorldView { offset: std::array::from_fn(|i| (self.camera[i] + self.camera_by[i] * t).round()), zoom: 1.0 }
    }
}

/// Mean squared error to decibels, over the pixels `only` picks.
fn psnr(a: &[u8], b: &[u8], only: impl Fn(usize) -> bool) -> f64 {
    let (mut sum, mut n) = (0.0, 0.0);
    for (i, (x, y)) in a.chunks_exact(4).zip(b.chunks_exact(4)).enumerate() {
        if only(i) {
            for k in 0..3 {
                sum += (f64::from(x[k]) - f64::from(y[k])).powi(2);
                n += 1.0;
            }
        }
    }
    if sum == 0.0 {
        return 99.0;
    }
    10.0 * (255.0f64 * 255.0 * f64::max(n, 1.0) / sum).log10()
}

fn gpu() -> Option<Gpu> {
    match Gpu::new_headless(W, H) {
        Ok(g) => Some(g),
        Err(e) => {
            eprintln!("skipped: {e}");
            None
        }
    }
}

fn upload(g: &Gpu, texture: &wgpu::Texture, pixels: &[u8]) {
    g.upload_level(texture, 0, W, H, pixels);
}

/// The images generated between the scene's two ends.
fn generate(g: &Gpu, first: &[u8], second: &[u8], views: [WorldView; 2], multiplier: u32) -> Option<Vec<Vec<u8>>> {
    let mut fg = FrameGen::new(&g.device, wgpu::TextureFormat::Rgba8Unorm);
    let mut ready = false;
    let mut enc = g.device.create_command_encoder(&Default::default());
    for (pixels, view) in [(first, views[0]), (second, views[1])] {
        upload(g, fg.next_image(&g.device, W, H), pixels);
        enc = g.device.create_command_encoder(&Default::default());
        ready = fg.analyse(&g.device, &g.queue, &mut enc, view);
        if !std::ptr::eq(pixels, second) {
            g.queue.submit([enc.finish()]);
            enc = g.device.create_command_encoder(&Default::default());
        }
    }
    if !ready {
        return None;
    }
    let outs: Vec<wgpu::Texture> = (1..multiplier).map(|_| headless_texture(&g.device, wgpu::TextureFormat::Rgba8Unorm, W, H)).collect();
    for (i, out) in outs.iter().enumerate() {
        fg.between(&g.device, &g.queue, &mut enc, &out.create_view(&Default::default()), i as u32 + 1, multiplier);
    }
    g.queue.submit([enc.finish()]);
    Some(outs.iter().map(|o| g.read_texture_pixels(o).expect("readback")).collect())
}

fn mix_images(a: &[u8], b: &[u8]) -> Vec<u8> {
    a.iter().zip(b).map(|(a, b)| ((u16::from(*a) + u16::from(*b)) / 2) as u8).collect()
}

/// A street: the camera follows a running player, zombies shamble, a car
/// crosses fast.
fn street() -> Scene {
    let zombie = |x: f32, y: f32, by: [f32; 2]| Mover { at: [x, y], by, half: [11.0, 30.0], color: [0.75, 0.80, 0.62] };
    let cam = [12.0, -6.0];
    // A zombie's own steps, on top of the ground sliding under the camera.
    let walk = |x: f32, y: f32| [x - cam[0], y - cam[1]];
    Scene {
        camera: [900.0, 500.0],
        camera_by: cam,
        movers: vec![
            zombie(120.0, 100.0, walk(4.0, 2.0)),
            zombie(200.0, 260.0, walk(-3.0, 1.0)),
            zombie(430.0, 80.0, walk(2.0, -4.0)),
            zombie(520.0, 290.0, walk(-5.0, -2.0)),
            Mover { at: [320.0, 192.0], by: [0.0, 0.0], half: [13.0, 34.0], color: [0.95, 0.35, 0.25] },
            Mover { at: [330.0, 320.0], by: walk(34.0, 10.0), half: [34.0, 36.0], color: [0.25, 0.40, 0.95] },
        ],
    }
}

/// Zoomed out over a horde: many small bodies, overlapping, each with its
/// own steps, while the camera follows a running player.
fn horde() -> Scene {
    let cam = [9.0, 5.0];
    let movers = (0..90)
        .map(|i| {
            let r = |k: i32| hash(i, k, 99);
            let by = [(r(2) * 8.0 - 4.0).round() - cam[0], (r(3) * 6.0 - 3.0).round() - cam[1]];
            Mover { at: [r(0) * W as f32, r(1) * H as f32], by, half: [6.0, 16.0], color: [0.45 + 0.5 * r(4), 0.45 + 0.4 * r(5), 0.4 + 0.4 * r(6)] }
        })
        .collect();
    Scene { camera: [300.0, 700.0], camera_by: cam, movers }
}

struct Quality {
    whole: f64,
    moving: f64,
    repeated: f64,
    mixed: f64,
}

/// The image generated half-way through `scene` against the real one.
fn quality(g: &Gpu, name: &str, scene: &Scene) -> Quality {
    let (a, b, truth) = (scene.image(0.0), scene.image(1.0), scene.image(0.5));
    let made = generate(g, &a, &b, [scene.view(0.0), scene.view(1.0)], 2).expect("continuous").remove(0);
    let mix = mix_images(&a, &b);
    if let Some(dir) = std::env::var_os("PZ_FRAME_GEN_OUT") {
        let dir = std::path::PathBuf::from(dir).join(name);
        std::fs::create_dir_all(&dir).unwrap();
        for (name, px) in [("before", &a), ("real", &truth), ("generated", &made), ("after", &b), ("mixed", &mix)] {
            let mut e = png::Encoder::new(std::fs::File::create(dir.join(format!("{name}.png"))).unwrap(), W, H);
            e.set_color(png::ColorType::Rgba);
            e.write_header().unwrap().write_image_data(px).unwrap();
        }
    }
    // Where something moves by itself in any of the three images.
    let still = Scene { movers: Vec::new(), ..*scene };
    let ground = [still.image(0.0), still.image(1.0), still.image(0.5)];
    let objects: Vec<bool> = (0..(W * H) as usize)
        .map(|i| [&a, &b, &truth].iter().zip(&ground).any(|(s, g)| s[i * 4..i * 4 + 3] != g[i * 4..i * 4 + 3]))
        .collect();
    let q = Quality {
        whole: psnr(&made, &truth, |_| true),
        moving: psnr(&made, &truth, |i| objects[i]),
        repeated: psnr(&a, &truth, |i| objects[i]),
        mixed: psnr(&mix, &truth, |i| objects[i]),
    };
    eprintln!("frame gen, {name}: {:.1} dB whole image; where things move {:.1} dB (last image repeated {:.1}, both mixed {:.1})", q.whole, q.moving, q.repeated, q.mixed);
    q
}

#[test]
fn generated_images_match_the_scene_in_between() {
    let Some(g) = gpu() else { return };
    let q = quality(&g, "street", &street());
    assert!(q.whole > 36.0 && q.moving > 26.0, "{:.1} {:.1}", q.whole, q.moving);
    assert!(q.moving > q.mixed + 6.0 && q.moving > q.repeated + 6.0);
    let q = quality(&g, "horde", &horde());
    assert!(q.whole > 26.0 && q.moving > 20.0, "{:.1} {:.1}", q.whole, q.moving);
    assert!(q.moving > q.mixed + 3.0 && q.moving > q.repeated + 3.0);
}

#[test]
fn ground_under_the_camera_is_exact() {
    let Some(g) = gpu() else { return };
    let scene = Scene { camera: [40.0, 40.0], camera_by: [16.0, 8.0], movers: Vec::new() };
    let made = generate(&g, &scene.image(0.0), &scene.image(1.0), [scene.view(0.0), scene.view(1.0)], 4).expect("continuous");
    assert_eq!(made.len(), 3);
    for (i, m) in made.iter().enumerate() {
        let t = (i + 1) as f32 / 4.0;
        let truth = scene.image(t);
        // The border the camera uncovers is in one of the two images only
        // (and two corners in neither).
        let both = |p: usize| {
            let at = [(p as u32 % W) as f32, (p as u32 / W) as f32];
            (0..2).all(|k| at[k] + scene.camera_by[k] * t < [W, H][k] as f32 && at[k] - scene.camera_by[k] * (1.0 - t) >= 0.0)
        };
        let wrong = (0..(W * H) as usize).filter(|&p| m[p * 4..p * 4 + 4] != truth[p * 4..p * 4 + 4]);
        let (seen, border): (Vec<usize>, Vec<usize>) = wrong.partition(|&p| both(p));
        assert!(seen.is_empty(), "image {} of 3: {} pixels both images show differ from the scene", i + 1, seen.len());
        assert!(border.len() < 200, "image {} of 3: {} border pixels differ", i + 1, border.len());
    }
}

#[test]
fn a_teleport_has_nothing_in_between() {
    let Some(g) = gpu() else { return };
    let scene = Scene { camera: [0.0, 0.0], camera_by: [400.0, 0.0], movers: Vec::new() };
    assert!(generate(&g, &scene.image(0.0), &scene.image(1.0), [scene.view(0.0), scene.view(1.0)], 2).is_none());
}

/// A frame as the engine records it: the world of coloured tiles through
/// the offscreen buffer and the screen pass, then a UI window.
fn recorded_frame(camera: [f32; 2], ui: Rgba) -> DrawList {
    let mut dl = DrawList::default();
    dl.cmds.push(DrawCmd::OffscreenBegin { width: W, height: H });
    for ty in 0..=(H as i32 / 16 + 1) {
        for tx in 0..=(W as i32 / 16 + 1) {
            let (wx, wy) = ((camera[0] / 16.0).floor() as i32 + tx, (camera[1] / 16.0).floor() as i32 + ty);
            let c = Rgba(0.2 + 0.6 * hash(wx, wy, 1), 0.2 + 0.6 * hash(wx, wy, 2), 0.2 + 0.6 * hash(wx, wy, 3), 1.0);
            dl.render_rect(wx * 16 - camera[0] as i32, wy * 16 - camera[1] as i32, 16, 16, c);
        }
    }
    dl.cmds.push(DrawCmd::OffscreenEnd);
    dl.cmds.push(DrawCmd::WorldCamera { offset: camera, zoom: 1.0 });
    dl.cmds.push(DrawCmd::ScreenPass { x: 0.0, y: 0.0, w: W as f32, h: H as f32, tex: [0.0, 0.0, W as f32, H as f32], params: pz_render::ScreenParams::default() });
    dl.render_rect(200, 100, 120, 80, ui);
    dl
}

/// Draws the frame with one generated image before it; the drawn and the
/// generated image, if there was one.
fn draw_with_one_between(g: &mut Gpu, dl: &DrawList) -> (Vec<u8>, Option<Vec<u8>>) {
    let mut tm = TextureManager::new();
    let target = || headless_texture(&g.device, g.format, W, H);
    let (drawn, between) = (target(), target());
    let view = |t: &wgpu::Texture| t.create_view(&Default::default());
    let params = FrameParams { clear: Some([0.0, 0.0, 0.0, 1.0]), ..FrameParams::ui(W, H) };
    let made = g.draw(&[(params, dl)], &mut tm, &view(&drawn), &[view(&between)]);
    (g.read_texture_pixels(&drawn).unwrap(), made.then(|| g.read_texture_pixels(&between).unwrap()))
}

/// Through the engine's own frame: the generated image shows the world
/// half-way and the UI of the new frame untouched, and the drawn frame is
/// the one drawn without frame generation.
#[test]
fn the_ui_stays_out_of_the_generated_world() {
    let Some(mut g) = gpu() else { return };
    let red = Rgba(1.0, 0.0, 0.0, 1.0);
    let plain = |camera: [f32; 2], ui: Rgba| {
        let mut g = gpu().unwrap();
        let params = FrameParams { clear: Some([0.0, 0.0, 0.0, 1.0]), ..FrameParams::ui(W, H) };
        g.render_frame(&[(params, &recorded_frame(camera, ui))], &mut TextureManager::new());
        g.read_pixels()
    };
    g.set_frame_generation(2);
    let (first, none) = draw_with_one_between(&mut g, &recorded_frame([64.0, 32.0], Rgba(0.0, 0.0, 1.0, 1.0)));
    assert!(none.is_none(), "nothing comes before the first frame");
    assert!(first == plain([64.0, 32.0], Rgba(0.0, 0.0, 1.0, 1.0)));
    let (second, made) = draw_with_one_between(&mut g, &recorded_frame([72.0, 36.0], red));
    assert!(second == plain([72.0, 36.0], red), "the drawn frame changed");
    let made = made.expect("a generated image");
    let half = plain([68.0, 34.0], red);
    // The screen pass rounds a row of the drawn frames differently now and
    // then, so the world is held to the three frames drawn for real: the
    // two around it, moved half-way, and the one in the middle.
    let world = |img: &[u8], x: u32, y: u32, c: usize| img[((y * W + x) * 4) as usize + c];
    let ui = |x: u32, y: u32| (196..324).contains(&x) && (96..184).contains(&y);
    let places = || (4..H - 4).flat_map(|y| (8..W - 8).map(move |x| (x, y)));
    let wrong = |image: &[u8]| {
        places().filter(|&(x, y)| (0..3).any(|c| {
            let (got, middle) = (world(image, x, y, c), world(&half, x, y, c));
            if (200..320).contains(&x) && (100..180).contains(&y) {
                return got != middle;
            }
            let mut seen = vec![middle];
            if !ui(x + 4, y + 2) {
                seen.push(world(&first, x + 4, y + 2, c));
            }
            if !ui(x - 4, y - 2) {
                seen.push(world(&second, x - 4, y - 2, c));
            }
            let (low, high) = (*seen.iter().min().unwrap(), *seen.iter().max().unwrap());
            got.saturating_add(8) < low || got > high.saturating_add(8)
        })).count()
    };
    // Two motions that explain a pixel equally well are told apart by the
    // last bit, which each driver rounds its own way: now and then one takes
    // the other. Mixing the two frames gets a good part of the image wrong.
    let (all, off, mixed) = (places().count(), wrong(&made), wrong(&mix_images(&first, &second)));
    println!("of {all} pixels, {off} that no drawn frame shows; {mixed} when mixed");
    assert!(off * 10_000 <= all, "{off} pixels of {all} that no drawn frame shows");
    assert!(mixed * 20 > all, "only {mixed} pixels of {all} are wrong in a plain mix");
    // A menu has no world: nothing to generate, and nothing to follow.
    let mut menu = DrawList::default();
    menu.render_rect(10, 10, 50, 50, red);
    assert!(draw_with_one_between(&mut g, &menu).1.is_none());
    assert!(draw_with_one_between(&mut g, &recorded_frame([72.0, 36.0], red)).1.is_none());
}
