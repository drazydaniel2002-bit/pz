//! Frame generation for the isometric world: images between two rendered
//! ones, so the screen shows two to four for each the game simulates and
//! draws. It runs on any GPU.
//!
//! The world is a flat scene seen by a camera that only slides and zooms,
//! and the engine knows where that camera was in each image. That motion is
//! applied as it is; a search on the GPU finds the motion of what moves by
//! itself (characters, zombies, vehicles), in the blocks where the two
//! images differ under the camera's motion. The UI is not part of it: it is
//! drawn on every image at its own resolution (see `Gpu::draw`).

use bytemuck::{Pod, Zeroable};

/// The world camera of a rendered image: a world pixel `w` shows at
/// `(w - offset) / zoom` on the screen (`IsoCamera.getOffX/getOffY` and the
/// zoom).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WorldView {
    pub offset: [f32; 2],
    pub zoom: f32,
}

/// The most images shown per rendered one.
pub const MAX_MULTIPLIER: u32 = 4;

/// Pixels a side of the blocks motion is searched for (`BLOCK`).
const BLOCK: u32 = 8;

const LUMA: wgpu::TextureFormat = wgpu::TextureFormat::R8Unorm;
const FLOW: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

/// `frame_gen.wgsl`'s uniform block.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable, PartialEq)]
struct Params {
    size: [f32; 2],
    shift: [f32; 2],
    scale: f32,
    t: f32,
    whole: f32,
    pad: f32,
}

/// The camera's motion between two views: `cur = scale * prev + shift` in
/// screen pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
struct CameraMotion {
    scale: f32,
    shift: [f32; 2],
}

impl CameraMotion {
    fn between(prev: WorldView, cur: WorldView) -> Self {
        let shift = std::array::from_fn(|i| (prev.offset[i] - cur.offset[i]) / cur.zoom);
        CameraMotion { scale: prev.zoom / cur.zoom, shift }
    }

    /// Whether every pixel moves by the same whole number of pixels.
    fn whole(self) -> bool {
        self.scale == 1.0 && self.shift.iter().all(|s| (s - s.round()).abs() < 1.0e-3)
    }

    /// Whether the two images still show the same place: the view moved
    /// less than a quarter of the screen and zoomed by less than a fifth.
    /// Otherwise (a teleport, a new game) nothing in between exists.
    fn continuous(self, width: u32, height: u32) -> bool {
        // The middle of the screen, so a zoom about it counts as no motion.
        let mid = [width as f32 / 2.0, height as f32 / 2.0];
        let moved: [f32; 2] = std::array::from_fn(|i| (self.scale * mid[i] + self.shift[i] - mid[i]).abs());
        self.scale.is_finite()
            && (0.8..=1.25).contains(&self.scale)
            && moved[0] < width as f32 / 4.0
            && moved[1] < height as f32 / 4.0
    }
}

/// One world image and its luma pyramid.
struct Image {
    color: wgpu::Texture,
    color_view: wgpu::TextureView,
    luma: [wgpu::TextureView; 3],
}

struct Targets {
    width: u32,
    height: u32,
    /// The previous and the current image; `FrameGen::cur` tells which.
    images: [Image; 2],
    flow: [wgpu::TextureView; 2],
    /// Stands in for the flow where a pass writes it.
    no_flow: wgpu::TextureView,
}

pub struct FrameGen {
    format: wgpu::TextureFormat,
    pyramid_layout: wgpu::BindGroupLayout,
    layout: wgpu::BindGroupLayout,
    to_luma: wgpu::RenderPipeline,
    half: wgpu::RenderPipeline,
    search: wgpu::RenderPipeline,
    refine: wgpu::RenderPipeline,
    settle: wgpu::RenderPipeline,
    between: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
    /// One per generated image, so a frame's passes share a submission.
    params: Vec<wgpu::Buffer>,
    targets: Option<Targets>,
    cur: usize,
    /// The view of the image drawn last, if it can be continued from.
    last_view: Option<WorldView>,
    motion: CameraMotion,
}

fn texture(device: &wgpu::Device, label: &str, format: wgpu::TextureFormat, width: u32, height: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d { width: width.max(1), height: height.max(1), depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

fn full_pass(enc: &mut wgpu::CommandEncoder, label: &str, pipeline: &wgpu::RenderPipeline, bind: &wgpu::BindGroup, target: &wgpu::TextureView) {
    let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(label),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: target,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    });
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, bind, &[]);
    pass.draw(0..3, 0..1);
}

