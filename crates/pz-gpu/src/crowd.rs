//! Drawing a crowd: thousands of model draws without binding anything
//! between one and the next.
//!
//! Every mesh lives in one vertex and one index buffer, every texture in one
//! array, and the frame's uniform blocks and bones are read by number; a
//! draw's number is its instance. What the card draws is what the draws one
//! by one of [`crate::model`] give, in the same order; only the processor's
//! work changes. A card without texture arrays draws one by one.

use pz_render::model::{MeshData, MeshKind, ModelPass};
use rustc_hash::FxHashMap;

use crate::model::{self, ModelUniforms, Palette, SKINNED_VERTEX};
use crate::state::TargetKind;
use crate::Filter;

/// Textures one frame's crowd can show; the models past them are drawn one
/// by one.
const MAX_TEXTURES: u32 = 16_384;
/// Every [`Filter`].
pub const SAMPLERS: u32 = 16;
/// Floats of a vertex, a [`MeshKind::Skinned`] one.
const VERTEX: usize = 16;

/// What the device must have, besides room for the [`textures`].
pub fn features() -> wgpu::Features {
    wgpu::Features::TEXTURE_BINDING_ARRAY
        | wgpu::Features::SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING
        | wgpu::Features::PARTIALLY_BOUND_BINDING_ARRAY
}

/// How many textures the array of a device with `limits` holds, or `None`
/// if it cannot draw crowds.
pub fn textures(features: wgpu::Features, limits: &wgpu::Limits) -> Option<u32> {
    // The samplers count as elements too.
    let n = limits.max_binding_array_elements_per_shader_stage.saturating_sub(SAMPLERS).min(MAX_TEXTURES);
    (features.contains(self::features())
        && n >= 1024
        && limits.max_binding_array_sampler_elements_per_shader_stage >= SAMPLERS
        && limits.max_storage_buffers_per_shader_stage >= 2)
        .then_some(n)
}

/// A mesh's place in the shared buffers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Span {
    pub first: u32,
    pub count: u32,
    pub base: i32,
}

/// A buffer that only grows, filled from the start.
struct Arena {
    buffer: wgpu::Buffer,
    used: u64,
    usage: wgpu::BufferUsages,
}

impl Arena {
    fn new(device: &wgpu::Device, usage: wgpu::BufferUsages, size: u64) -> Self {
        let usage = usage | wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor { label: Some("crowd meshes"), size, usage, mapped_at_creation: false });
        Arena { buffer, used: 0, usage }
    }

    /// Puts `data` after what there is and returns where, or `None` if the
    /// device allows no buffer that large.
    fn push(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, data: &[u8]) -> Option<u64> {
        let (at, end) = (self.used, self.used + data.len() as u64);
        if end > self.buffer.size() {
            let size = end.next_power_of_two().min(device.limits().max_buffer_size);
            if size < end {
                return None;
            }
            let larger = device.create_buffer(&wgpu::BufferDescriptor { label: Some("crowd meshes"), size, usage: self.usage, mapped_at_creation: false });
            let mut enc = device.create_command_encoder(&Default::default());
            enc.copy_buffer_to_buffer(&self.buffer, 0, &larger, 0, at);
            queue.submit([enc.finish()]);
            self.buffer = larger;
        }
        queue.write_buffer(&self.buffer, at, data);
        self.used = end;
        Some(at)
    }
}

/// The pass, the target, and whether it marks its pixels
/// ([`crate::state::mark`]).
pub type CrowdKey = (ModelPass, TargetKind, bool);

pub struct Crowd {
    blocks_layout: wgpu::BindGroupLayout,
    textures_layout: wgpu::BindGroupLayout,
    layout: wgpu::PipelineLayout,
    module: wgpu::ShaderModule,
    pub pipelines: FxHashMap<CrowdKey, wgpu::RenderPipeline>,
    samplers: Vec<wgpu::Sampler>,
    vertices: Arena,
    indices: Arena,
    /// Where each mesh is; `None` for one that does not fit.
    meshes: FxHashMap<u64, Option<Span>>,
    /// The texture array: first the white one, for the models without any.
    views: Vec<wgpu::TextureView>,
    slots: FxHashMap<u32, u32>,
    free: Vec<u32>,
    capacity: u32,
    /// The array as the card has it; `None` after a change.
    textures: Option<wgpu::BindGroup>,
}

