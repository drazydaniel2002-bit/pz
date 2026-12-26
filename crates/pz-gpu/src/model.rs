//! The 3D model pass: `basicEffect` pipelines, uploaded meshes and the
//! per-draw uniform block.

use rustc_hash::FxHashMap;
use std::rc::Rc;

use bytemuck::{Pod, Zeroable};
use pz_render::model::{MeshData, MeshKind, ModelDraw, ModelPass, MAX_BONES};

use crate::state::{self, TargetKind};

/// The `Model` uniform block of model.wgsl, padded to the 256-byte
/// alignment uniform blocks are bound at.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct ModelUniforms {
    pub mvp: [[f32; 4]; 4],
    pub transform: [[f32; 4]; 4],
    pub light_dir: [[f32; 4]; 5],
    pub light_col: [[f32; 4]; 5],
    pub ambient: [f32; 4],
    pub tint: [f32; 4],
    pub params: [f32; 4],
    pub extra: [f32; 4],
    /// For the draws that find their textures and bones by number
    /// ([`crate::crowd`]): texture, sampler, palette.
    pub ids: [u32; 4],
    pad: [[f32; 4]; 9],
}

/// The `Palette` uniform block. It has a block of its own because the body
/// and every piece of clothing of a character move with the same bones:
/// most of what a character needs on the GPU is this, once.
pub type Palette = [[[f32; 4]; 4]; MAX_BONES];

pub const MODEL_STRIDE: u64 = std::mem::size_of::<ModelUniforms>() as u64;
pub const PALETTE_STRIDE: u64 = std::mem::size_of::<Palette>() as u64;
const _: () = assert!(MODEL_STRIDE % 256 == 0 && PALETTE_STRIDE % 256 == 0);

impl ModelUniforms {
    fn write(&mut self, d: &ModelDraw, flip_y: bool) {
        self.mvp = d.mvp;
        self.transform = d.transform;
        for ((dir, col), l) in self.light_dir.iter_mut().zip(&mut self.light_col).zip(&d.lights) {
            *dir = [l.direction[0], l.direction[1], l.direction[2], 0.0];
            *col = [l.colour[0], l.colour[1], l.colour[2], 0.0];
        }
        self.ambient = [d.ambient[0], d.ambient[1], d.ambient[2], 0.0];
        self.tint = [d.tint[0], d.tint[1], d.tint[2], 0.0];
        self.params = [d.target_depth, d.final_scale, d.hue, d.alpha];
        self.extra = [d.uv_scale[0], d.uv_scale[1], if flip_y { -1.0 } else { 1.0 }, 0.0];
    }
}

/// The frame's model blocks and palettes.
#[derive(Default)]
pub struct ModelBlocks {
    pub uniforms: Vec<ModelUniforms>,
    /// A [`Palette`] after another.
    pub palettes: Vec<[[f32; 4]; 4]>,
    /// The palette of the last skinned draw and where it is: a character's
    /// draws come one after another and share it.
    last: Option<(Rc<Vec<[[f32; 4]; 4]>>, u32)>,
}

/// Where a draw's blocks are.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModelBlock {
    pub uniform: u32,
    pub palette: u32,
}

impl ModelBlock {
    /// The dynamic offsets of the `Model` and `Palette` bindings.
    pub fn offsets(self) -> [u32; 2] {
        [self.uniform * MODEL_STRIDE as u32, self.palette * PALETTE_STRIDE as u32]
    }
}

impl ModelBlocks {
    /// Forgets the frame's blocks, not their memory.
    pub fn clear(&mut self) {
        self.uniforms.clear();
        self.palettes.clear();
        self.last = None;
    }

    pub fn push(&mut self, d: &ModelDraw, flip_y: bool) -> ModelBlock {
        let uniform = self.uniforms.len();
        // Written where they stay: a horde has megabytes of these.
        self.uniforms.push(ModelUniforms::zeroed());
        self.uniforms[uniform].write(d, flip_y);
        let uniform = uniform as u32;
        let palette = match (&self.last, d.mesh.kind) {
            // Nothing reads it.
            (_, MeshKind::Static | MeshKind::StaticUv2) => 0,
            (Some((p, at)), _) if Rc::ptr_eq(p, &d.palette) => *at,
            _ => {
                let at = self.palettes.len();
                self.palettes.extend_from_slice(&d.palette[..d.palette.len().min(MAX_BONES)]);
                self.palettes.resize(at + MAX_BONES, [[0.0; 4]; 4]);
                let at = (at / MAX_BONES) as u32;
                self.last = Some((d.palette.clone(), at));
                at
            }
        };
        ModelBlock { uniform, palette }
    }
}

