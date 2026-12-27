//! The GL state `IndieGL`/`GLState` drive through the draw list, and the
//! wgpu pipelines that realise each combination of it.

use pz_render::{Blend, DrawCmd};

use crate::gl;

/// The main target's depth/stencil buffer (`GL_DEPTH24_STENCIL8`).
pub const DEPTH_STENCIL_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth24PlusStencil8;
/// Chunk textures' depth (`GL_DEPTH_COMPONENT16`).
pub const CHUNK_DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth16Unorm;
/// Chunk textures' colour.
pub const CHUNK_COLOR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// The shader program a quad is drawn with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Program {
    /// `default` for UI and screen-space sprites.
    Default,
    /// `glClear` as a quad.
    Clear,
    /// `default` with world depth (`chunkDepth + zDepth`).
    WorldDefault,
    /// `tileWithDepth`.
    TileDepth,
    /// `opaqueWithDepth`.
    OpaqueDepth,
    /// `chunkShader`.
    Composite,
    /// `screen` (`WeatherShader`).
    Screen,
    /// `vboRenderer_PositionColorUV` for projected quads.
    Projected,
    /// `vboRenderer_PositionColorUVDepth` for projected quads with
    /// per-corner depth.
    ProjectedDepth,
    /// `seamFix2` (`TileSeamShader`).
    Seam,
    /// `CircleStencil` (cut-away walls).
    Cutaway,
    /// `CutawayNoDepth` (`DoCutawayShaderSprite`, the weather mask's walls).
    CutawayNoDepth,
    /// `vboRenderer_PositionColorUV` with float vertex colours
    /// ([`pz_render::DrawCmd::ProjectedQuadF32`]).
    ProjectedF32,
    /// `water`/`water_hq`/`puddles_*` (`IsoWater`, `IsoPuddles`).
    Surface(pz_render::SurfaceProgram),
    /// `fire`/`smoke` (`ParticlesFire`).
    Particles(pz_render::ParticleProgram),
    /// `fogCircle` (`IsoWeatherFX.renderFogCircle`).
    FogCircle,
    /// `DeadBodyAtlas`: an atlas texture with its own depth.
    DepthAtlas,
    /// `fog` (`FogShader`, `ImprovedFogDrawer`).
    Fog,
    /// `vboRenderer_PositionColor` / `PositionNormalColor` triangles (a
    /// `VBORenderer` quad-strip run): the float vertex colour as is.
    VboTriangles,
    /// The same shaders' `GL_LINES` runs.
    VboLines,
}

impl Program {
    pub fn uses_world_shader(self) -> bool {
        matches!(self, Program::WorldDefault | Program::TileDepth | Program::OpaqueDepth | Program::Composite | Program::Projected | Program::ProjectedDepth | Program::Seam | Program::Cutaway | Program::DepthAtlas | Program::Surface(_) | Program::Particles(_) | Program::CutawayNoDepth | Program::ProjectedF32 | Program::Fog | Program::VboTriangles | Program::VboLines)
    }
}

/// Fixed-function state that affects how quads are drawn.
#[derive(Clone, Debug, PartialEq)]
pub struct GlState {
    pub blend: bool,
    /// `glBlendFuncSeparate(srcRGB, dstRGB, srcAlpha, dstAlpha)`.
    pub blend_func: [u32; 4],
    /// `glBlendEquation`.
    pub blend_equation: u32,
    pub color_mask: [bool; 4],
    pub stencil_test: bool,
    /// `glStencilFunc(func, ref, mask)`.
    pub stencil_func: u32,
    pub stencil_ref: u32,
    pub stencil_value_mask: u32,
    /// `glStencilOp(sfail, dpfail, dppass)`.
    pub stencil_op: [u32; 3],
    /// `glStencilMask`.
    pub stencil_write_mask: u32,
    pub alpha_test: bool,
    pub alpha_func: u32,
    pub alpha_ref: f32,
    pub scissor_test: bool,
    /// Scissor box `[x, y, w, h]`, top-left origin in framebuffer pixels.
    pub scissor: [u32; 4],
    pub clear_color: [f64; 4],
    pub clear_stencil: u32,
    pub depth_test: bool,
    pub depth_func: u32,
    pub depth_mask: bool,
}

