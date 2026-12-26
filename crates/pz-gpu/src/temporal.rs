//! The world drawn with fewer pixels than the screen and brought to its size
//! with those of the images before it, by NVIDIA's DLSS ([`crate::dlss`]).
//!
//! An upscaler of this kind needs each image drawn a fraction of a pixel
//! aside of the last one, and to know from where each pixel comes: the
//! camera's motion, which the engine tells, and that of the characters and
//! vehicles, which a mark in the stencil buffer tells apart from the rest.

use bytemuck::{Pod, Zeroable};
use rustc_hash::FxHashMap;

use crate::frame_gen::{CameraMotion, WorldView};
use crate::state;

const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::R32Float;
const MOTION: wgpu::TextureFormat = wgpu::TextureFormat::Rg16Float;

/// How many pixels the world is drawn with, of the screen's a side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpscaleQuality {
    /// All of them: only the edges get better.
    Native,
    /// Two of three.
    Quality,
    /// Four of seven.
    Balanced,
    /// One of two.
    Performance,
    /// One of three.
    UltraPerformance,
}

/// What draws the image at the screen's size.
pub trait Upscaler {
    /// Prepares for images of `size` and returns the size to draw at.
    fn prepare(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, size: [u32; 2]) -> Result<[u32; 2], String>;

    /// Draws `inputs` into their output: records into `enc`, or returns
    /// commands to submit right after it.
    fn upscale(&mut self, device: &wgpu::Device, enc: &mut wgpu::CommandEncoder, inputs: Inputs<'_>) -> Result<Option<wgpu::CommandBuffer>, String>;
}

/// An image and what goes with it. All have their first row at the bottom.
#[cfg_attr(not(feature = "dlss"), allow(dead_code))]
pub struct Inputs<'a> {
    pub color: &'a wgpu::TextureView,
    pub depth: &'a wgpu::TextureView,
    /// Pixels from each one to where it was in the image before.
    pub motion: &'a wgpu::TextureView,
    pub output: &'a wgpu::TextureView,
    /// How far the geometry is moved, in pixels of `color`.
    pub jitter: [f32; 2],
    /// Nothing before this image is of use.
    pub reset: bool,
}

/// How this frame's world is drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Plan {
    /// The screen's size, and that of the image drawn.
    pub screen: [u32; 2],
    pub render: [u32; 2],
    pub jitter: [f32; 2],
}

impl Plan {
    /// Pixels drawn for each one of the screen.
    pub fn scale(&self) -> [f32; 2] {
        std::array::from_fn(|i| self.render[i] as f32 / self.screen[i] as f32)
    }
}

/// Something that moves by itself, as this frame draws it.
#[derive(Clone, Copy, Debug)]
pub struct Mover {
    /// The same in every frame.
    pub id: u64,
    /// Where it stands on the screen, once something of it was drawn.
    pub at: Option<[f32; 2]>,
    /// How far from there it can reach, in world pixels: left, up, right,
    /// down.
    pub reach: [f32; 4],
}

impl Mover {
    pub fn new(id: u64) -> Self {
        Mover { id, at: None, reach: CHARACTER }
    }

    /// The mark of the frame's `n`th one in the stencil buffer. Two that
    /// share theirs are told apart by their boxes.
    pub fn mark(n: usize) -> u32 {
        (n % 255) as u32 + 1
    }
}