/// Everything baked into a model pipeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ModelKey {
    pub kind: MeshKind,
    pub pass: ModelPass,
    pub target: TargetKind,
    /// Marks its pixels ([`state::mark`]).
    pub mark: bool,
}

/// An uploaded mesh.
pub struct GpuMesh {
    pub vertices: wgpu::Buffer,
    pub indices: wgpu::Buffer,
    pub count: u32,
}

pub fn upload(device: &wgpu::Device, queue: &wgpu::Queue, mesh: &MeshData) -> GpuMesh {
    let buf = |data: &[u8], usage| {
        let size = (data.len() as u64).max(4).div_ceil(4) * 4;
        let b = device.create_buffer(&wgpu::BufferDescriptor { label: Some("mesh"), size, usage: usage | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let mut padded = data.to_vec();
        padded.resize(size as usize, 0);
        queue.write_buffer(&b, 0, &padded);
        b
    };
    GpuMesh {
        vertices: buf(bytemuck::cast_slice(&mesh.vertices), wgpu::BufferUsages::VERTEX),
        indices: buf(bytemuck::cast_slice(&mesh.indices), wgpu::BufferUsages::INDEX),
        count: mesh.indices.len() as u32,
    }
}

/// `model.wgsl` after `preamble`, where a draw's blocks are `model` and
/// `bones`.
pub fn shader(device: &wgpu::Device, label: &str, preamble: &str, model: &str, bones: &str) -> wgpu::ShaderModule {
    let source = format!("{preamble}{}", include_str!("model.wgsl"))
        .replace("MODEL(draw)", model)
        .replace("MODEL(in.draw)", &model.replace("[draw]", "[in.draw]"))
        .replace("BONES(draw)", bones)
        .replace("TEXEL(", "texel(");
    device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some(label), source: wgpu::ShaderSource::Wgsl(source.into()) })
}

/// Model pipelines by key.
pub struct ModelPipelines {
    pub module: wgpu::ShaderModule,
    pub uniform_layout: wgpu::BindGroupLayout,
    pub layout: wgpu::PipelineLayout,
    pub pipelines: FxHashMap<ModelKey, wgpu::RenderPipeline>,
    pub meshes: FxHashMap<u64, GpuMesh>,
}

impl ModelPipelines {
    pub fn new(device: &wgpu::Device, texture_layout: &wgpu::BindGroupLayout) -> Self {
        let module = shader(device, "basicEffect", include_str!("model_one.wgsl"), "model_block", "bones_block");
        let uniform_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("model"),
            entries: &[(0, wgpu::ShaderStages::VERTEX_FRAGMENT, MODEL_STRIDE), (1, wgpu::ShaderStages::VERTEX, PALETTE_STRIDE)].map(|(binding, visibility, size)| {
                wgpu::BindGroupLayoutEntry {
                    binding,
                    visibility,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: wgpu::BufferSize::new(size),
                    },
                    count: None,
                }
            }),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("model"), bind_group_layouts: &[Some(&uniform_layout), Some(texture_layout)], immediate_size: 0 });
        ModelPipelines { module, uniform_layout, layout, pipelines: Default::default(), meshes: Default::default() }
    }

    /// Builds the pipeline of `key` if there is none; whether it did.
    pub fn ensure(&mut self, device: &wgpu::Device, main_format: wgpu::TextureFormat, key: ModelKey, mip_bias: f32) -> bool {
        let new = !self.pipelines.contains_key(&key);
        if new {
            self.pipelines.insert(key, self.builder()(device, main_format, key, mip_bias));
        }
        new
    }

    /// Builds pipelines on its own, in any thread.
    pub fn builder(&self) -> impl Fn(&wgpu::Device, wgpu::TextureFormat, ModelKey, f32) -> wgpu::RenderPipeline + Send + 'static {
        let (module, layout) = (self.module.clone(), self.layout.clone());
        move |device, main_format, key, mip_bias| {
        let (vs, attrs, stride): (&str, &[wgpu::VertexAttribute], u64) = match key.kind {
            MeshKind::Static => ("vs_static", &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x2], 32),
            MeshKind::Skinned => ("vs_skinned", &SKINNED_VERTEX, 64),
            // The vehicle layouts through basicEffect: the first UV set.
            MeshKind::StaticUv2 => ("vs_static", &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x2], 40),
            MeshKind::SkinnedUv2 => ("vs_skinned", &SKINNED_VERTEX, 72),
        };
        pipeline(device, main_format, &module, &layout, vs, attrs, stride, (key.pass, key.target, key.mark), mip_bias)
        }
    }
}

