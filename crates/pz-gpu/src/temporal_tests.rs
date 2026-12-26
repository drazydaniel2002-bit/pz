//! The world drawn small and enlarged with the images before it. DLSS needs
//! NVIDIA's card, so what goes into it is judged with a plain upscaler that
//! reads the same: it can only rebuild the image drawn whole if the image is
//! moved, and the motion told, exactly as they should.

use std::rc::Rc;

use pz_render::model::{MeshData, MeshKind, ModelDraw, ModelLight, ModelPass};
use pz_render::{Rgba, ScreenParams};

use super::*;
use crate::temporal::{Inputs, Temporal, Upscaler};

const W: u32 = 384;
const H: u32 = 256;

const SHADER: &str = "
struct P { jitter: vec2<f32>, weight: f32, reset: f32 };
@group(0) @binding(0) var<uniform> p: P;
@group(0) @binding(1) var color: texture_2d<f32>;
@group(0) @binding(2) var motion: texture_2d<f32>;
@group(0) @binding(3) var before: texture_2d<f32>;
@group(0) @binding(4) var linear: sampler;
@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(f32(i & 1u) * 4.0 - 1.0, f32(i >> 1u) * 4.0 - 1.0, 0.0, 1.0);
}
struct Out { @location(0) shown: vec4<f32>, @location(1) kept: vec4<f32> };
@fragment fn fs(@builtin(position) at: vec4<f32>) -> Out {
    let small = vec2<f32>(textureDimensions(color));
    let whole = vec2<f32>(textureDimensions(before));
    let ratio = whole / small;
    // The pixel of the image that shows this place, and how far from it.
    let place = at.xy / ratio;
    let pixel = clamp(floor(place + p.jitter), vec2<f32>(0.0), small - 1.0);
    let c = textureLoad(color, vec2<i32>(pixel), 0);
    let away = (place - (pixel + 0.5 - p.jitter)) * ratio;
    let came = at.xy + textureLoad(motion, vec2<i32>(pixel), 0).xy * ratio;
    let near = exp(-4.0 * dot(away, away));
    var kept = vec4<f32>(c.rgb, 0.05);
    if p.reset == 0.0 && all(came >= vec2<f32>(0.0)) && all(came < whole) {
        // A whole step reads the very pixel.
        let h = textureSampleLevel(before, linear, came / whole, 0.0);
        let sum = h.a + near;
        kept = vec4<f32>((h.rgb * h.a + c.rgb * near) / sum, min(sum, p.weight));
    }
    var o: Out;
    o.shown = vec4<f32>(kept.rgb, 1.0);
    o.kept = kept;
    return o;
}
";

/// Adds up the images, each pixel by how close it was drawn to the place it
/// is of.
struct Plain {
    ratio: f32,
    pipeline: wgpu::RenderPipeline,
    kept: Vec<wgpu::TextureView>,
    params: wgpu::Buffer,
    /// Puts the jitter or the motion wrong, to see that it shows.
    wrong: Wrong,
    /// Returns its commands apart, as DLSS does.
    queue: wgpu::Queue,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Wrong {
    Nothing,
    Jitter,
    NoMotion,
}

impl Plain {
    fn new(g: &Gpu, ratio: f32, wrong: Wrong) -> Self {
        let module = g.device.create_shader_module(wgpu::ShaderModuleDescriptor { label: None, source: wgpu::ShaderSource::Wgsl(SHADER.into()) });
        let target = |format| Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL });
        let pipeline = g.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: None,
            layout: None,
            vertex: wgpu::VertexState { module: &module, entry_point: None, compilation_options: Default::default(), buffers: &[] },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: None,
                compilation_options: Default::default(),
                targets: &[target(wgpu::TextureFormat::Rgba8Unorm), target(wgpu::TextureFormat::Rgba16Float)],
            }),
            multiview_mask: None,
            cache: None,
        });
        let params = g.device.create_buffer(&wgpu::BufferDescriptor { label: None, size: 16, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        Plain { ratio, pipeline, kept: Vec::new(), params, wrong, queue: g.queue.clone() }
    }
}