impl Default for GlState {
    /// GL defaults, with `TransparentStyle`'s blend function.
    fn default() -> Self {
        GlState {
            blend: true,
            blend_func: [gl::SRC_ALPHA, gl::ONE_MINUS_SRC_ALPHA, gl::SRC_ALPHA, gl::ONE_MINUS_SRC_ALPHA],
            blend_equation: gl::FUNC_ADD,
            color_mask: [true; 4],
            stencil_test: false,
            stencil_func: gl::ALWAYS,
            stencil_ref: 0,
            stencil_value_mask: 0xFF,
            stencil_op: [gl::KEEP; 3],
            stencil_write_mask: 0xFF,
            alpha_test: false,
            // `DoStartFrameStuff` sets glAlphaFunc(GL_GREATER, 0).
            alpha_func: gl::GREATER,
            alpha_ref: 0.0,
            scissor_test: false,
            scissor: [0; 4],
            clear_color: [0.0; 4],
            clear_stencil: 0,
            depth_test: false,
            depth_func: gl::LESS,
            depth_mask: true,
        }
    }
}

/// Everything baked into a wgpu render pipeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PipeKey {
    pub blend: Option<[u32; 4]>,
    /// The blend equation (`gl::FUNC_ADD` ...).
    pub equation: u32,
    pub color_mask: u8,
    /// compare, read mask, write mask, sfail, dpfail, dppass.
    pub stencil: Option<[u32; 6]>,
    pub program: Program,
    /// Depth compare and write when the depth test is on.
    pub depth: Option<(u32, bool)>,
    /// The kind of target drawn into.
    pub target: TargetKind,
}

/// Render target kinds, which fix colour and depth formats.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TargetKind {
    Main,
    Chunk,
    Offscreen,
}

/// The offscreen world buffer's colour format.
pub const OFFSCREEN_COLOR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

impl GlState {
    /// Applies a state command (`IndieGL` call) from the draw list.
    pub fn apply(&mut self, cmd: &DrawCmd) {
        match *cmd {
            DrawCmd::SetBlend(Blend::Alpha) => self.blend_func = [gl::SRC_ALPHA, gl::ONE_MINUS_SRC_ALPHA, gl::SRC_ALPHA, gl::ONE_MINUS_SRC_ALPHA],
            DrawCmd::SetBlend(Blend::Additive) => self.blend_func = [gl::SRC_ALPHA, gl::ONE, gl::SRC_ALPHA, gl::ONE],
            DrawCmd::BlendFunc(s, d) => self.blend_func = [s, d, s, d],
            DrawCmd::BlendFuncSeparate(a, b, c, d) => self.blend_func = [a, b, c, d],
            DrawCmd::BlendEquation(e) => self.blend_equation = e,
            DrawCmd::GlEnable(cap) | DrawCmd::GlDisable(cap) => {
                let on = matches!(cmd, DrawCmd::GlEnable(_));
                match cap {
                    gl::BLEND => self.blend = on,
                    gl::STENCIL_TEST => self.stencil_test = on,
                    gl::ALPHA_TEST => self.alpha_test = on,
                    gl::SCISSOR_TEST => self.scissor_test = on,
                    gl::DEPTH_TEST => self.depth_test = on,
                    _ => {}
                }
            }
            DrawCmd::StencilMask(m) => self.stencil_write_mask = m,
            DrawCmd::StencilFunc(f, r, m) => {
                self.stencil_func = f;
                self.stencil_ref = r.clamp(0, 255) as u32;
                self.stencil_value_mask = m;
            }
            DrawCmd::StencilOp(a, b, c) => self.stencil_op = [a, b, c],
            DrawCmd::ColorMask(r, g, b, a) => self.color_mask = [r, g, b, a],
            DrawCmd::AlphaFunc(f, r) => {
                self.alpha_func = f;
                self.alpha_ref = r.clamp(0.0, 1.0);
            }
            DrawCmd::Clip(Some([x, y, w, h])) => {
                self.scissor_test = true;
                self.scissor = [x.max(0) as u32, y.max(0) as u32, (w + x.min(0)).max(0) as u32, (h + y.min(0)).max(0) as u32];
            }
            DrawCmd::Clip(None) => self.scissor_test = false,
            DrawCmd::DepthFunc(f) => self.depth_func = f,
            DrawCmd::DepthMask(m) => self.depth_mask = m,
            _ => {}
        }
    }