impl Crowd {
    /// `sampler` makes the sampler of a [`Filter`]; `white` is what a model
    /// without a texture shows.
    pub fn new(device: &wgpu::Device, capacity: u32, sampler: &mut dyn FnMut(Filter) -> wgpu::Sampler, white: wgpu::TextureView) -> Self {
        let storage = |binding, visibility, size: usize| wgpu::BindGroupLayoutEntry {
            binding,
            visibility,
            ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: wgpu::BufferSize::new(size as u64) },
            count: None,
        };
        let blocks_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("crowd"),
            entries: &[
                storage(0, wgpu::ShaderStages::VERTEX_FRAGMENT, std::mem::size_of::<ModelUniforms>()),
                storage(1, wgpu::ShaderStages::VERTEX, std::mem::size_of::<Palette>()),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: std::num::NonZeroU32::new(SAMPLERS),
                },
            ],
        });
        let textures_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("crowd textures"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                count: std::num::NonZeroU32::new(capacity),
            }],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("crowd"),
            bind_group_layouts: &[Some(&blocks_layout), Some(&textures_layout)],
            immediate_size: 0,
        });
        let preamble = include_str!("model_all.wgsl").replace("TEXTURES", &capacity.to_string());
        let module = model::shader(device, "crowd", &preamble, "model_blocks[draw]", "bones_blocks[model_blocks[draw].ids.z]");
        Crowd {
            blocks_layout,
            textures_layout,
            layout,
            module,
            pipelines: Default::default(),
            samplers: (0..SAMPLERS).map(|i| sampler((i & 1 != 0, i & 2 != 0, i & 4 != 0, i & 8 != 0))).collect(),
            vertices: Arena::new(device, wgpu::BufferUsages::VERTEX, 16 << 20),
            indices: Arena::new(device, wgpu::BufferUsages::INDEX, 4 << 20),
            meshes: Default::default(),
            views: vec![white],
            slots: Default::default(),
            free: Vec::new(),
            capacity,
            textures: None,
        }
    }

    /// Where `mesh` is, putting it in the buffers the first time.
    pub fn mesh(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, mesh: &MeshData) -> Option<Span> {
        if let Some(span) = self.meshes.get(&mesh.id) {
            return *span;
        }
        let mut vertices: Vec<f32> = Vec::new();
        let (floats, skinned) = match mesh.kind {
            MeshKind::Static => (8, false),
            MeshKind::StaticUv2 => (10, false),
            MeshKind::Skinned => (16, true),
            MeshKind::SkinnedUv2 => (18, true),
        };
        for v in mesh.vertices.chunks_exact(floats) {
            if skinned {
                vertices.extend_from_slice(&v[..VERTEX]);
            } else {
                vertices.extend_from_slice(&v[..6]);
                vertices.extend_from_slice(&[0.0, 0.0, 0.0, 0.0, -1.0, 0.0, 0.0, 0.0]);
                vertices.extend_from_slice(&v[6..8]);
            }
        }
        let span = (|| {
            let base = self.vertices.push(device, queue, bytemuck::cast_slice(&vertices))? / (VERTEX as u64 * 4);
            let first = self.indices.push(device, queue, bytemuck::cast_slice(&mesh.indices))? / 4;
            Some(Span { first: first as u32, count: mesh.indices.len() as u32, base: i32::try_from(base).ok()? })
        })();
        self.meshes.insert(mesh.id, span);
        span
    }

    /// Forgets the meshes (`Gpu::clear_character_mesh_cache`).
    pub fn clear_meshes(&mut self) {
        self.meshes.clear();
        (self.vertices.used, self.indices.used) = (0, 0);
    }

    /// The number of texture `id`, which `view` shows now, or `None` if the
    /// array is full.
    pub fn texture(&mut self, id: u32, view: &wgpu::TextureView) -> Option<u32> {
        if let Some(&slot) = self.slots.get(&id) {
            if self.views[slot as usize] != *view {
                self.views[slot as usize] = view.clone();
                self.textures = None;
            }
            return Some(slot);
        }
        let slot = match self.free.pop() {
            Some(slot) => {
                self.views[slot as usize] = view.clone();
                slot
            }
            None if (self.views.len() as u32) < self.capacity => {
                self.views.push(view.clone());
                self.views.len() as u32 - 1
            }
            None => return None,
        };
        self.slots.insert(id, slot);
        self.textures = None;
        Some(slot)
    }

    /// Texture `id` is gone.
    pub fn drop_texture(&mut self, id: u32) {
        if let Some(slot) = self.slots.remove(&id) {
            self.views[slot as usize] = self.views[0].clone();
            self.free.push(slot);
            self.textures = None;
        }
    }

    /// Builds the pipeline of `key` if there is none; whether it did.
    pub fn ensure(&mut self, device: &wgpu::Device, main_format: wgpu::TextureFormat, key: CrowdKey, mip_bias: f32) -> bool {
        let new = !self.pipelines.contains_key(&key);
        if new {
            self.pipelines.insert(key, self.builder()(device, main_format, key, mip_bias));
        }
        new
    }

    /// Builds pipelines on its own, in any thread.
    pub fn builder(&self) -> impl Fn(&wgpu::Device, wgpu::TextureFormat, CrowdKey, f32) -> wgpu::RenderPipeline + Send + 'static {
        let (module, layout) = (self.module.clone(), self.layout.clone());
        move |device, main_format, key, mip_bias| model::pipeline(device, main_format, &module, &layout, "vs_any", &SKINNED_VERTEX, VERTEX as u64 * 4, key, mip_bias)
    }

    /// The frame's blocks, as the draws read them.
    pub fn bind_blocks(&self, device: &wgpu::Device, models: &wgpu::Buffer, palettes: &wgpu::Buffer) -> wgpu::BindGroup {
        let samplers: Vec<_> = self.samplers.iter().collect();
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("crowd"),
            layout: &self.blocks_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: models.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: palettes.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::SamplerArray(&samplers) },
            ],
        })
    }

    /// Brings the card's texture array up to date.
    pub fn bind_textures(&mut self, device: &wgpu::Device) {
        if self.textures.is_none() {
            let views: Vec<_> = self.views.iter().collect();
            self.textures = Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("crowd textures"),
                layout: &self.textures_layout,
                entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureViewArray(&views) }],
            }));
        }
    }

    /// Sets everything the crowd's draws share but the pipeline.
    pub fn bind(&self, pass: &mut wgpu::RenderPass<'_>, blocks: &wgpu::BindGroup) {
        pass.set_bind_group(0, blocks, &[]);
        pass.set_bind_group(1, self.textures.as_ref().expect("bind_textures"), &[]);
        pass.set_vertex_buffer(0, self.vertices.buffer.slice(..));
        pass.set_index_buffer(self.indices.buffer.slice(..), wgpu::IndexFormat::Uint32);
    }
}

/// The number of `filter`'s sampler.
pub fn sampler_number(filter: Filter) -> u32 {
    u32::from(filter.0) | u32::from(filter.1) << 1 | u32::from(filter.2) << 2 | u32::from(filter.3) << 3
}