impl Upscaler for Plain {
    fn prepare(&mut self, device: &wgpu::Device, _: &wgpu::Queue, size: [u32; 2]) -> Result<[u32; 2], String> {
        self.kept = (0..2)
            .map(|_| {
                device
                    .create_texture(&wgpu::TextureDescriptor {
                        label: None,
                        size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: wgpu::TextureFormat::Rgba16Float,
                        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                        view_formats: &[],
                    })
                    .create_view(&Default::default())
            })
            .collect();
        Ok(size.map(|s| (s as f32 / self.ratio).round() as u32))
    }

    fn upscale(&mut self, device: &wgpu::Device, _: &mut wgpu::CommandEncoder, i: Inputs<'_>) -> Result<Option<wgpu::CommandBuffer>, String> {
        self.kept.swap(0, 1);
        let sign = if self.wrong == Wrong::Jitter { -1.0 } else { 1.0 };
        self.queue.write_buffer(&self.params, 0, bytemuck::cast_slice(&[i.jitter[0] * sign, i.jitter[1] * sign, 12.0, f32::from(u8::from(i.reset))]));
        let mut enc = device.create_command_encoder(&Default::default());
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor { min_filter: wgpu::FilterMode::Linear, mag_filter: wgpu::FilterMode::Linear, ..Default::default() });
        // Without its motion each pixel is taken to come from itself.
        let still = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: i.motion.texture().size(),
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rg16Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let still = still.create_view(&Default::default());
        let motion = if self.wrong == Wrong::NoMotion { &still } else { i.motion };
        let view = |v| wgpu::BindingResource::TextureView(v);
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: self.params.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: view(i.color) },
                wgpu::BindGroupEntry { binding: 2, resource: view(motion) },
                wgpu::BindGroupEntry { binding: 3, resource: view(&self.kept[0]) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(&sampler) },
            ],
        });
        let to = |view| Some(wgpu::RenderPassColorAttachment { view, depth_slice: None, resolve_target: None, ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store } });
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor { color_attachments: &[to(i.output), to(&self.kept[1])], ..Default::default() });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
        }
        Ok(Some(enc.finish()))
    }
}

fn gpu(upscaler: Option<(f32, Wrong)>) -> Option<Gpu> {
    let mut g = Gpu::new_headless(W, H).map_err(|e| eprintln!("skipping: {e}")).ok()?;
    if let Some((ratio, wrong)) = upscaler {
        let plain = Plain::new(&g, ratio, wrong);
        g.temporal = Some(Temporal::new(&g.device, Box::new(plain)));
    }
    Some(g)
}

fn hash(x: i32, y: i32, n: i32) -> f32 {
    let h = (x.wrapping_mul(374_761_393) ^ y.wrapping_mul(668_265_263) ^ n.wrapping_mul(1_274_126_177)) as u32;
    let h = (h ^ (h >> 13)).wrapping_mul(1_103_515_245);
    ((h ^ (h >> 16)) & 0xFF) as f32 / 255.0
}

/// A character: a body and its clothes, of stripes three pixels wide.
fn body() -> [Rc<MeshData>; 2] {
    [stripes(1, 1, 1.0), stripes(2, 8, 0.5)]
}