/// A character's reach, standing or fallen, and a vehicle's.
const CHARACTER: [f32; 4] = [130.0, 210.0, 130.0, 90.0];
pub const VEHICLE: [f32; 4] = [420.0, 380.0, 420.0, 280.0];

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct Params {
    pixels: [f32; 2],
    screen_height: f32,
    grow: f32,
    shift: [f32; 2],
    jitter: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
struct MoverBox {
    corners: [f32; 4],
    own: [f32; 2],
    mark: u32,
}

struct Targets {
    plan: ([u32; 2], [u32; 2]),
    depth: wgpu::TextureView,
    motion: wgpu::TextureView,
    output: wgpu::TextureView,
    /// What the screen pass reads the output with.
    bind: wgpu::BindGroup,
}

pub struct Temporal {
    upscaler: Box<dyn Upscaler>,
    layout: wgpu::BindGroupLayout,
    inputs: wgpu::RenderPipeline,
    movers: wgpu::RenderPipeline,
    params: wgpu::Buffer,
    boxes: Option<wgpu::Buffer>,
    targets: Option<Targets>,
    frame: u32,
    /// The image before: its camera, and where in the world things stood.
    last_view: Option<WorldView>,
    last_places: FxHashMap<u64, [f64; 2]>,
}

fn halton(mut i: u32, base: u32) -> f32 {
    let (mut f, mut r) = (1.0, 0.0);
    while i > 0 {
        f /= base as f32;
        r += f * (i % base) as f32;
        i /= base;
    }
    r
}

impl Temporal {
    pub fn new(device: &wgpu::Device, upscaler: Box<dyn Upscaler>) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("temporal"), source: wgpu::ShaderSource::Wgsl(include_str!("temporal.wgsl").into()) });
        let tex = |binding, sample_type| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: wgpu::BindingType::Texture { sample_type, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("temporal"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                tex(1, wgpu::TextureSampleType::Depth),
                tex(2, wgpu::TextureSampleType::Uint),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("temporal"), bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
        let pipeline = |vs: &str, fs: &str, buffers: &[Option<wgpu::VertexBufferLayout>], topology, formats: &[wgpu::TextureFormat]| {
            let targets: Vec<_> = formats.iter().map(|&f| Some(wgpu::ColorTargetState { format: f, blend: None, write_mask: wgpu::ColorWrites::ALL })).collect();
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("temporal"),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState { module: &module, entry_point: Some(vs), compilation_options: Default::default(), buffers },
                primitive: wgpu::PrimitiveState { topology, ..Default::default() },
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState { module: &module, entry_point: Some(fs), compilation_options: Default::default(), targets: &targets }),
                multiview_mask: None,
                cache: None,
            })
        };
        let boxes = wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<MoverBox>() as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x2, 2 => Uint32],
        };
        Temporal {
            upscaler,
            inputs: pipeline("vs_full", "fs_inputs", &[], wgpu::PrimitiveTopology::TriangleList, &[DEPTH, MOTION]),
            movers: pipeline("vs_mover", "fs_mover", &[Some(boxes)], wgpu::PrimitiveTopology::TriangleStrip, &[MOTION]),
            layout,
            params: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("temporal"),
                size: std::mem::size_of::<Params>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            boxes: None,
            targets: None,
            frame: 0,
            last_view: None,
            last_places: Default::default(),
        }
    }

    /// Forgets the last image: the next one has nothing before it.
    pub fn forget(&mut self) {
        self.last_view = None;
    }

    /// Starts an image for a screen of `size`; `bind` makes what the screen
    /// pass reads the enlarged one with.
    pub fn begin(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, size: [u32; 2], bind: impl FnOnce(&wgpu::TextureView) -> wgpu::BindGroup) -> Result<Plan, String> {
        if self.targets.as_ref().is_none_or(|t| t.plan.0 != size) {
            self.targets = None;
            self.forget();
            let render = self.upscaler.prepare(device, queue, size)?;
            let tex = |label, format, [width, height]: [u32; 2], usage| {
                device
                    .create_texture(&wgpu::TextureDescriptor {
                        label: Some(label),
                        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format,
                        usage: usage | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                        view_formats: &[],
                    })
                    .create_view(&Default::default())
            };
            let none = wgpu::TextureUsages::empty();
            let output = tex("upscaled", state::OFFSCREEN_COLOR_FORMAT, size, wgpu::TextureUsages::STORAGE_BINDING);
            // wgpu does not see DLSS write: a texture nobody drew into it
            // would clear when the screen pass reads it.
            let mut enc = device.create_command_encoder(&Default::default());
            enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("upscaled"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &output, depth_slice: None, resolve_target: None, ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store } })],
                ..Default::default()
            });
            queue.submit([enc.finish()]);
            self.targets = Some(Targets {
                plan: (size, render),
                depth: tex("upscale depth", DEPTH, render, none),
                motion: tex("upscale motion", MOTION, render, none),
                bind: bind(&output),
                output,
            });
        }
        let (screen, render) = self.targets.as_ref().expect("targets").plan;
        self.frame = self.frame.wrapping_add(1);
        // Every pixel of the screen gets samples of its own: eight, or more
        // the fewer the image has.
        let ratio = screen[0] as f32 / render[0] as f32;
        let i = self.frame % (8.0 * ratio * ratio).ceil() as u32 + 1;
        Ok(Plan { screen, render, jitter: [halton(i, 2) - 0.5, halton(i, 3) - 0.5] })
    }

    /// What the screen pass reads the enlarged image with.
    pub fn output(&self) -> Option<&wgpu::BindGroup> {
        self.targets.as_ref().map(|t| &t.bind)
    }

    /// Enlarges the image drawn as `plan` says into `color` and
    /// `depth_stencil`, seen from `view`.
    #[allow(clippy::too_many_arguments)]
    pub fn finish(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, enc: &mut wgpu::CommandEncoder, plan: Plan, view: WorldView, movers: &[Mover], color: &wgpu::TextureView, depth_stencil: &wgpu::Texture) -> Result<Option<wgpu::CommandBuffer>, String> {
        let before = self.last_view.replace(view).filter(|&last| CameraMotion::between(last, view).continuous(plan.screen[0], plan.screen[1]));
        let boxes = self.follow(view, before, movers);
        let Some(t) = self.targets.as_ref() else { return Ok(None) };
        let last = before.unwrap_or(view);
        let params = Params {
            pixels: plan.scale(),
            screen_height: plan.screen[1] as f32,
            grow: view.zoom / last.zoom - 1.0,
            shift: std::array::from_fn(|i| (view.offset[i] - last.offset[i]) / last.zoom),
            jitter: plan.jitter,
        };
        queue.write_buffer(&self.params, 0, bytemuck::bytes_of(&params));
        let aspect = |aspect| depth_stencil.create_view(&wgpu::TextureViewDescriptor { aspect, ..Default::default() });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("temporal"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: self.params.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&aspect(wgpu::TextureAspect::DepthOnly)) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&aspect(wgpu::TextureAspect::StencilOnly)) },
            ],
        });
        let to = |view, load| Some(wgpu::RenderPassColorAttachment { view, depth_slice: None, resolve_target: None, ops: wgpu::Operations { load, store: wgpu::StoreOp::Store } });
        let begin = |enc: &mut wgpu::CommandEncoder, targets: &[Option<wgpu::RenderPassColorAttachment<'_>>], pipeline: &wgpu::RenderPipeline| {
            let mut pass = enc
                .begin_render_pass(&wgpu::RenderPassDescriptor { label: Some("temporal"), color_attachments: targets, depth_stencil_attachment: None, timestamp_writes: None, occlusion_query_set: None, multiview_mask: None })
                .forget_lifetime();
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass
        };
        let clear = wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT);
        begin(enc, &[to(&t.depth, clear), to(&t.motion, clear)], &self.inputs).draw(0..3, 0..1);
        if !boxes.is_empty() {
            let bytes: &[u8] = bytemuck::cast_slice(&boxes);
            let size = bytes.len() as u64;
            let buffer = match self.boxes.take().filter(|b| b.size() >= size) {
                Some(b) => b,
                None => device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("movers"),
                    size: size.next_power_of_two(),
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }),
            };
            queue.write_buffer(&buffer, 0, bytes);
            let mut pass = begin(enc, &[to(&t.motion, wgpu::LoadOp::Load)], &self.movers);
            pass.set_vertex_buffer(0, buffer.slice(..));
            pass.draw(0..4, 0..boxes.len() as u32);
            drop(pass);
            self.boxes = Some(buffer);
        }
        let inputs = Inputs { color, depth: &t.depth, motion: &t.motion, output: &t.output, jitter: plan.jitter, reset: before.is_none() };
        self.upscaler.upscale(device, enc, inputs)
    }

    /// Notes where everything stands in the world and returns the boxes of
    /// what stood elsewhere in the image before.
    fn follow(&mut self, view: WorldView, before: Option<WorldView>, movers: &[Mover]) -> Vec<MoverBox> {
        let mut places = FxHashMap::with_capacity_and_hasher(movers.len(), Default::default());
        let mut boxes = Vec::new();
        for (n, m) in movers.iter().enumerate() {
            let Some(at) = m.at else { continue };
            let place: [f64; 2] = std::array::from_fn(|i| f64::from(at[i]) * f64::from(view.zoom) + f64::from(view.offset[i]));
            places.insert(m.id, place);
            let (Some(before), Some(last)) = (before, self.last_places.get(&m.id)) else { continue };
            let own: [f32; 2] = std::array::from_fn(|i| (last[i] - place[i]) as f32 / before.zoom);
            // What jumps to another place does not come from the last one.
            if own.iter().all(|d| d.abs() < 0.01) || own.iter().any(|d| d.abs() > 200.0) {
                continue;
            }
            let [left, up, right, down] = m.reach.map(|r| r / view.zoom);
            boxes.push(MoverBox { corners: [at[0] - left, at[1] - up, at[0] + right, at[1] + down], own, mark: Mover::mark(n) });
        }
        self.last_places = places;
        boxes
    }
}
