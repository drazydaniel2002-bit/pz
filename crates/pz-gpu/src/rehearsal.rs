//! What a window does and a headless run does not, done without NVIDIA's card
//! nor a screen: the world drawn small and enlarged with the images before it
//! ([`crate::temporal`]), and the images made between two drawn ones
//! ([`crate::frame_gen`]). The tests and the engine's headless runs see with
//! it what a player with DLSS and generated images sees.

use crate::temporal::{Inputs, Temporal, Upscaler};
use crate::{headless_texture, Gpu, Target};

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
pub(crate) struct Plain {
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
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) enum Wrong {
    Nothing,
    Jitter,
    NoMotion,
}

impl Plain {
    pub(crate) fn new(g: &Gpu, ratio: f32, wrong: Wrong) -> Self {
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
        Plain { ratio, pipeline, kept: Vec::new(), params, wrong, queue: wgpu::Queue::clone(&g.queue) }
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

impl Gpu {
    /// Headless: from now on the world is drawn with `ratio` times fewer
    /// pixels a side and enlarged, and `images` are shown for each one drawn.
    pub fn rehearse(&mut self, ratio: Option<f32>, images: u32) {
        if !matches!(self.target, Target::Headless { .. }) {
            return;
        }
        if let Some(ratio) = ratio {
            let plain = Plain::new(self, ratio, Wrong::Nothing);
            self.temporal = Some(Temporal::new(&self.device, Box::new(plain)));
        }
        self.set_frame_generation(images);
        self.rehearsed = (1..images).map(|_| headless_texture(&self.device, self.format, self.width, self.height)).collect();
    }

    /// The images made between the last frame drawn and the one before.
    pub fn read_generated(&self) -> Vec<Vec<u8>> {
        self.rehearsed.iter().filter(|_| self.generated).filter_map(|t| self.read_texture_pixels(t).ok()).collect()
    }
}