    /// Whether a pixel with an alpha of 0 leaves nothing behind.
    pub fn discards_clear(&self) -> bool {
        self.alpha_test && match self.alpha_func {
            gl::GREATER => self.alpha_ref >= 0.0,
            gl::GEQUAL => self.alpha_ref > 0.0,
            _ => false,
        }
    }

    pub fn scissor_box(&self) -> Option<[u32; 4]> {
        self.scissor_test.then_some(self.scissor)
    }

    fn mask_bits(m: [bool; 4]) -> u8 {
        m.iter().enumerate().fold(0, |acc, (i, &b)| acc | (u8::from(b) << i))
    }

    pub fn pipe_key(&self) -> PipeKey {
        PipeKey {
            blend: self.blend.then_some(self.blend_func),
            equation: self.blend_equation,
            color_mask: Self::mask_bits(self.color_mask),
            stencil: self.stencil_test.then_some([
                self.stencil_func,
                self.stencil_value_mask & 0xFF,
                self.stencil_write_mask & 0xFF,
                self.stencil_op[0],
                self.stencil_op[1],
                self.stencil_op[2],
            ]),
            program: Program::Default,
            depth: self.depth_test.then_some((self.depth_func, self.depth_mask)),
            target: TargetKind::Main,
        }
    }

    /// `glClear(bit)`: colour clears write through the colour mask without
    /// blending; stencil clears replace through the stencil write mask.
    pub fn clear_key(&self, bit: u32) -> PipeKey {
        let base = PipeKey { blend: None, equation: gl::FUNC_ADD, color_mask: 0, stencil: None, program: Program::Clear, depth: None, target: TargetKind::Main };
        match bit {
            gl::STENCIL_BUFFER_BIT => PipeKey { stencil: Some([gl::ALWAYS, 0xFF, self.stencil_write_mask & 0xFF, gl::REPLACE, gl::REPLACE, gl::REPLACE]), ..base },
            gl::DEPTH_BUFFER_BIT => PipeKey { depth: Some((gl::ALWAYS, self.depth_mask)), ..base },
            _ => PipeKey { color_mask: Self::mask_bits(self.color_mask), ..base },
        }
    }
}