fn stripes(id: u64, n: usize, wide: f32) -> Rc<MeshData> {
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    for i in 0..n {
        let at = |i: f32| i / n as f32 * 2.0 - 1.0;
        let (x0, x1) = (at(i as f32), at(i as f32 + wide));
        let n = (vertices.len() / 8) as u32;
        for [x, y] in [[x0, -1.0], [x1, -1.0], [x1, 1.0], [x0, 1.0]] {
            vertices.extend([x, y, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
        }
        indices.extend([n, n + 1, n + 2, n, n + 2, n + 3]);
    }
    Rc::new(MeshData { id: (1 << 60) + id, kind: MeshKind::Static, vertices, indices })
}

struct World {
    /// The world pixel at the screen's corner.
    camera: [f32; 2],
    zoom: f32,
    /// Characters, in world pixels.
    movers: Vec<(u64, [f32; 2])>,
}

fn frame(w: &World, body: &[Rc<MeshData>; 2]) -> DrawList {
    let mut dl = DrawList::default();
    // Powers of two, as the engine's: the screen is a part of it.
    dl.cmds.push(DrawCmd::OffscreenBegin { width: 512, height: 512 });
    dl.cmds.push(DrawCmd::Ortho { left: 0.0, right: W as f32, bottom: H as f32, top: 0.0, width: W, height: H });
    dl.cmds.extend([DrawCmd::DepthMask(true), DrawCmd::Clear(gl::COLOR_BUFFER_BIT | gl::DEPTH_BUFFER_BIT | gl::STENCIL_BUFFER_BIT)]);
    // Ground with detail as fine as the screen's pixels.
    let size = 5.0;
    let across = |side: u32| (side as f32 * w.zoom / size) as i32 + 2;
    for ty in 0..across(H) {
        for tx in 0..across(W) {
            let (gx, gy) = ((w.camera[0] / size).floor() as i32 + tx, (w.camera[1] / size).floor() as i32 + ty);
            let c = Rgba(0.1 + 0.8 * hash(gx, gy, 1), 0.1 + 0.8 * hash(gx, gy, 2), 0.1 + 0.8 * hash(gx, gy, 3), 1.0);
            let at = |g: i32, i: usize| (g as f32 * size - w.camera[i]) / w.zoom;
            let (x0, x1, y0, y1) = (at(gx, 0), at(gx + 1, 0), at(gy, 1), at(gy + 1, 1));
            let packed = pz_render::color_to_abgr(c.0, c.1, c.2, 1.0);
            dl.cmds.push(DrawCmd::WorldSprite(
                pz_render::Sprite { texture: None, x: [x0, x1, x1, x0], y: [y0, y0, y1, y1], u: [0.0; 4], v: [0.0; 4], color: [packed; 4], flipped: false },
                WorldShader::Default { z: 0.8 },
            ));
        }
    }
    for &(id, at) in &w.movers {
        let on = |i: usize, side: u32| (at[i] - w.camera[i]) / w.zoom / side as f32 * 2.0 - 1.0;
        let (sx, sy) = (24.0 / W as f32 / w.zoom * 2.0, 40.0 / H as f32 / w.zoom * 2.0);
        dl.cmds.push(DrawCmd::Mover(Some(id)));
        for (mesh, target_depth, tint) in [(&body[0], 0.31, [0.2, 0.1, 0.3]), (&body[1], 0.3, [1.0, 0.9, 0.2])] {
            dl.cmds.push(DrawCmd::Model(Box::new(ModelDraw {
                mesh: mesh.clone(),
                texture: None,
                mvp: [[sx, 0.0, 0.0, 0.0], [0.0, sy, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [on(0, W), -on(1, H), 0.0, 1.0]],
                transform: [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]],
                palette: Rc::new(Vec::new()),
                target_depth,
                final_scale: 1.0,
                uv_scale: [1.0, 1.0],
                lights: [ModelLight::default(); 5],
                ambient: [1.0; 3],
                tint,
                hue: 0.0,
                alpha: 1.0,
                pass: ModelPass::Character { cull: false },
            })));
        }
        dl.cmds.push(DrawCmd::Mover(None));
    }
    dl.cmds.extend([
        DrawCmd::OffscreenEnd,
        DrawCmd::Viewport { x: 0, y: 0, width: W, height: H },
        DrawCmd::Ortho { left: 0.0, right: W as f32, bottom: H as f32, top: 0.0, width: W, height: H },
        DrawCmd::WorldCamera { offset: w.camera, zoom: w.zoom },
        DrawCmd::ScreenPass { x: 0.0, y: 0.0, w: W as f32, h: H as f32, tex: [0.0, 0.0, W as f32, H as f32], params: ScreenParams::default() },
    ]);
    dl.render_rect(300, 10, 60, 20, Rgba(1.0, 0.0, 1.0, 1.0));
    dl
}

fn draw(g: &mut Gpu, w: &World, body: &[Rc<MeshData>; 2]) -> Vec<u8> {
    g.render_frame(&[(FrameParams { clear: Some([0.0, 0.0, 0.0, 1.0]), ..FrameParams::ui(W, H) }, &frame(w, body))], &mut TextureManager::new());
    assert!(g.error().is_none(), "{:?}", g.error());
    g.read_pixels()
}

/// The mean difference of a channel over a rectangle of the screen.
fn off(a: &[u8], b: &[u8], [x0, y0, x1, y1]: [u32; 4]) -> f64 {
    let mut sum = 0.0;
    for y in y0..y1 {
        for x in x0..x1 {
            for c in 0..3 {
                let i = ((y * W + x) * 4 + c) as usize;
                sum += f64::from(a[i].abs_diff(b[i]));
            }
        }
    }
    sum / f64::from((y1 - y0) * (x1 - x0) * 3)
}

/// The images `world` gives over 40 frames, enlarged from `ratio` times
/// fewer pixels a side: how far the last is from the one drawn whole, over
/// the rectangle.
fn far(ratio: f32, wrong: Wrong, world: &dyn Fn(f32) -> World, over: [u32; 4]) -> Option<f64> {
    let (mut g, mut whole) = (gpu(Some((ratio, wrong)))?, gpu(None)?);
    let body = body();
    let mut last = Vec::new();
    for i in 0..40 {
        last = draw(&mut g, &world(i as f32), &body);
        assert!(g.upscaled, "drawn whole");
    }
    let truth = draw(&mut whole, &world(39.0), &body);
    assert_eq!(off(&last, &truth, [302, 12, 358, 28]), 0.0, "the UI went through it");
    Some(off(&last, &truth, over))
}

/// Where something at `speed` pixels a frame is: always at a whole pixel,
/// in steps that are not all alike. At a steady half pixel of the small
/// image a frame the motion would undo the jitter, whose first number
/// changes sides every frame.
fn walked(speed: f32, t: f32) -> f32 {
    (speed * t).floor()
}

const GROUND: [u32; 4] = [40, 40, 280, 216];

#[test]
fn a_still_world_gets_the_detail_of_the_whole_one() {
    let world = |_| World { camera: [1000.0, 700.0], zoom: 1.0, movers: vec![(7, [1150.0, 820.0])] };
    for ratio in [1.5, 2.0, 3.0] {
        let (Some(right), Some(wrong)) = (far(ratio, Wrong::Nothing, &world, GROUND), far(ratio, Wrong::Jitter, &world, GROUND)) else { return };
        println!("still, {ratio}: {right:.2}, with the jitter reversed {wrong:.2}");
        assert!(right < 7.0 && right < wrong * 0.4, "{ratio}: {right} against {wrong}");
    }
}

#[test]
fn the_ground_is_followed_under_the_camera() {
    let world = |t: f32| World { camera: [1000.0 + walked(3.3, t), 700.0 - walked(1.7, t)], zoom: 1.0, movers: Vec::new() };
    let (Some(right), Some(wrong)) = (far(2.0, Wrong::Nothing, &world, GROUND), far(2.0, Wrong::NoMotion, &world, GROUND)) else { return };
    println!("camera: {right:.2}, without its motion {wrong:.2}");
    assert!(right < 10.0 && right < wrong * 0.3, "{right} against {wrong}");
}

/// Someone who walks while the camera moves another way: what is known of
/// them walks with them, and the ground they cross keeps its own.
#[test]
fn who_walks_is_followed_apart_from_the_ground() {
    let world = |t: f32| World {
        camera: [1000.0 + walked(1.3, t), 700.0 + walked(0.7, t)],
        zoom: 1.0,
        movers: vec![(7, [1100.0 + walked(4.6, t), 830.0 + walked(2.4, t)]), (300, [1320.0 - t, 790.0 + t]), (900, [1080.0, 740.0])],
    };
    let end = world(39.0);
    let at: [u32; 2] = std::array::from_fn(|i| (end.movers[0].1[i] - end.camera[i]) as u32);
    let them = [at[0] - 22, at[1] - 36, at[0] + 20, at[1] + 36];
    let (Some(right), Some(wrong)) = (far(2.0, Wrong::Nothing, &world, them), far(2.0, Wrong::NoMotion, &world, them)) else { return };
    println!("walker: {right:.2}, without motion {wrong:.2}");
    assert!(right < 9.0 && right < wrong * 0.4, "{right} against {wrong}");
    // The same numbers without telling who moves.
    let untold = |t: f32| World { movers: world(t).movers.into_iter().map(|(id, at)| (id + 1000 * t as u64, at)).collect(), ..world(t) };
    let untold = far(2.0, Wrong::Nothing, &untold, them).unwrap();
    println!("walker taken for ground: {untold:.2}");
    assert!(right < untold * 0.6, "{right} against {untold}");
}

/// The zoom changes a little every frame while the wheel turns.
#[test]
fn a_zoom_is_followed() {
    let world = |t: f32| {
        let zoom = 1.0 + 0.004 * t;
        World { camera: [1000.0 - W as f32 / 2.0 * zoom, 700.0 - H as f32 / 2.0 * zoom], zoom, movers: Vec::new() }
    };
    let (Some(right), Some(wrong)) = (far(2.0, Wrong::Nothing, &world, GROUND), far(2.0, Wrong::NoMotion, &world, GROUND)) else { return };
    println!("zoom: {right:.2}, without its motion {wrong:.2}");
    assert!(right < wrong * 0.7, "{right} against {wrong}");
}

/// A jump leaves nothing of the place before, and split screen or a menu
/// without a world are drawn as always.
#[test]
fn nothing_is_kept_through_a_jump() {
    let (Some(mut g), Some(mut fresh)) = (gpu(Some((2.0, Wrong::Nothing))), gpu(Some((2.0, Wrong::Nothing)))) else { return };
    let body = body();
    let at = |x: f32| World { camera: [x, 700.0], zoom: 1.0, movers: Vec::new() };
    for _ in 0..5 {
        draw(&mut g, &at(1000.0), &body);
    }
    // As many images as `g`, so both are at the same step of the jitter.
    for i in 0..5 {
        draw(&mut fresh, &at(20_000.0 + 5000.0 * i as f32), &body);
    }
    assert!(draw(&mut g, &at(5000.0), &body) == draw(&mut fresh, &at(5000.0), &body), "something of the place before stayed");
    let mut whole = gpu(None).unwrap();
    let mut halves = frame(&at(5000.0), &body);
    for c in &mut halves.cmds {
        if let DrawCmd::ScreenPass { w, tex, .. } = c {
            (*w, tex[2]) = (W as f32 / 2.0, W as f32 / 2.0);
        }
    }
    let params = FrameParams { clear: Some([0.0, 0.0, 0.0, 1.0]), ..FrameParams::ui(W, H) };
    for g in [&mut g, &mut whole] {
        g.render_frame(&[(params, &halves)], &mut TextureManager::new());
    }
    assert!(!g.upscaled && g.read_pixels() == whole.read_pixels());
}

/// The save's picture is taken from the small image, at the same place.
#[test]
fn a_thumbnail_is_of_the_same_place() {
    let (Some(mut g), Some(mut whole)) = (gpu(Some((1.5, Wrong::Nothing))), gpu(None)) else { return };
    let body = body();
    let world = World { camera: [1000.0, 700.0], zoom: 1.0, movers: vec![(7, [1192.0, 828.0])] };
    let mut take = |g: &mut Gpu| {
        draw(g, &world, &body);
        g.read_offscreen_thumbnail(64, 0, ScreenParams::default()).unwrap().expect("a world")
    };
    let (small, full) = (take(&mut g), take(&mut whole));
    let mean = |a: &[u8], b: &[u8]| a.iter().zip(b).map(|(x, y)| f64::from(x.abs_diff(*y))).sum::<f64>() / a.len() as f64;
    let moved: Vec<u8> = full[4 * 12..].iter().copied().chain(full[..4 * 12].iter().copied()).collect();
    let (here, elsewhere) = (mean(&small, &full), mean(&small, &moved));
    println!("thumbnail: {here:.2}, twelve pixels away {elsewhere:.2}");
    assert!(here < elsewhere * 0.6);
}

/// Where there is no DLSS the reason is known, and nothing else changes.
#[test]
fn without_an_rtx_card_there_is_a_reason() {
    let card = Gpu::new_headless(16, 16).ok().map(|g| g.device.adapter_info().vendor);
    if card == Some(0x10DE) {
        return;
    }
    let why = dlss::instance().and_then(|i| {
        let adapter = pollster::block_on(i.request_adapter(&Default::default())).map_err(|e| e.to_string())?;
        dlss::device(&adapter, &device_descriptor(&adapter)).map(|_| ())
    });
    println!("no DLSS: {why:?}");
    assert!(why.is_err_and(|w| !w.is_empty()));
}