/// A [`MeshKind::Skinned`] vertex.
pub const SKINNED_VERTEX: [wgpu::VertexAttribute; 5] = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x4, 3 => Float32x4, 4 => Float32x2];

/// The pipeline of `pass` into `target`, marking its pixels or not.
#[allow(clippy::too_many_arguments)]
pub fn pipeline(
    device: &wgpu::Device,
    main_format: wgpu::TextureFormat,
    module: &wgpu::ShaderModule,
    layout: &wgpu::PipelineLayout,
    vs: &str,
    attrs: &[wgpu::VertexAttribute],
    stride: u64,
    (pass, target, mark): (ModelPass, TargetKind, bool),
    mip_bias: f32,
) -> wgpu::RenderPipeline {
    let (blend, depth_compare, cull) = match pass {
        ModelPass::Character { cull } => (
            wgpu::BlendState { color: wgpu::BlendComponent { src_factor: wgpu::BlendFactor::SrcAlpha, dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha, operation: wgpu::BlendOperation::Add }, alpha: wgpu::BlendComponent { src_factor: wgpu::BlendFactor::SrcAlpha, dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha, operation: wgpu::BlendOperation::Add } },
            wgpu::CompareFunction::Less,
            cull,
        ),
        ModelPass::AnimatedModel { .. } | ModelPass::AnimatedModelCullBack => (
            wgpu::BlendState { color: wgpu::BlendComponent { src_factor: wgpu::BlendFactor::SrcAlpha, dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha, operation: wgpu::BlendOperation::Add }, alpha: wgpu::BlendComponent { src_factor: wgpu::BlendFactor::One, dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha, operation: wgpu::BlendOperation::Add } },
            wgpu::CompareFunction::Less,
            !matches!(pass, ModelPass::AnimatedModel { cull: false }),
        ),
        ModelPass::Item { cull } => (
            wgpu::BlendState { color: wgpu::BlendComponent { src_factor: wgpu::BlendFactor::One, dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha, operation: wgpu::BlendOperation::Add }, alpha: wgpu::BlendComponent { src_factor: wgpu::BlendFactor::OneMinusDstAlpha, dst_factor: wgpu::BlendFactor::One, operation: wgpu::BlendOperation::Add } },
            wgpu::CompareFunction::LessEqual,
            cull,
        ),
    };
    // glCullFace(GL_FRONT) with counter-clockwise front faces; drawing
    // into a texture flips y, which flips the winding.
    let flipped = target != TargetKind::Main;
    let back = pass == ModelPass::AnimatedModelCullBack;
    let cull_mode = cull.then_some(if flipped != back { wgpu::Face::Back } else { wgpu::Face::Front });
    let (format, depth_format) = match target {
        TargetKind::Main => (main_format, state::DEPTH_STENCIL_FORMAT),
        TargetKind::Offscreen => (state::OFFSCREEN_COLOR_FORMAT, state::DEPTH_STENCIL_FORMAT),
        TargetKind::Chunk => (state::CHUNK_COLOR_FORMAT, state::CHUNK_DEPTH_FORMAT),
    };
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("basicEffect"),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some(vs),
            compilation_options: Default::default(),
            buffers: &[Some(wgpu::VertexBufferLayout { array_stride: stride, step_mode: wgpu::VertexStepMode::Vertex, attributes: attrs })],
        },
        primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleList, front_face: wgpu::FrontFace::Ccw, cull_mode, ..Default::default() },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: depth_format,
            depth_write_enabled: Some(true),
            depth_compare: Some(depth_compare),
            stencil: state::mark(mark),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some("fs_model"),
            compilation_options: wgpu::PipelineCompilationOptions { constants: &state::mip_bias_constant(target, mip_bias), ..Default::default() },
            targets: &[Some(wgpu::ColorTargetState { format, blend: Some(blend), write_mask: wgpu::ColorWrites::ALL })],
        }),
        multiview_mask: None,
        cache: None,
    })
}