/// The mip level the world shaders add to the one a texture's size on the
/// screen asks for (`MIP_BIAS`): only for the world itself.
pub fn mip_bias_constant(target: TargetKind, bias: f32) -> [(&'static str, f64); 1] {
    [("MIP_BIAS", if target == TargetKind::Offscreen { f64::from(bias) } else { 0.0 })]
}

/// The stencil state of a draw that marks its pixels
/// ([`crate::temporal::Mover::mark`]) or leaves them.
pub fn mark(on: bool) -> wgpu::StencilState {
    let face = wgpu::StencilFaceState { compare: wgpu::CompareFunction::Always, fail_op: wgpu::StencilOperation::Keep, depth_fail_op: wgpu::StencilOperation::Keep, pass_op: wgpu::StencilOperation::Replace };
    match on {
        true => wgpu::StencilState { front: face, back: face, read_mask: 0, write_mask: 0xFF },
        false => wgpu::StencilState { front: wgpu::StencilFaceState::IGNORE, back: wgpu::StencilFaceState::IGNORE, read_mask: 0, write_mask: 0 },
    }
}

/// Shader modules and pipeline layouts the pipelines are built from.
#[derive(Clone)]
pub struct Programs {
    pub sprite: wgpu::ShaderModule,
    /// `world.wgsl` with `world_tile.wgsl`.
    pub world_tile: wgpu::ShaderModule,
    /// `world.wgsl` with `world_composite.wgsl`.
    pub world_composite: wgpu::ShaderModule,
    /// `surface.wgsl`: water and puddles.
    pub surface: wgpu::ShaderModule,
    /// `particles.wgsl`: fire and smoke particles.
    pub particles: wgpu::ShaderModule,
    /// `fog.wgsl`: `ImprovedFog`.
    pub fog: wgpu::ShaderModule,
    pub screen: wgpu::ShaderModule,
    pub sprite_layout: wgpu::PipelineLayout,
    pub tile_layout: wgpu::PipelineLayout,
    pub composite_layout: wgpu::PipelineLayout,
    pub seam_layout: wgpu::PipelineLayout,
}

pub fn create_pipeline(device: &wgpu::Device, programs: &Programs, format: wgpu::TextureFormat, key: PipeKey, mip_bias: f32) -> wgpu::RenderPipeline {
    let op = gl::blend_operation(key.equation);
    // Min and max ignore the factors; wgpu wants them One.
    let factor = |f: u32| if matches!(op, wgpu::BlendOperation::Min | wgpu::BlendOperation::Max) { wgpu::BlendFactor::One } else { gl::blend_factor(f) };
    let blend = key.blend.map(|[sc, dc, sa, da]| wgpu::BlendState {
        color: wgpu::BlendComponent { src_factor: factor(sc), dst_factor: factor(dc), operation: op },
        alpha: wgpu::BlendComponent { src_factor: factor(sa), dst_factor: factor(da), operation: op },
    });
    let mut write_mask = wgpu::ColorWrites::empty();
    for (i, w) in [wgpu::ColorWrites::RED, wgpu::ColorWrites::GREEN, wgpu::ColorWrites::BLUE, wgpu::ColorWrites::ALPHA].into_iter().enumerate() {
        if key.color_mask & (1 << i) != 0 {
            write_mask |= w;
        }
    }
    let stencil = match key.stencil {
        // Chunk textures have no stencil buffer.
        Some([func, read, write, sfail, dpfail, dppass]) if key.target != TargetKind::Chunk => {
            let face = wgpu::StencilFaceState {
                compare: gl::compare(func),
                fail_op: gl::stencil_op(sfail),
                depth_fail_op: gl::stencil_op(dpfail),
                pass_op: gl::stencil_op(dppass),
            };
            wgpu::StencilState { front: face, back: face, read_mask: read, write_mask: write }
        }
        _ => wgpu::StencilState { front: wgpu::StencilFaceState::IGNORE, back: wgpu::StencilFaceState::IGNORE, read_mask: 0, write_mask: 0 },
    };
    // GL writes no depth while the depth test is off.
    let (depth_compare, depth_write) = match key.depth {
        Some((func, write)) => (gl::compare(func), write),
        None => (wgpu::CompareFunction::Always, false),
    };
    let world = key.program.uses_world_shader();
    let (module, layout) = match key.program {
        Program::TileDepth | Program::OpaqueDepth => (&programs.world_tile, &programs.tile_layout),
        Program::Composite | Program::DepthAtlas => (&programs.world_composite, &programs.composite_layout),
        Program::Seam | Program::Cutaway | Program::CutawayNoDepth => (&programs.world_tile, &programs.seam_layout),
        Program::Surface(_) => (&programs.surface, &programs.seam_layout),
        Program::Particles(_) => (&programs.particles, &programs.sprite_layout),
        Program::WorldDefault | Program::Projected | Program::ProjectedDepth | Program::ProjectedF32 | Program::VboTriangles | Program::VboLines => (&programs.world_tile, &programs.sprite_layout),
        Program::Default | Program::Clear | Program::FogCircle => (&programs.sprite, &programs.sprite_layout),
        Program::Screen => (&programs.screen, &programs.sprite_layout),
        Program::Fog => (&programs.fog, &programs.sprite_layout),
    };
    let (vs, fs) = match key.program {
        Program::Default => ("vs_main", "fs_main"),
        Program::Clear => ("vs_main", "fs_clear"),
        Program::FogCircle => ("vs_main", "fs_fog_circle"),
        Program::Fog => ("vs_fog", "fs_fog"),
        Program::WorldDefault => ("vs_world", "fs_default"),
        Program::TileDepth => ("vs_world", "fs_tile"),
        Program::OpaqueDepth => ("vs_world", "fs_opaque"),
        Program::Composite => ("vs_world", "fs_composite"),
        Program::Screen => ("vs_screen", "fs_screen"),
        Program::Projected => ("vs_world", "fs_projected"),
        Program::ProjectedDepth => ("vs_world", "fs_projected_depth"),
        Program::Seam => ("vs_world", "fs_seam"),
        Program::Cutaway => ("vs_world", "fs_cutaway"),
        Program::Particles(pz_render::ParticleProgram::Fire) => ("vs_fire", "fs_fire"),
        Program::Particles(pz_render::ParticleProgram::Smoke) => ("vs_smoke", "fs_smoke"),
        Program::CutawayNoDepth => ("vs_world", "fs_cutaway_nodepth"),
        Program::ProjectedF32 => ("vs_world", "fs_projected"),
        Program::VboTriangles | Program::VboLines => ("vs_world", "fs_vbo"),
        Program::Surface(p) => (
            "vs_surface",
            match p {
                pz_render::SurfaceProgram::Water => "fs_water",
                pz_render::SurfaceProgram::WaterHq => "fs_water_hq",
                pz_render::SurfaceProgram::PuddlesHq => "fs_puddles_hq",
                pz_render::SurfaceProgram::PuddlesMq => "fs_puddles_mq",
                pz_render::SurfaceProgram::PuddlesLq => "fs_puddles_lq",
            },
        ),
        Program::DepthAtlas => ("vs_atlas", "fs_atlas"),
    };
    // ProjectedF32 reads its float colour from the uv1/uv2 slots (offset
    // 20, after pos, uv and the packed colour).
    let f32_colour = [
        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x2, offset: 0, shader_location: 0 },
        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x2, offset: 8, shader_location: 1 },
        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 20, shader_location: 2 },
        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x2, offset: 20, shader_location: 3 },
        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x2, offset: 28, shader_location: 4 },
        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x2, offset: 36, shader_location: 5 },
    ];
    let attributes: &[wgpu::VertexAttribute] = if matches!(key.program, Program::ProjectedF32 | Program::VboTriangles | Program::VboLines) {
        &f32_colour
    } else if world {
        &wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x2, 2 => Unorm8x4, 3 => Float32x2, 4 => Float32x2, 5 => Float32x2]
    } else {
        &wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x2, 2 => Unorm8x4]
    };
    let bias = mip_bias_constant(key.target, mip_bias);
    let world = std::ptr::eq(module, &programs.world_tile) || std::ptr::eq(module, &programs.world_composite);
    let (format, depth_format) = match key.target {
        TargetKind::Chunk => (CHUNK_COLOR_FORMAT, CHUNK_DEPTH_FORMAT),
        TargetKind::Offscreen => (OFFSCREEN_COLOR_FORMAT, DEPTH_STENCIL_FORMAT),
        TargetKind::Main => (format, DEPTH_STENCIL_FORMAT),
    };
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("sprite"),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some(vs),
            compilation_options: Default::default(),
            buffers: &[Some(wgpu::VertexBufferLayout { array_stride: std::mem::size_of::<crate::Vertex>() as u64, step_mode: wgpu::VertexStepMode::Vertex, attributes })],
        },
        primitive: wgpu::PrimitiveState {
            topology: if key.program == Program::VboLines { wgpu::PrimitiveTopology::LineList } else { wgpu::PrimitiveTopology::TriangleList },
            cull_mode: None,
            ..Default::default()
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: depth_format,
            depth_write_enabled: Some(depth_write),
            depth_compare: Some(depth_compare),
            stencil,
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some(fs),
            compilation_options: wgpu::PipelineCompilationOptions { constants: if world { &bias } else { &[] }, ..Default::default() },
            targets: &[Some(wgpu::ColorTargetState { format, blend, write_mask })],
        }),
        multiview_mask: None,
        cache: None,
    })
}