impl FrameGen {
    /// `format` is the world images' and the outputs'.
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let module = |label: &str, src: &str| device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some(label), source: wgpu::ShaderSource::Wgsl(src.into()) });
        let pyramid = module("frame gen luma", include_str!("frame_gen_luma.wgsl"));
        let main = module("frame gen", include_str!("frame_gen.wgsl"));
        let tex = |binding: u32| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
            count: None,
        };
        let samp = |binding: u32| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        };
        let pyramid_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("frame gen luma"), entries: &[tex(0), samp(1)] });
        let mut entries = vec![
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<Params>() as u64) },
                count: None,
            },
            samp(1),
        ];
        entries.extend((2..=10).map(tex));
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("frame gen"), entries: &entries });
        let pipeline = |label: &str, module: &wgpu::ShaderModule, layout: &wgpu::BindGroupLayout, entry: &str, format: wgpu::TextureFormat| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some(label), bind_group_layouts: &[Some(layout)], immediate_size: 0 })),
                vertex: wgpu::VertexState { module, entry_point: Some("vs_full"), compilation_options: Default::default(), buffers: &[] },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState { format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("frame gen"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let params = (1..MAX_MULTIPLIER)
            .map(|_| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("frame gen"),
                    size: std::mem::size_of::<Params>() as u64,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                })
            })
            .collect();
        FrameGen {
            to_luma: pipeline("frame gen luma", &pyramid, &pyramid_layout, "fs_luma", LUMA),
            half: pipeline("frame gen half", &pyramid, &pyramid_layout, "fs_half", LUMA),
            search: pipeline("frame gen search", &main, &layout, "fs_search", FLOW),
            refine: pipeline("frame gen refine", &main, &layout, "fs_refine", FLOW),
            settle: pipeline("frame gen settle", &main, &layout, "fs_settle", FLOW),
            between: pipeline("frame gen between", &main, &layout, "fs_between", format),
            format,
            pyramid_layout,
            layout,
            sampler,
            params,
            targets: None,
            cur: 0,
            last_view: None,
            motion: CameraMotion { scale: 1.0, shift: [0.0; 2] },
        }
    }

    /// Forgets the last image: the next one has nothing before it.
    pub fn forget(&mut self) {
        self.last_view = None;
    }

    /// Starts the next world image, `width` x `height`: draw it into the
    /// returned texture, then call [`FrameGen::analyse`].
    pub fn next_image(&mut self, device: &wgpu::Device, width: u32, height: u32) -> &wgpu::Texture {
        if self.targets.as_ref().is_none_or(|t| (t.width, t.height) != (width, height)) {
            let view = |t: &wgpu::Texture| t.create_view(&Default::default());
            let image = || {
                let color = texture(device, "world image", self.format, width, height);
                Image {
                    color_view: view(&color),
                    color,
                    luma: std::array::from_fn(|i| view(&texture(device, "world luma", LUMA, width.div_ceil(2 << i), height.div_ceil(2 << i)))),
                }
            };
            let flow = || view(&texture(device, "world flow", FLOW, width.div_ceil(BLOCK), height.div_ceil(BLOCK)));
            self.targets = Some(Targets { width, height, images: [image(), image()], flow: [flow(), flow()], no_flow: view(&texture(device, "no flow", FLOW, 1, 1)) });
            self.last_view = None;
        }
        self.cur = 1 - self.cur;
        &self.targets.as_ref().expect("targets").images[self.cur].color
    }

    /// The current world image.
    pub fn current(&self) -> Option<&wgpu::TextureView> {
        self.targets.as_ref().map(|t| &t.images[self.cur].color_view)
    }

    /// Takes in the image just drawn, seen from `view`. True when images
    /// between the last one and it can be made.
    pub fn analyse(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, enc: &mut wgpu::CommandEncoder, view: WorldView) -> bool {
        let Some(t) = self.targets.as_ref() else { return false };
        let image = &t.images[self.cur];
        for level in 0..3 {
            let (src, pipeline) = match level {
                0 => (&image.color_view, &self.to_luma),
                _ => (&image.luma[level - 1], &self.half),
            };
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("frame gen luma"),
                layout: &self.pyramid_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(src) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                ],
            });
            full_pass(enc, "frame gen luma", pipeline, &bind, &image.luma[level]);
        }
        let Some(last) = self.last_view.replace(view) else { return false };
        self.motion = CameraMotion::between(last, view);
        if !self.motion.continuous(t.width, t.height) {
            return false;
        }
        self.write_params(queue, 0, 0.5);
        full_pass(enc, "frame gen search", &self.search, &self.bind(device, t, 0, &t.no_flow), &t.flow[0]);
        full_pass(enc, "frame gen refine", &self.refine, &self.bind(device, t, 0, &t.flow[0]), &t.flow[1]);
        full_pass(enc, "frame gen settle", &self.settle, &self.bind(device, t, 0, &t.flow[1]), &t.flow[0]);
        true
    }

    /// Draws image `index` (from 1) of `multiplier - 1` between the last
    /// two into `target`; only after [`FrameGen::analyse`] returned true.
    pub fn between(&self, device: &wgpu::Device, queue: &wgpu::Queue, enc: &mut wgpu::CommandEncoder, target: &wgpu::TextureView, index: u32, multiplier: u32) {
        let Some(t) = self.targets.as_ref() else { return };
        let slot = (index - 1) as usize;
        self.write_params(queue, slot, index as f32 / multiplier as f32);
        full_pass(enc, "frame gen between", &self.between, &self.bind(device, t, slot, &t.flow[0]), target);
    }

    fn write_params(&self, queue: &wgpu::Queue, slot: usize, t: f32) {
        let Some(targets) = self.targets.as_ref() else { return };
        let whole = self.motion.whole();
        let shift = if whole { self.motion.shift.map(f32::round) } else { self.motion.shift };
        let p = Params { size: [targets.width as f32, targets.height as f32], shift, scale: self.motion.scale, t, whole: if whole { 1.0 } else { 0.0 }, pad: 0.0 };
        queue.write_buffer(&self.params[slot], 0, bytemuck::bytes_of(&p));
    }

    fn bind(&self, device: &wgpu::Device, t: &Targets, params: usize, flow: &wgpu::TextureView) -> wgpu::BindGroup {
        let (prev, cur) = (&t.images[1 - self.cur], &t.images[self.cur]);
        let views = [
            &prev.color_view, &cur.color_view, &prev.luma[0], &cur.luma[0], &prev.luma[1], &cur.luma[1], &prev.luma[2], &cur.luma[2], flow,
        ];
        let mut entries = vec![
            wgpu::BindGroupEntry { binding: 0, resource: self.params[params].as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
        ];
        entries.extend(views.iter().enumerate().map(|(i, v)| wgpu::BindGroupEntry { binding: 2 + i as u32, resource: wgpu::BindingResource::TextureView(v) }));
        device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("frame gen"), layout: &self.layout, entries: &entries })
    }
}
