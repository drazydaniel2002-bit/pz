//! GPU backend: executes [`pz_render::DrawList`]s the way the original's
//! render thread executes `SpriteRenderer`'s ring buffer, on wgpu (Metal,
//! Vulkan, DX12, GL).
//!
//! Each frame is a list of segments, one per `Core.DoStartFrameStuff`:
//! viewport `0,0,w,h`, projection `ortho2D(0, w*zoom, h*zoom, 0)`. Quads are
//! drawn with a port of the game's `default` shader; GL state commands in
//! the list (blend function, colour mask, stencil, alpha test, clears,
//! scissor) update a GL-like state machine that persists across frames, as
//! `GLState` does. Quads are split into triangles as `SpriteRenderer`'s
//! ring buffer splits them (on the diagonal with matching corner colours),
//! so colour interpolation matches.
//!
//! Textures are uploaded on first use from [`TextureManager`] with the
//! original filter, wrap and mip settings.
//!
//! The world is drawn as the build-42 renderer draws it: tiles are recorded
//! into per-chunk colour + 16-bit depth textures with the depth-texture
//! shaders (`DrawCmd::ChunkBegin`..`ChunkEnd`), then composited into the
//! main target with `chunkShader`, the depth buffer resolving overlap.
//! Texture targets are drawn with clip-space y flipped, so texture
//! coordinates address them the way GL's bottom-up framebuffers are
//! addressed.

mod atlas;
mod combiner;
mod crowd;
mod dlss;
mod drawn;
mod dynamic;
mod frame_gen;
mod gl;
mod model;
#[cfg(any(windows, target_os = "linux"))]
mod old_gl;
mod outline;
pub mod loading;
mod presenter;
mod rehearsal;
mod sending;
mod temporal;
mod vehicle;
mod vispoly;
mod warm;
mod world3d;
mod state;
mod thumbnail;

use rustc_hash::FxHashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytemuck::{Pod, Zeroable};
use pz_render::{DrawCmd, DrawList, Layout, TextureData, TextureManager, Upload, WorldShader};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};

pub use temporal::UpscaleQuality;
pub use frame_gen::{WorldView, MAX_MULTIPLIER};
pub use state::GlState;
pub use thumbnail::THUMBNAIL_SIZE;
use drawn::Drawn;
use state::{PipeKey, Program, TargetKind};
use warm::Key;

/// One `Core.DoStartFrameStuff` call and what was drawn after it.
#[derive(Clone, Copy, Debug)]
pub struct FrameParams {
    /// Viewport and projection size in pixels (the screen size).
    pub width: u32,
    pub height: u32,
    /// Projection zoom (`ortho2D(0, w * zoom, h * zoom, 0)`); 1 for UI.
    pub zoom: f32,
    /// `glClear` of the colour buffer before this segment, if any.
    pub clear: Option<[f64; 4]>,
}

impl FrameParams {
    pub fn ui(width: u32, height: u32) -> Self {
        FrameParams { width, height, zoom: 1.0, clear: None }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum GpuError {
    NoAdapter(String),
    Device(String),
    Surface(String),
    /// The device ran out of memory (a texture allocation, or reported by
    /// the driver later): what GL reports as `GL_OUT_OF_MEMORY`, after
    /// which the original's `TextureFBO` finds its framebuffer incomplete
    /// and throws.
    OutOfMemory(String),
    /// A texture the device cannot create (larger than its limits).
    Allocation(String),
    /// The device was lost; nothing more can be drawn or read with it.
    DeviceLost(String),
}

impl std::fmt::Display for GpuError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GpuError::NoAdapter(e) => write!(f, "no graphics adapter: {e}"),
            GpuError::Device(e) => write!(f, "device: {e}"),
            GpuError::Surface(e) => write!(f, "surface: {e}"),
            GpuError::OutOfMemory(e) => write!(f, "out of GPU memory: {e}"),
            GpuError::Allocation(e) => write!(f, "texture allocation failed: {e}"),
            GpuError::DeviceLost(e) => write!(f, "GPU device lost: {e}"),
        }
    }
}

/// What the device reported outside the calls that check for errors: its
/// loss (`set_device_lost_callback`) and out-of-memory or internal errors
/// (`on_uncaptured_error`). The first one sticks.
#[derive(Clone, Default)]
struct Faults {
    first: Arc<Mutex<Option<GpuError>>>,
    /// Set while the `Gpu` is dropped, when losing the device is expected.
    closing: Arc<std::sync::atomic::AtomicBool>,
}

static TOLERANT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static WRONG_DRAWS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// A draw the graphics card does not accept loses its frame and is written
/// down, instead of ending the program.
pub fn tolerate_wrong_draws() {
    TOLERANT.store(true, std::sync::atomic::Ordering::Relaxed);
}

impl Faults {
    fn watch(device: &wgpu::Device) -> Self {
        let faults = Faults::default();
        let lost = faults.clone();
        device.set_device_lost_callback(move |reason, msg| {
            if !lost.closing.load(std::sync::atomic::Ordering::Relaxed) {
                lost.record(GpuError::DeviceLost(format!("{reason:?} {msg}").trim_end().to_string()));
            }
        });
        let errors = faults.clone();
        device.on_uncaptured_error(Arc::new(move |e: wgpu::Error| match e {
            wgpu::Error::OutOfMemory { source } => errors.record(GpuError::OutOfMemory(source.to_string())),
            wgpu::Error::Internal { description, .. } => errors.record(GpuError::Device(description)),
            // A validation error is a bug in the draw code: fail loudly, as
            // wgpu's default handler does, but not while somebody plays.
            e if TOLERANT.load(std::sync::atomic::Ordering::Relaxed) => {
                let times = WRONG_DRAWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if times < 5 {
                    eprintln!("ERROR: Cuarentena: la grafica no acepta un dibujo; el juego sigue: {e}");
                }
            }
            e => panic!("wgpu: {e}"),
        }));
        faults
    }

    fn record(&self, e: GpuError) {
        let mut f = self.first.lock().unwrap_or_else(|p| p.into_inner());
        if f.is_none() {
            eprintln!("pz-gpu: {e}");
            *f = Some(e);
        }
    }

    fn get(&self) -> Option<GpuError> {
        self.first.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

impl std::error::Error for GpuError {}

impl Drop for Gpu {
    fn drop(&mut self) {
        self.faults.closing.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Vertex as `SpriteRenderer` packs it (position, texture 0 coordinates,
/// ABGR colour, texture 1 and 2 coordinates), plus the per-quad depth
/// values the world shaders take as uniforms in the original.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable, PartialEq)]
pub struct Vertex {
    pub pos: [f32; 2],
    pub uv: [f32; 2],
    pub color: u32,
    pub uv1: [f32; 2],
    pub uv2: [f32; 2],
    pub depth: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Globals {
    mvp: [[f32; 4]; 4],
    alpha_func: u32,
    alpha_ref: f32,
    clip_z: f32,
    /// A per-program uniform (CircleStencil's `discardValue`).
    extra: f32,
    /// The screen pass's uniforms (see screen.wgsl).
    screen: [[f32; 4]; 2],
    /// The water and puddles uniforms (see surface.wgsl).
    surface: [[f32; 4]; 5],
    /// The rest of the screen pass's uniforms (see screen.wgsl).
    screen_ext: [[f32; 4]; 2],
}

/// `sky.wgsl`'s uniform block.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct SkyUniforms {
    a: [f32; 4],
    sun_light: [f32; 4],
    sun_colour: [f32; 4],
    sky_h: [f32; 4],
    sky_l: [f32; 4],
    b: [f32; 4],
    wind: [f32; 4],
}

/// Uniform blocks are bound at 256-byte aligned offsets.
const GLOBALS_STRIDE: u64 = 256;

const IDENTITY: [[f32; 4]; 4] = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];

enum Target {
    Surface(presenter::WindowSurface),
    Headless { texture: wgpu::Texture },
}

/// The second texture a batch binds (group 2).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Tex2 {
    None,
    /// A depth map, for the depth-texture shaders.
    Texture(u32),
    /// A chunk texture: colour in group 1 and depth in group 2; whether it
    /// is magnified with `GL_LINEAR` and whether it needs its smaller
    /// levels.
    Chunk(u64, bool, bool),
    /// The offscreen buffer's colour, in group 1.
    Offscreen,
    /// The same brought to the screen's size ([`temporal`]).
    Upscaled,
    /// The batch texture sampled GL_NEAREST.
    Nearest,
    /// Captured run overrides, distinct from the projected-quad sampler.
    Sampled { nearest: bool, repeat: bool },
    /// A surface draw's first reflection texture, white when missing.
    Surface(Option<u32>),
}

/// Where a pass draws.
#[derive(Clone, Copy, Debug, PartialEq)]
enum PassTarget {
    Main,
    Chunk(u64),
    Offscreen,
    /// A sky render (`RenderSkyBox`) into texture `id` with uniform block
    /// `index` of the frame's sky uniforms.
    Sky(u32, usize),
    /// One of `WeatherFxMask`'s render textures.
    WeatherFx(usize),
    /// An atlas texture (stored with the chunk textures; scissor honoured).
    Atlas(u64),
    /// One of `ModelOutlines`' textures ([`outline::MASK`],
    /// [`outline::THICK_H`], [`outline::THICK_V`]); only outline draws go
    /// there.
    Outline(u8),
    /// `VisibilityPolygon2`'s blur target (`visBlur` + `visBlurDepth`);
    /// only vision draws go there.
    VisBlur,
    /// No draws: the offscreen world is brought to the screen's size
    /// ([`temporal`]).
    Upscale,
}

impl PassTarget {
    fn kind(self) -> TargetKind {
        match self {
            PassTarget::Main => TargetKind::Main,
            PassTarget::Chunk(_) | PassTarget::Atlas(_) => TargetKind::Chunk,
            PassTarget::Offscreen | PassTarget::Outline(_) | PassTarget::Sky(..) | PassTarget::WeatherFx(_) | PassTarget::VisBlur | PassTarget::Upscale => TargetKind::Offscreen,
        }
    }
}

/// `MultiTextureFBO2`'s offscreen world buffer.
struct OffscreenTarget {
    /// The size the frame draws it at.
    width: u32,
    height: u32,
    /// Its texture's size: smaller for the world with [`Gpu::set_world_scale`].
    pixels: (u32, u32),
    /// Pixels of the texture for each one the frame counts.
    scale: [f32; 2],
    color: wgpu::TextureView,
    depth_stencil: wgpu::TextureView,
    /// Sampled with `Core.screenFilter` (GL_NEAREST).
    bind: wgpu::BindGroup,
}

impl OffscreenTarget {
    /// What the `screen` shader reads it with: its texture's size, and
    /// whether that is smaller than what it is drawn at (else 0).
    fn sampling(&self) -> ([f32; 2], f32) {
        let enlarged = self.pixels != (self.width, self.height);
        ([self.pixels.0 as f32, self.pixels.1 as f32], if enlarged { 1.0 } else { 0.0 })
    }
}

struct PassDesc {
    target: PassTarget,
    /// The chunk textures whose smaller levels are made before it: what it
    /// draws of them is seen from afar.
    mips: Vec<u64>,
    /// Chunk passes: clear colour to 0 and depth to 1 first.
    clear: bool,
    /// A `Scene3DBegin` pass: clears depth, and the colour if given.
    scene: Option<Option<[f32; 4]>>,
    wipe: Wipe,
    batches: std::ops::Range<usize>,
}

/// What a pass clears of its whole target as it begins ([`FrameBuilder::wipe`]).
/// A card does that at once, and a quad like the ones of
/// [`FrameBuilder::clear`] writes every pixel.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Wipe {
    color: Option<[f64; 4]>,
    /// To 1.
    depth: bool,
    stencil: Option<u32>,
}

/// A run of indices drawn with one state.
struct Batch {
    key: PipeKey,
    texture: Option<u32>,
    tex2: Tex2,
    /// The seam mask (group 3).
    tex3: Option<u32>,
    /// A model draw: its pipeline, mesh and uniform block.
    model: Option<(model::ModelKey, u64, model::ModelBlock)>,
    /// Where the model's mesh is, if it is drawn with the crowd's.
    crowd: Option<crowd::Span>,
    /// A vehicle draw: its pipeline, mesh, uniform block and textures.
    vehicle: Option<(vehicle::VehicleKey, u64, u32, [u32; 10])>,
    /// An outline draw (`ModelOutlines`).
    outline: Option<outline::Op>,
    /// A vision-cone draw (`VisibilityPolygon2`).
    vision: Option<vispoly::Op>,
    /// A 3D scene draw: view-projection uniform and target kind; `indices` are vertices of the scene vertex list.
    world3d: Option<(u32, TargetKind, bool)>,
    /// What this draw marks its pixels with ([`temporal::Mover::mark`]).
    mark: Option<u32>,
    stencil_ref: u32,
    scissor: Option<[u32; 4]>,
    globals: u32,
    viewport: (u32, u32),
    /// `glViewport`'s origin (GL window coordinates).
    origin: (u32, u32),
    indices: std::ops::Range<u32>,
}

impl Batch {
    /// Whether it may change what `glClear(bit)` clears.
    fn writes(&self, bit: u32) -> bool {
        let quads = self.model.is_none() && self.vehicle.is_none() && self.outline.is_none() && self.vision.is_none() && self.world3d.is_none() && self.mark.is_none();
        !quads
            || match bit {
                gl::STENCIL_BUFFER_BIT => self.key.stencil.is_some_and(|s| s[2] != 0),
                gl::DEPTH_BUFFER_BIT => self.key.depth.is_some_and(|d| d.1),
                _ => true,
            }
    }
}

/// A chunk's colour and depth textures (`FBORenderChunk.tex`/`depth`).
struct ChunkTarget {
    width: u32,
    height: u32,
    /// The colour texture with its mip chain, and views of each level.
    color_texture: wgpu::Texture,
    levels: Vec<wgpu::TextureView>,
    /// Level 0, rendered into.
    color: wgpu::TextureView,
    depth: wgpu::TextureView,
    /// Colour bind groups for compositing: with nearest and linear
    /// magnification, first of the whole size alone and then with its
    /// smaller levels.
    composite: [wgpu::BindGroup; 4],
    depth_bind: wgpu::BindGroup,
    /// Where it has something.
    drawn: Drawn,
    /// Whether the smaller levels are to be made again.
    stale: bool,
}

/// How many levels a chunk texture has: down to an eighth of its size, much
/// smaller than the furthest zoom shows it.
const CHUNK_LEVELS: u32 = 4;

/// The texture id the vehicle bind groups use for an unset texture unit.
const NO_TEXTURE: u32 = u32::MAX;

/// Sampler choice: min nearest, mag nearest, mip-mapped, clamp to edge.
type Filter = (bool, bool, bool, bool);

/// The least [`Gpu::set_world_scale`] takes.
pub const MIN_WORLD_SCALE: f32 = 0.5;

fn sampled_filter(uploaded: Filter, nearest: bool, repeat: bool) -> Filter {
    let (min, mag, mips, clamp) = uploaded;
    (min || nearest, mag || nearest, mips && !nearest, clamp && !repeat)
}

pub struct Gpu {
    device: wgpu::Device,
    /// Reaching it waits for the frame being sent.
    queue: sending::Queue,
    target: Target,
    /// Readable window target shared by screenshot frames and unavailable drawables.
    window_buffer: Option<wgpu::Texture>,
    format: wgpu::TextureFormat,
    width: u32,
    height: u32,
    depth_stencil: wgpu::TextureView,
    programs: state::Programs,
    globals_layout: wgpu::BindGroupLayout,
    texture_layout: wgpu::BindGroupLayout,
    chunk_depth_layout: wgpu::BindGroupLayout,
    pipelines: FxHashMap<PipeKey, wgpu::RenderPipeline>,
    /// Pipelines built before they are needed.
    warm: warm::Warm,
    chunks: FxHashMap<u64, ChunkTarget>,
    /// The box around each mesh drawn into a chunk texture ([`drawn::corners`]).
    boxes: FxHashMap<u64, [[f32; 3]; 8]>,
    models: model::ModelPipelines,
    vehicles: vehicle::VehiclePipelines,
    /// `ModelOutlines`' textures and shaders.
    outlines: outline::OutlinePipelines,
    /// `VisibilityPolygon2`'s blur textures and shaders.
    vision: vispoly::VisPipelines,
    world3d: world3d::World3dPipelines,
    /// Each uploaded texture's sampler state.
    filters: FxHashMap<u32, Filter>,
    /// glGenerateMipmap's downsampling pipeline and its source layout.
    mip_pipeline: wgpu::RenderPipeline,
    mip_layout: wgpu::BindGroupLayout,
    mip_sampler: wgpu::Sampler,
    /// The sky shaders' pipeline, its uniform layout and the two sky
    /// render textures' views by id.
    sky_pipeline: wgpu::RenderPipeline,
    sky_layout: wgpu::BindGroupLayout,
    sky_targets: FxHashMap<u32, wgpu::TextureView>,
    /// Texture views by id, and bind groups sampling them GL_NEAREST.
    views: FxHashMap<u32, wgpu::TextureView>,
    nearest: FxHashMap<u32, wgpu::BindGroup>,
    /// Derived samplers over the same uploaded image, keyed by effective
    /// state. Entries are retired with that texture's upload/version.
    sampled: FxHashMap<(u32, Filter), wgpu::BindGroup>,
    offscreen: Option<OffscreenTarget>,
    /// Pixels a side drawn of the world for each one of the screen.
    world_scale: f32,
    /// Changes `world_scale` by how long the card takes.
    dynamic: Option<(dynamic::Clock, dynamic::Governor)>,
    /// `WeatherFxMask.fboMask` and `fboParticles`.
    weather: [Option<OffscreenTarget>; 2],
    textures: FxHashMap<u32, wgpu::BindGroup>,
    /// `TextureData::version` of each uploaded texture.
    versions: FxHashMap<u32, u32>,
    samplers: FxHashMap<Filter, wgpu::Sampler>,
    /// Bound for untextured quads; samples as 1.0 like `useTexture = 0`.
    white: Option<wgpu::BindGroup>,
    /// The fast way to draw models, on cards that can.
    crowd: Option<crowd::Crowd>,
    /// Draws the world small and enlarges it with the images before.
    temporal: Option<temporal::Temporal>,
    /// Whether the last world was, and how much sharper than it asks for
    /// the mip levels are for it.
    upscaled: bool,
    mip_bias: f32,
    /// Why there is no DLSS, if it was asked for.
    no_dlss: Option<String>,
    /// GL state carried across frames, like `GLState`.
    pub state: GlState,
    /// `glPushAttrib`'s saved states.
    state_stack: Vec<GlState>,
    /// `TextureCombiner`.
    combiner: combiner::CombinerState,
    faults: Faults,
    /// Images shown for each one drawn; above 1 `frame_gen` makes them and,
    /// on a window, `presenter` shows them.
    images_per_frame: u32,
    frame_gen: Option<frame_gen::FrameGen>,
    /// Where a headless run keeps the generated images, and whether the last
    /// frame made them ([`Gpu::rehearse`]).
    rehearsed: Vec<wgpu::Texture>,
    generated: bool,
    presenter: Option<presenter::Presenter>,
    /// Copies the world image into the drawn frame.
    image_blitter: wgpu::util::TextureBlitter,
    /// Images shown before the present `presenter` started.
    shown_before: u64,
    /// The buffers the last frame was drawn from, written again by the next.
    frame_buffers: [Option<wgpu::Buffer>; FrameBuffer::Globals as usize + 1],
    /// What the draws read each of them with, and the buffers it is for:
    /// they are the last frame's nearly always.
    frame_binds: [Option<([wgpu::Buffer; 2], wgpu::BindGroup)>; FrameBuffer::Globals as usize + 1],
    /// The last frame's vertex, index and batch storage.
    scratch: Scratch,
}

/// What a frame uploads.
#[derive(Clone, Copy)]
enum FrameBuffer {
    Visibility,
    VisibilityVertices,
    Outlines,
    Vehicles,
    Models,
    Palettes,
    World3d,
    World3dVertices,
    Vertices,
    Indices,
    Globals,
}

#[derive(Default)]
struct Scratch {
    vertices: Vec<Vertex>,
    indices: Vec<u32>,
    batches: Vec<Batch>,
    model_blocks: model::ModelBlocks,
}

impl Gpu {
    /// Retire cached character meshes when the owning world unloads.
    /// Live UI meshes are uploaded again on their next draw. Pipelines and
    /// textures remain available across the transition.
    pub fn clear_character_mesh_cache(&mut self) {
        self.models.meshes.clear();
        if let Some(c) = &mut self.crowd {
            c.clear_meshes();
        }
    }

    /// Renders into `window`'s surface.
    pub fn new<W>(window: Arc<W>, width: u32, height: u32) -> Result<Self, GpuError>
    where
        W: HasWindowHandle + HasDisplayHandle + std::fmt::Debug + Send + Sync + 'static,
    {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_with_display_handle(Box::new(window.clone())));
        let (gpu, _) = Self::on_window(&instance, window, width, height, request_device)?;
        Ok(gpu)
    }

    /// [`Gpu::new`] with the world enlarged by DLSS. Where that is not
    /// possible it is as [`Gpu::new`]'s, and [`Gpu::dlss`] says why.
    pub fn with_dlss<W>(window: Arc<W>, width: u32, height: u32, quality: UpscaleQuality) -> Result<Self, GpuError>
    where
        W: HasWindowHandle + HasDisplayHandle + std::fmt::Debug + Send + Sync + 'static,
    {
        let start = || -> Result<Self, String> {
            let instance = dlss::instance()?;
            let device = |adapter: &wgpu::Adapter| dlss::device(adapter, &device_descriptor(adapter)).map_err(GpuError::Device);
            let (mut gpu, adapter) = Self::on_window(&instance, window.clone(), width, height, device).map_err(|e| match e {
                GpuError::Device(why) => why,
                e => e.to_string(),
            })?;
            let dlss = dlss::Dlss::new(&adapter, &gpu.device, quality)?;
            gpu.temporal = Some(temporal::Temporal::new(&gpu.device, Box::new(dlss)));
            Ok(gpu)
        };
        start().or_else(|why| {
            let mut gpu = Self::new(window.clone(), width, height)?;
            gpu.no_dlss = Some(why);
            Ok(gpu)
        })
    }

    fn on_window<W>(instance: &wgpu::Instance, window: Arc<W>, width: u32, height: u32, device: impl FnOnce(&wgpu::Adapter) -> Result<(wgpu::Device, wgpu::Queue), GpuError>) -> Result<(Self, wgpu::Adapter), GpuError>
    where
        W: HasWindowHandle + HasDisplayHandle + std::fmt::Debug + Send + Sync + 'static,
    {
        let surface = instance.create_surface(window).map_err(|e| GpuError::Surface(e.to_string()))?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            // Laptops list the processor's own graphics first.
            power_preference: wgpu::PowerPreference::HighPerformance,
            ..Default::default()
        }))
        .map_err(|e| GpuError::NoAdapter(e.to_string()))?;
        let caps = surface.get_capabilities(&adapter);
        // The original renders to a plain (non-sRGB) RGBA8 back buffer.
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| matches!(f, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm))
            .unwrap_or(caps.formats[0]);
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: width.max(1),
            height: height.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 2,
            // The original's GL back buffer is opaque. The first listed
            // mode is not always Opaque (e.g. on some Wayland compositors),
            // and a premultiplied surface shows the desktop through pixels
            // with alpha below 1.
            alpha_mode: if caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::Opaque) {
                wgpu::CompositeAlphaMode::Opaque
            } else {
                caps.alpha_modes[0]
            },
            view_formats: vec![],
            color_space: wgpu::SurfaceColorSpace::Auto,
        };
        let (device, queue) = device(&adapter)?;
        surface.configure(&device, &config);
        let window = presenter::WindowSurface { surface: Arc::new(surface), config: Arc::new(Mutex::new(config)) };
        Ok((Self::build(device, queue, Target::Surface(window), format, width.max(1), height.max(1)), adapter))
    }

    /// Renders into an offscreen RGBA8 texture, read with
    /// [`Gpu::read_pixels`].
    pub fn new_headless(width: u32, height: u32) -> Result<Self, GpuError> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .map_err(|e| GpuError::NoAdapter(e.to_string()))?;
        let (device, queue) = request_device(&adapter)?;
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let (width, height) = (width.max(1), height.max(1));
        let texture = headless_texture(&device, format, width, height);
        Ok(Self::build(device, queue, Target::Headless { texture }, format, width, height))
    }

    fn build(device: wgpu::Device, queue: wgpu::Queue, target: Target, format: wgpu::TextureFormat, width: u32, height: u32) -> Self {
        let faults = Faults::watch(&device);
        let module = |label: &str, src: String| device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some(label), source: wgpu::ShaderSource::Wgsl(src.into()) });
        let sprite = module("default", include_str!("shader.wgsl").to_string());
        let world = include_str!("world.wgsl");
        let world_tile = module("tileWithDepth", format!("{world}\n{}", include_str!("world_tile.wgsl")));
        let world_composite = module("chunkShader", format!("{world}\n{}\n{}", include_str!("world_composite.wgsl"), include_str!("world_atlas.wgsl")));
        let screen = module("screen", include_str!("screen.wgsl").to_string());
        let surface = module("surface", include_str!("surface.wgsl").to_string());
        let particles = module("particles", include_str!("particles.wgsl").to_string());
        let fog = module("fog", include_str!("fog.wgsl").to_string());
        let globals_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("globals"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<Globals>() as u64),
                },
                count: None,
            }],
        });
        let texture_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("diffuse"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let chunk_depth_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("chunk depth"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                // Read as numbers: OpenGL only compares a depth texture.
                ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                count: None,
            }],
        });
        let layout = |groups: &[Option<&wgpu::BindGroupLayout>]| device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: groups, immediate_size: 0 });
        let programs = state::Programs {
            sprite_layout: layout(&[Some(&globals_layout), Some(&texture_layout)]),
            tile_layout: layout(&[Some(&globals_layout), Some(&texture_layout), Some(&texture_layout)]),
            composite_layout: layout(&[Some(&globals_layout), Some(&texture_layout), Some(&chunk_depth_layout)]),
            seam_layout: layout(&[Some(&globals_layout), Some(&texture_layout), Some(&texture_layout), Some(&texture_layout)]),
            sprite,
            world_tile,
            world_composite,
            surface,
            particles,
            fog,
            screen,
        };
        let depth_stencil = depth_stencil_view(&device, width, height);
        let models = model::ModelPipelines::new(&device, &texture_layout);
        let vehicles = vehicle::VehiclePipelines::new(&device);
        let outlines = outline::OutlinePipelines::new(&device, &models.uniform_layout, &texture_layout, &globals_layout);
        let vision = vispoly::VisPipelines::new(&device, &texture_layout, &chunk_depth_layout);
        let world3d = world3d::World3dPipelines::new(&device, &texture_layout);
        let mip_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("mip source"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry { binding: 1, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None },
            ],
        });
        let mip_module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("mipmap"), source: wgpu::ShaderSource::Wgsl(include_str!("mipmap.wgsl").into()) });
        let mip_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("mipmap"),
            layout: Some(&device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(&mip_layout)], immediate_size: 0 })),
            vertex: wgpu::VertexState { module: &mip_module, entry_point: Some("vs_full"), compilation_options: Default::default(), buffers: &[] },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &mip_module,
                entry_point: Some("fs_down"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format: state::CHUNK_COLOR_FORMAT, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let sky_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("sky uniforms"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                count: None,
            }],
        });
        let sky_module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("skybox"), source: wgpu::ShaderSource::Wgsl(include_str!("sky.wgsl").into()) });
        let sky_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("skybox"),
            layout: Some(&device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(&sky_layout)], immediate_size: 0 })),
            vertex: wgpu::VertexState { module: &sky_module, entry_point: Some("vs_full"), compilation_options: Default::default(), buffers: &[] },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &sky_module,
                entry_point: Some("fs_sky"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format: state::OFFSCREEN_COLOR_FORMAT, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let mip_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });
        let combiner = combiner::CombinerState::new(&device, &texture_layout);
        let image_blitter = wgpu::util::TextureBlitter::new(&device, format);
        let mut gpu = Gpu {
            device,
            queue: sending::Queue::new(queue),
            target,
            window_buffer: None,
            format,
            width,
            height,
            depth_stencil,
            programs,
            globals_layout,
            texture_layout,
            chunk_depth_layout,
            pipelines: Default::default(),
            warm: Default::default(),
            chunks: Default::default(),
            boxes: Default::default(),
            models,
            vehicles,
            outlines,
            vision,
            world3d,
            filters: Default::default(),
            mip_pipeline,
            mip_layout,
            mip_sampler,
            sky_pipeline,
            sky_layout,
            sky_targets: Default::default(),
            views: Default::default(),
            nearest: Default::default(),
            sampled: Default::default(),
            offscreen: None,
            world_scale: 1.0,
            dynamic: None,
            weather: [None, None],
            textures: Default::default(),
            versions: Default::default(),
            samplers: Default::default(),
            white: None,
            crowd: None,
            temporal: None,
            upscaled: false,
            mip_bias: 0.0,
            no_dlss: None,
            state: GlState::default(),
            state_stack: Vec::new(),
            combiner,
            faults,
            images_per_frame: 1,
            frame_gen: None,
            rehearsed: Vec::new(),
            generated: false,
            presenter: None,
            image_blitter,
            shown_before: 0,
            frame_buffers: Default::default(),
            frame_binds: Default::default(),
            scratch: Scratch::default(),
        };
        let (white, view) = gpu.create_texture(&one_pixel([0xFF; 4]), (true, true, false, false));
        gpu.white = Some(white);
        if let Some(textures) = crowd::textures(gpu.device.features(), &gpu.device.limits()) {
            // A driver that says it can and then does not draws one by one.
            let device = gpu.device.clone();
            let scopes = [wgpu::ErrorFilter::Validation, wgpu::ErrorFilter::Internal, wgpu::ErrorFilter::OutOfMemory].map(|f| device.push_error_scope(f));
            let mut crowd = crowd::Crowd::new(&device, textures, &mut |filter| gpu.sampler(filter), view);
            crowd.ensure(&device, format, (pz_render::model::ModelPass::Character { cull: false }, TargetKind::Offscreen, false), 0.0);
            crowd.bind_textures(&device);
            let error = scopes.into_iter().rev().fold(None, |e, scope| pollster::block_on(scope.pop()).or(e));
            match error {
                None => gpu.crowd = Some(crowd),
                Some(e) => eprintln!("pz-gpu: models drawn one by one: {e}"),
            }
        }
        gpu
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Back-buffer size changed (physical pixels).
    pub fn resize(&mut self, width: u32, height: u32) {
        let (width, height) = (width.max(1), height.max(1));
        if (width, height) != (self.width, self.height) {
            self.window_buffer = None;
        }
        self.width = width;
        self.height = height;
        match &mut self.target {
            Target::Surface(window) => window.configure(&self.device, |config| {
                config.width = width;
                config.height = height;
            }),
            Target::Headless { texture } => *texture = headless_texture(&self.device, self.format, width, height),
        }
        self.depth_stencil = depth_stencil_view(&self.device, width, height);
    }

    /// `Core.OptionVSync`.
    pub fn set_vsync(&mut self, on: bool) {
        if let Target::Surface(window) = &self.target {
            window.configure(&self.device, |config| {
                config.present_mode = if on { wgpu::PresentMode::Fifo } else { wgpu::PresentMode::AutoNoVsync };
            });
        }
    }

    /// Shows `images` images on the screen for each one drawn of the world
    /// (1 to [`MAX_MULTIPLIER`]; 1 turns frame generation off). See
    /// [`frame_gen`].
    pub fn set_frame_generation(&mut self, images: u32) {
        let images = images.clamp(1, MAX_MULTIPLIER);
        if images == self.images_per_frame {
            return;
        }
        self.images_per_frame = images;
        self.shown_before = self.images_shown();
        self.presenter = None;
        self.frame_gen = None;
        if images == 1 {
            return;
        }
        if let Target::Surface(window) = &self.target {
            match presenter::Presenter::start(self.device.clone(), self.queue.clone(), window.clone(), self.faults.clone(), images as usize) {
                Ok(p) => self.presenter = Some(p),
                Err(e) => {
                    eprintln!("frame generation off: {e}");
                    self.images_per_frame = 1;
                    return;
                }
            }
        }
        self.frame_gen = Some(frame_gen::FrameGen::new(&self.device, self.format));
    }

    /// Draws the world with `scale` of the screen's pixels a side
    /// ([`MIN_WORLD_SCALE`] to 1) and enlarges it; the UI keeps the screen's.
    /// The scale used is the nearest 64th, so that the buffer's sides (powers
    /// of two) stay whole.
    pub fn set_world_scale(&mut self, scale: f32) {
        self.dynamic = None;
        self.scale_world(scale);
    }

    /// Draws the world with fewer pixels than [`Self::set_world_scale`]'s
    /// while the card takes longer than `budget` for a frame. Whether this
    /// card can: it has to tell the time.
    pub fn set_dynamic_scale(&mut self, budget: Duration) -> bool {
        if let Some((_, governor)) = &mut self.dynamic {
            governor.set_budget(budget);
        } else if let Some(clock) = dynamic::Clock::new(&self.device, &self.queue) {
            self.dynamic = Some((clock, dynamic::Governor::new(self.world_scale, budget)));
        }
        self.dynamic.is_some()
    }

    /// Follows the card's times, with a frame of the world about to be drawn.
    fn follow_clock(&mut self) {
        let Some((clock, governor)) = &mut self.dynamic else { return };
        let mut changed = false;
        while let Some(ms) = clock.read() {
            if governor.frame(ms) {
                clock.forget();
                changed = true;
            }
        }
        if changed {
            let scale = governor.scale();
            println!("world scale: {:.0} %", scale * 100.0);
            self.scale_world(scale);
        }
    }

    fn scale_world(&mut self, scale: f32) {
        let scale = if scale.is_nan() { 1.0 } else { (scale.clamp(MIN_WORLD_SCALE, 1.0) * 64.0).round() / 64.0 };
        if scale != self.world_scale {
            self.world_scale = scale;
            self.offscreen = None;
        }
    }

    /// How this frame's world is drawn for [`temporal`]: `None` without it,
    /// or if it is not one world over the whole screen.
    fn plan_world(&mut self, segments: &[(FrameParams, &DrawList)]) -> Option<temporal::Plan> {
        self.temporal.as_ref()?;
        let size = [self.width, self.height];
        let mut worlds = segments.iter().flat_map(|(_, list)| &list.cmds).filter_map(|c| match c {
            DrawCmd::ScreenPass { x, y, w, h, .. } => Some([*x, *y, *w, *h]),
            _ => None,
        });
        let first = worlds.next();
        // The camera it was drawn from is the only way to follow it.
        let seen = segments.iter().flat_map(|(_, list)| &list.cmds).any(|c| matches!(c, DrawCmd::WorldCamera { .. }));
        let whole = first == Some([0.0, 0.0, size[0] as f32, size[1] as f32]) && worlds.next().is_none() && seen;
        let mut t = self.temporal.take()?;
        self.upscaled = false;
        if !whole {
            t.forget();
            if first.is_some() {
                self.sharpen(0.0);
            }
            self.temporal = Some(t);
            return None;
        }
        match t.begin(&self.device.clone(), &self.queue.clone(), size, |view| self.bind_upscaled(view)) {
            Ok(plan) => {
                self.sharpen(sharpness(&plan));
                self.temporal = Some(t);
                self.upscaled = true;
                Some(plan)
            }
            Err(e) => {
                self.stop_dlss(e);
                None
            }
        }
    }

    /// What the screen pass reads the enlarged image with.
    fn bind_upscaled(&mut self, view: &wgpu::TextureView) -> wgpu::BindGroup {
        let sampler = self.sampler((true, true, false, true));
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("upscaled"),
            layout: &self.texture_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&sampler) },
            ],
        })
    }

    /// Makes the world's textures `bias` mip levels less sharp than their
    /// size on the screen asks for.
    fn sharpen(&mut self, bias: f32) {
        if bias != self.mip_bias {
            self.take_warmed();
            self.mip_bias = bias;
            // Only the world's have it.
            self.pipelines.retain(|k, _| k.target != TargetKind::Offscreen);
            self.models.pipelines.retain(|k, _| k.target != TargetKind::Offscreen);
            self.vehicles.pipelines.retain(|k, _| k.target != TargetKind::Offscreen);
            if let Some(c) = &mut self.crowd {
                c.pipelines.retain(|k, _| k.1 != TargetKind::Offscreen);
            }
            self.warm_up();
        }
    }

    /// Whether the world is drawn small and enlarged by DLSS, or why not
    /// (`None`: it was not asked for).
    pub fn dlss(&self) -> Option<Result<(), &str>> {
        match (&self.temporal, &self.no_dlss) {
            (_, Some(why)) => Some(Err(why)),
            (Some(_), None) => Some(Ok(())),
            (None, None) => None,
        }
    }

    /// The graphics card and the interface it is driven through.
    pub fn adapter(&self) -> String {
        let info = self.device.adapter_info();
        format!("{} ({}, driver {} {})", info.name, info.backend, info.driver, info.driver_info)
    }

    /// Whether the card is one of its own, not part of the processor.
    pub fn is_discrete(&self) -> bool {
        self.device.adapter_info().device_type == wgpu::DeviceType::DiscreteGpu
    }

    /// The card's memory: what is in it, the largest first, and what is set
    /// aside for it.
    pub fn memory(&self) -> Option<String> {
        let report = self.device.generate_allocator_report()?;
        let mut kinds: FxHashMap<&str, (u64, usize)> = FxHashMap::default();
        for a in &report.allocations {
            let kind = kinds.entry(a.name.as_str()).or_default();
            *kind = (kind.0 + a.size, kind.1 + 1);
        }
        let mut kinds: Vec<_> = kinds.into_iter().collect();
        kinds.sort_unstable_by_key(|k| std::cmp::Reverse(k.1));
        let mb = |bytes: u64| bytes as f64 / 1e6;
        let of = |(name, (bytes, n)): &(&str, (u64, usize))| format!("{name} {:.0} ({n})", mb(*bytes));
        let list: Vec<String> = kinds.iter().take(14).map(of).collect();
        Some(format!("{:.0} MB in use, {:.0} set aside in {} blocks: {}", mb(report.total_allocated_bytes), mb(report.total_reserved_bytes), report.blocks.len(), list.join(", ")))
    }

    /// Images shown on the window so far, the generated ones included.
    pub fn images_shown(&self) -> u64 {
        self.shown_before + self.presenter.as_ref().map_or(0, |p| p.shown())
    }

    /// The first device loss or out-of-memory error, or a texture target
    /// that could not be allocated (its draws are skipped). After a loss
    /// frames are no longer drawn and [`Gpu::try_read_pixels`] fails.
    pub fn error(&self) -> Option<GpuError> {
        self.faults.get()
    }

    fn lost(&self) -> bool {
        matches!(self.faults.get(), Some(GpuError::DeviceLost(_)))
    }

    /// Runs `create` (which allocates GPU memory) inside out-of-memory and
    /// validation error scopes; a failure is recorded (see [`Gpu::error`])
    /// and `None` returned, so the caller skips that target instead of
    /// drawing into a texture that does not exist.
    fn allocate<T>(&self, what: &str, create: impl FnOnce(&wgpu::Device) -> T) -> Option<T> {
        if self.lost() {
            return None;
        }
        let oom = self.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let invalid = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let t = create(&self.device);
        let invalid = pollster::block_on(invalid.pop());
        let oom = pollster::block_on(oom.pop());
        if let Some(e) = oom {
            self.faults.record(GpuError::OutOfMemory(format!("{what}: {e}")));
            return None;
        }
        if let Some(e) = invalid {
            self.faults.record(GpuError::Allocation(format!("{what}: {e}")));
            return None;
        }
        Some(t)
    }

    /// Draws one frame and presents it. Nothing is drawn once the device
    /// is lost; check [`Gpu::error`].
    pub fn render_frame(&mut self, segments: &[(FrameParams, &DrawList)], textures: &mut TextureManager) {
        if self.lost() {
            return;
        }
        if self.presenter.is_some() {
            self.render_generating(segments, textures);
            return;
        }
        let frame = match self.acquire_window_frame() {
            Ok(frame) => frame,
            Err(error) => {
                self.faults.record(error);
                return;
            }
        };
        let view = match (&self.target, &frame) {
            (_, Some(frame)) => frame.texture.create_view(&Default::default()),
            (Target::Headless { texture }, _) => texture.create_view(&Default::default()),
            // Chunk updates, corpse jobs and sky targets outlive the current
            // frame. Their CPU owners have already marked these draws complete.
            (Target::Surface(_), None) => self.window_buffer().create_view(&Default::default()),
        };
        let between: Vec<_> = self.rehearsed.iter().map(|t| t.create_view(&Default::default())).collect();
        self.shown_before += u64::from(frame.is_some());
        self.generated = self.draw_to(segments, textures, &view, &between, frame);
    }

    /// [`Gpu::render_frame`] with frame generation on a window: the images
    /// go to the presenter. Returns the drawn one.
    fn render_generating(&mut self, segments: &[(FrameParams, &DrawList)], textures: &mut TextureManager) -> Option<wgpu::Texture> {
        let mut presenter = self.presenter.take()?;
        let (w, h, format) = (self.width, self.height, self.format);
        let device = self.device.clone();
        let mut images = presenter.take(self.images_per_frame as usize, |t| (t.width(), t.height()) == (w, h), || headless_texture(&device, format, w, h));
        let drawn = images.pop()?;
        let between: Vec<_> = images.iter().map(|t| t.create_view(&Default::default())).collect();
        if !self.draw(segments, textures, &drawn.create_view(&Default::default()), &between) {
            presenter.give_back(images.len());
            images.clear();
        }
        images.push(drawn.clone());
        presenter.show(images, self.queue.given());
        self.presenter = Some(presenter);
        Some(drawn)
    }

    fn acquire_window_frame(&self) -> Result<Option<wgpu::SurfaceTexture>, GpuError> {
        let Target::Surface(window) = &self.target else { return Ok(None) };
        // The image before this one has to be back.
        self.queue.wait();
        let config = window.config.lock().unwrap_or_else(|p| p.into_inner());
        match window.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame) | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => Ok(Some(frame)),
            wgpu::CurrentSurfaceTexture::Occluded | wgpu::CurrentSurfaceTexture::Timeout => Ok(None),
            wgpu::CurrentSurfaceTexture::Outdated => {
                window.surface.configure(&self.device, &config);
                Ok(None)
            }
            wgpu::CurrentSurfaceTexture::Lost => Err(GpuError::Surface("window surface lost".into())),
            wgpu::CurrentSurfaceTexture::Validation => Err(GpuError::Surface("window surface validation failed".into())),
        }
    }

    fn window_buffer(&mut self) -> &wgpu::Texture {
        self.window_buffer.get_or_insert_with(|| headless_texture(&self.device, self.format, self.width, self.height))
    }

    /// Draw the ordinary frame once and return its top-to-bottom RGBA pixels.
    pub fn render_frame_capture(&mut self, segments: &[(FrameParams, &DrawList)], textures: &mut TextureManager)
        -> Result<Vec<u8>, GpuError> {
        if let Some(error) = self.error() { return Err(error); }
        if matches!(self.target, Target::Headless { .. }) {
            self.render_frame(segments, textures);
            return self.try_read_pixels();
        }
        // Surface textures only guarantee RENDER_ATTACHMENT. Present the same
        // readable image that is returned to the screenshot caller.
        let generating = if self.presenter.is_some() { self.render_generating(segments, textures) } else { None };
        let (frame, drawn) = match generating {
            Some(drawn) => (None, drawn),
            None => {
                let frame = self.acquire_window_frame()?;
                let drawn = self.window_buffer().clone();
                self.draw(segments, textures, &drawn.create_view(&Default::default()), &[]);
                (frame, drawn)
            }
        };
        let source = drawn.create_view(&Default::default());
        let mut encoder = self.device.create_command_encoder(&Default::default());
        if let Some(surface) = &frame {
            let target = surface.texture.create_view(&Default::default());
            wgpu::util::TextureBlitter::new(&self.device, self.format).copy(&self.device, &mut encoder, &source, &target);
        }
        let conversion = match self.format {
            wgpu::TextureFormat::Rgba8Unorm | wgpu::TextureFormat::Rgba8UnormSrgb |
            wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb => None,
            _ => {
                let format = wgpu::TextureFormat::Rgba8Unorm;
                let rgba = headless_texture(&self.device, format, self.width, self.height);
                wgpu::util::TextureBlitter::new(&self.device, format)
                    .copy(&self.device, &mut encoder, &source, &rgba.create_view(&Default::default()));
                Some(rgba)
            }
        };
        self.queue.submit([encoder.finish()]);
        if let Some(surface) = frame {
            self.queue.present(surface);
            self.shown_before += 1;
        }
        let mut pixels = self.read_texture_pixels(conversion.as_ref().unwrap_or(&drawn))?;
        if matches!(self.format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb) {
            for pixel in pixels.chunks_exact_mut(4) { pixel.swap(0, 2); }
        }
        Ok(pixels)
    }

    /// The headless target's pixels, RGBA, top row first. Panics with the
    /// device's error if it was lost or the read failed; see
    /// [`Gpu::try_read_pixels`].
    pub fn read_pixels(&self) -> Vec<u8> {
        self.try_read_pixels().unwrap_or_else(|e| panic!("pz-gpu read_pixels: {e}"))
    }

    /// The headless target's pixels (empty for a window surface), or why
    /// they could not be read.
    pub fn try_read_pixels(&self) -> Result<Vec<u8>, GpuError> {
        if let Some(e @ GpuError::DeviceLost(_)) = self.faults.get() {
            return Err(e);
        }
        let Target::Headless { texture } = &self.target else { return Ok(Vec::new()) };
        self.read_texture_pixels(texture)
    }

    fn read_texture_pixels(&self, texture: &wgpu::Texture) -> Result<Vec<u8>, GpuError> {
        let (w, h) = (self.width, self.height);
        let row = (w * 4).div_ceil(256) * 256;
        let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: u64::from(row * h),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        enc.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buf,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) },
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        self.queue.submit([enc.finish()]);
        let slice = buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        let polled = self.device.poll(wgpu::PollType::wait_indefinitely());
        let lost = |why: String| self.faults.get().unwrap_or(GpuError::DeviceLost(why));
        match rx.try_recv() {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(lost(format!("readback map: {e}"))),
            Err(_) => return Err(lost(format!("readback never mapped ({polled:?})"))),
        }
        let data = slice.get_mapped_range().map_err(|e| lost(format!("readback range: {e:?}")))?;
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            let start = (y * row) as usize;
            out.extend_from_slice(&data[start..start + (w * 4) as usize]);
        }
        Ok(out)
    }

    // ---- frame building ---------------------------------------------------

    /// Draws a frame into `view` and, with frame generation on and a world
    /// in the frame that continues the last one, the images that go before
    /// it into `between`. Returns whether it filled `between`.
    fn draw(&mut self, segments: &[(FrameParams, &DrawList)], textures: &mut TextureManager, view: &wgpu::TextureView, between: &[wgpu::TextureView]) -> bool {
        self.draw_to(segments, textures, view, between, None)
    }

    /// `window`, the image `view` is of, is shown once the frame is sent.
    fn draw_to(&mut self, segments: &[(FrameParams, &DrawList)], textures: &mut TextureManager, view: &wgpu::TextureView, between: &[wgpu::TextureView], window: Option<wgpu::SurfaceTexture>) -> bool {
        self.send_combined();
        let Scratch { vertices, indices, batches, model_blocks } = std::mem::take(&mut self.scratch);
        let plan = self.plan_world(segments);
        // Menus say nothing of how long the world takes.
        let timed = plan.is_none() && segments.iter().flat_map(|(_, list)| &list.cmds).any(|c| matches!(c, DrawCmd::ScreenPass { .. }));
        if timed {
            self.follow_clock();
        }
        let world_scale = plan.map_or(self.world_scale, |p| p.scale()[0]);
        let mut f = FrameBuilder { viewport: (self.width, self.height), world_scale, plan, vertices, indices, batches, model_blocks, ..Default::default() };
        let mut clear_first: Option<[f64; 4]> = None;
        for (i, (params, list)) in segments.iter().enumerate() {
            f.viewport = (params.width.min(self.width), params.height.min(self.height));
            f.origin = (0, 0);
            if let Some(c) = params.clear {
                if i == 0 {
                    clear_first = Some(c);
                } else {
                    let g = f.globals(&self.state, IDENTITY, 0.5);
                    f.clear(&self.state, g, gl::COLOR_BUFFER_BIT, c);
                }
            }
            // `DoStartFrameStuff`: blending on, new projection and viewport.
            self.state.blend = true;
            let (w, h) = (params.width as f32 * params.zoom, params.height as f32 * params.zoom);
            f.mvp = gl::ortho2d(0.0, w, h, 0.0);
            for cmd in &list.cmds {
                self.record(&mut f, cmd);
            }
        }
        self.take_warmed();
        for id in textures.take_destroyed() {
            self.forget_texture(id);
        }
        // One of the pages that are ready and not drawn yet.
        if let Some(id) = textures.next_arrived() {
            self.ensure_texture(id, textures);
        }
        // What this frame would need and is not built.
        let mut late = Vec::new();
        for i in 0..f.batches.len() {
            if let Some(id) = f.batches[i].texture {
                self.ensure_texture(id, textures);
            }
            if let Tex2::Texture(id) | Tex2::Surface(Some(id)) = f.batches[i].tex2 {
                self.ensure_texture(id, textures);
            }
            if let Some(id) = f.batches[i].tex3 {
                self.ensure_texture(id, textures);
            }
            if let (Tex2::Nearest, Some(id)) = (f.batches[i].tex2, f.batches[i].texture) {
                self.ensure_nearest(id);
            }
            if let (Tex2::Sampled { nearest, repeat }, Some(id)) = (f.batches[i].tex2, f.batches[i].texture) {
                self.ensure_sampled(id, nearest, repeat);
            }
            if let Some(op) = f.batches[i].vision {
                match op {
                    vispoly::Op::Polygon { .. } => self.vision.ensure_polygon(&self.device),
                    vispoly::Op::Blur { target, .. } => self.vision.ensure_blur(&self.device, target, self.format),
                }
                continue;
            }
            if let Some(op) = f.batches[i].outline {
                match op {
                    outline::Op::Solid { kind, cull, texture, .. } => {
                        if let Some(id) = texture {
                            self.ensure_texture(id, textures);
                        }
                        self.outlines.ensure_solid(&self.device, kind, cull);
                    }
                    outline::Op::Sprite { texture: outline::SpriteSource::Texture(id), .. } => self.ensure_texture(id, textures),
                    outline::Op::Sprite { .. } => {}
                    outline::Op::Thicken { .. } => self.outlines.ensure_thicken(&self.device),
                    outline::Op::Blit { target, .. } => self.outlines.ensure_blit(&self.device, target, self.format),
                }
                continue;
            }
            if let Some((key, _, _, ids)) = f.batches[i].vehicle {
                for id in ids.into_iter().filter(|&id| id != NO_TEXTURE) {
                    self.ensure_texture(id, textures);
                }
                if !self.vehicles.pipelines.contains_key(&key) && self.warm.is_patient(&Key::Vehicle(key)) {
                    late.push(Key::Vehicle(key));
                } else if self.vehicles.ensure(&self.device, self.format, key, self.mip_bias) {
                    self.warm.saw(Key::Vehicle(key));
                }
                self.ensure_vehicle_textures(ids);
                continue;
            }
            if let Some((_, kind, translucent)) = f.batches[i].world3d {
                self.world3d.ensure(&self.device, self.format, kind, translucent);
                continue;
            }
            match f.batches[i].model {
                Some((key, _, block)) => {
                    if let Some(c) = self.crowd.as_mut().filter(|_| f.batches[i].crowd.is_some()) {
                        let shown = f.batches[i].texture.and_then(|id| Some((id, self.views.get(&id)?, *self.filters.get(&id)?)));
                        let slot = match shown {
                            Some((id, view, _)) => c.texture(id, view),
                            None => Some(0),
                        };
                        if let Some(slot) = slot {
                            let key = (key.pass, key.target, key.mark);
                            if !c.pipelines.contains_key(&key) && self.warm.is_patient(&Key::Crowd(key)) {
                                late.push(Key::Crowd(key));
                            } else if c.ensure(&self.device, self.format, key, self.mip_bias) {
                                self.warm.saw(Key::Crowd(key));
                            }
                            f.model_blocks.uniforms[block.uniform as usize].ids = [slot, shown.map_or(0, |(.., filter)| crowd::sampler_number(filter)), block.palette, 0];
                            continue;
                        }
                        f.batches[i].crowd = None;
                    }
                    if !self.models.pipelines.contains_key(&key) && self.warm.is_patient(&Key::Model(key)) {
                        late.push(Key::Model(key));
                    } else if self.models.ensure(&self.device, self.format, key, self.mip_bias) {
                        self.warm.saw(Key::Model(key));
                    }
                }
                None => {
                    let key = f.batches[i].key;
                    if !self.pipelines.contains_key(&key) && self.warm.is_patient(&Key::Sprite(key)) {
                        late.push(Key::Sprite(key));
                    } else {
                        self.ensure_pipeline(key);
                    }
                }
            }
        }
        self.hurry(late);
        let world = f.world_end.zip(f.world_view);
        let world_view = f.world_view;
        let FrameBuilder { mut vertices, mut indices, mut globals, mut batches, passes, freed, mut model_blocks, vehicle_uniforms, outline_uniforms, sky, mut vis_vertices, vis_uniforms, mut w3d_vertices, w3d_uniforms, movers, .. } = f;
        let mut visbytes = vec![0u8; vis_uniforms.len().max(1) * vispoly::STRIDE as usize];
        for (i, u) in vis_uniforms.iter().enumerate() {
            let at = i * vispoly::STRIDE as usize;
            visbytes[at..at + std::mem::size_of::<vispoly::Uniforms>()].copy_from_slice(bytemuck::bytes_of(u));
        }
        let visbuf = self.frame_buffer(FrameBuffer::Visibility, &visbytes, wgpu::BufferUsages::UNIFORM);
        let visbind = self.frame_block(FrameBuffer::Visibility, "visibility", &visbuf, std::mem::size_of::<vispoly::Uniforms>() as u64, |gpu| &gpu.vision.uniform_layout);
        if vis_vertices.is_empty() {
            vis_vertices.push([0.0; 5]);
        }
        let visvbuf = self.frame_buffer(FrameBuffer::VisibilityVertices, bytemuck::cast_slice(&vis_vertices), wgpu::BufferUsages::VERTEX);
        let mut obytes = vec![0u8; outline_uniforms.len().max(1) * outline::PASS_STRIDE as usize];
        for (i, u) in outline_uniforms.iter().enumerate() {
            let at = i * outline::PASS_STRIDE as usize;
            obytes[at..at + std::mem::size_of::<outline::PassUniforms>()].copy_from_slice(bytemuck::bytes_of(u));
        }
        let obuf = self.frame_buffer(FrameBuffer::Outlines, &obytes, wgpu::BufferUsages::UNIFORM);
        let obind = self.frame_block(FrameBuffer::Outlines, "outline passes", &obuf, std::mem::size_of::<outline::PassUniforms>() as u64, |gpu| &gpu.outlines.pass_uniform_layout);
        let mut vbytes = vec![0u8; vehicle_uniforms.len().max(1) * vehicle::VEHICLE_STRIDE as usize];
        for (i, u) in vehicle_uniforms.iter().enumerate() {
            let at = i * vehicle::VEHICLE_STRIDE as usize;
            vbytes[at..at + std::mem::size_of::<vehicle::VehicleUniforms>()].copy_from_slice(bytemuck::bytes_of(u));
        }
        let vehbuf = self.frame_buffer(FrameBuffer::Vehicles, &vbytes, wgpu::BufferUsages::UNIFORM);
        let vehbind = self.frame_block(FrameBuffer::Vehicles, "vehicles", &vehbuf, std::mem::size_of::<vehicle::VehicleUniforms>() as u64, |gpu| &gpu.vehicles.uniform_layout);
        if model_blocks.uniforms.is_empty() {
            model_blocks.uniforms.push(model::ModelUniforms::zeroed());
        }
        if model_blocks.palettes.is_empty() {
            model_blocks.palettes.resize(pz_render::model::MAX_BONES, [[0.0; 4]; 4]);
        }
        // Storage buffers are for the crowd's draws, which read them whole.
        let blocks_usage = if self.crowd.is_some() { wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::STORAGE } else { wgpu::BufferUsages::UNIFORM };
        let mbuf = self.frame_buffer(FrameBuffer::Models, bytemuck::cast_slice(&model_blocks.uniforms), blocks_usage);
        let pbuf = self.frame_buffer(FrameBuffer::Palettes, bytemuck::cast_slice(&model_blocks.palettes), blocks_usage);
        let mbind = self.frame_bind(FrameBuffer::Models, [&mbuf, &pbuf], |gpu| {
            gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("models"),
                layout: &gpu.models.uniform_layout,
                entries: &[(0, &mbuf, model::MODEL_STRIDE), (1, &pbuf, model::PALETTE_STRIDE)].map(|(binding, buffer, size)| wgpu::BindGroupEntry {
                    binding,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer, offset: 0, size: wgpu::BufferSize::new(size) }),
                }),
            })
        });
        let crowded = self.crowd.is_some() && batches.iter().any(|b| b.crowd.is_some());
        let crowd_blocks = crowded.then(|| {
            if let Some(c) = &mut self.crowd {
                c.bind_textures(&self.device);
            }
            self.frame_bind(FrameBuffer::Palettes, [&mbuf, &pbuf], |gpu| gpu.crowd.as_ref().expect("there is one").bind_blocks(&gpu.device, &mbuf, &pbuf))
        });
        let mut w3bytes = vec![0u8; w3d_uniforms.len().max(1) * world3d::STRIDE as usize];
        for (i, u) in w3d_uniforms.iter().enumerate() {
            let at = i * world3d::STRIDE as usize;
            w3bytes[at..at + 64].copy_from_slice(bytemuck::bytes_of(u));
        }
        let w3buf = self.frame_buffer(FrameBuffer::World3d, &w3bytes, wgpu::BufferUsages::UNIFORM);
        let w3bind = self.frame_block(FrameBuffer::World3d, "world3d", &w3buf, 64, |gpu| &gpu.world3d.uniform_layout);
        if w3d_vertices.is_empty() {
            w3d_vertices.push(world3d::World3dVertex::zeroed());
        }
        let w3vbuf = self.frame_buffer(FrameBuffer::World3dVertices, bytemuck::cast_slice(&w3d_vertices), wgpu::BufferUsages::VERTEX);
        if vertices.is_empty() {
            vertices.push(Vertex::zeroed());
        }
        if indices.is_empty() {
            indices.push(0);
        }
        if globals.is_empty() {
            globals.push(Globals::zeroed());
        }
        let vbuf = self.frame_buffer(FrameBuffer::Vertices, bytemuck::cast_slice(&vertices), wgpu::BufferUsages::VERTEX);
        let ibuf = self.frame_buffer(FrameBuffer::Indices, bytemuck::cast_slice(&indices), wgpu::BufferUsages::INDEX);
        let mut gbytes = vec![0u8; globals.len() * GLOBALS_STRIDE as usize];
        for (i, g) in globals.iter().enumerate() {
            let at = i * GLOBALS_STRIDE as usize;
            gbytes[at..at + std::mem::size_of::<Globals>()].copy_from_slice(bytemuck::bytes_of(g));
        }
        let gbuf = self.frame_buffer(FrameBuffer::Globals, &gbytes, wgpu::BufferUsages::UNIFORM);
        let gbind = self.frame_block(FrameBuffer::Globals, "globals", &gbuf, std::mem::size_of::<Globals>() as u64, |gpu| &gpu.globals_layout);

        let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("frame") });
        let mut dynamic = self.dynamic.take();
        if let (true, Some((clock, _))) = (timed, &mut dynamic) {
            clock.start(&mut enc);
        }
        // The main target is cleared (if asked) by its first pass, even
        // when that pass is empty.
        let mut passes = passes;
        if !passes.iter().any(|p| p.target == PassTarget::Main) {
            passes.push(PassDesc { target: PassTarget::Main, clear: false, mips: Vec::new(), scene: None, wipe: Wipe::default(), batches: 0..0 });
        }
        let mut frame_gen = self.frame_gen.take();
        let temporal = std::cell::RefCell::new(self.temporal.take());
        let upscaled = plan.and(temporal.borrow().as_ref().and_then(|t| t.output().cloned()));
        // What was recorded before `enc`, in order.
        let recorded = std::cell::RefCell::new(Vec::new());
        // Encodes `passes`, the main target being `view`; without `all`
        // only the draws into the main target.
        let encode = |enc: &mut wgpu::CommandEncoder, passes: &[PassDesc], view: &wgpu::TextureView, clear_first: Option<[f64; 4]>, all: bool| {
        let mut main_cleared = false;
        for pass_desc in passes {
            if !all && pass_desc.target != PassTarget::Main {
                continue;
            }
            for &id in &pass_desc.mips {
                self.generate_mips(enc, id);
            }
            if let PassTarget::Sky(id, u) = pass_desc.target {
                self.sky_pass(enc, id, &sky[u]);
                continue;
            }
            if pass_desc.target == PassTarget::Upscale {
                let mut slot = temporal.borrow_mut();
                let (Some(t), Some(plan), Some(o), Some(view)) = (slot.as_mut(), plan, self.offscreen.as_ref(), world_view) else { continue };
                match t.finish(&self.device, &self.queue, enc, plan, view, &movers, &o.color, o.depth_stencil.texture()) {
                    Ok(None) => {}
                    // Its commands go between those before and those after.
                    Ok(Some(commands)) => {
                        let next = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("frame") });
                        let before = std::mem::replace(enc, next);
                        recorded.borrow_mut().extend([before.finish(), commands]);
                    }
                    Err(e) => {
                        eprintln!("DLSS stopped: {e}");
                        *slot = None;
                    }
                }
                continue;
            }
            if let PassTarget::Outline(i) = pass_desc.target {
                let Some(t) = self.outlines.targets.as_ref() else { continue };
                let load = if pass_desc.clear { wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT) } else { wgpu::LoadOp::Load };
                let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("outline"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &t.views[i as usize], depth_slice: None, resolve_target: None, ops: wgpu::Operations { load, store: wgpu::StoreOp::Store } })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                let white = self.white.as_ref().expect("white texture");
                for b in &batches[pass_desc.batches.clone()] {
                    let Some(op) = b.outline else { continue };
                    set_viewport(&mut pass, b, t.width, t.height, Pixels::default(), true);
                    match op {
                        outline::Op::Solid { kind, cull, mesh, uniform, texture } => {
                            let (Some(p), Some(m)) = (self.outlines.solid.get(&(kind, cull)), self.models.meshes.get(&mesh)) else { continue };
                            let tex = texture.and_then(|id| self.textures.get(&id)).unwrap_or(white);
                            pass.set_pipeline(p);
                            pass.set_bind_group(0, &mbind, &uniform.offsets());
                            pass.set_bind_group(1, tex, &[]);
                            pass.set_vertex_buffer(0, m.vertices.slice(..));
                            pass.set_index_buffer(m.indices.slice(..), wgpu::IndexFormat::Uint32);
                            pass.draw_indexed(0..m.count, 0, 0..1);
                        }
                        outline::Op::Thicken { vertical, uniform } => {
                            let Some(p) = self.outlines.thicken.as_ref() else { continue };
                            pass.set_pipeline(&p[usize::from(vertical)]);
                            pass.set_bind_group(0, &obind, &[uniform * outline::PASS_STRIDE as u32]);
                            pass.set_bind_group(1, &t.binds[if vertical { outline::THICK_H } else { outline::MASK } as usize], &[]);
                            pass.set_bind_group(2, &t.binds[outline::MASK as usize], &[]);
                            pass.draw(0..3, 0..1);
                        }
                        outline::Op::Sprite { texture, globals } => {
                            let tex = match texture {
                                outline::SpriteSource::Texture(id) => self.textures.get(&id),
                                outline::SpriteSource::Atlas(id) => self.chunks.get(&id).map(|c| &c.composite[1]),
                            };
                            let Some(tex) = tex else { continue };
                            pass.set_pipeline(&self.outlines.sprite);
                            pass.set_bind_group(0, &gbind, &[globals * GLOBALS_STRIDE as u32]);
                            pass.set_bind_group(1, tex, &[]);
                            pass.set_vertex_buffer(0, vbuf.slice(..));
                            pass.set_index_buffer(ibuf.slice(..), wgpu::IndexFormat::Uint32);
                            pass.draw_indexed(b.indices.clone(), 0, 0..1);
                        }
                        outline::Op::Blit { .. } => {}
                    }
                }
                continue;
            }
            if pass_desc.target == PassTarget::VisBlur {
                let Some(t) = self.vision.targets.as_ref() else { continue };
                let (load, dload) = if pass_desc.clear { (wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), wgpu::LoadOp::Clear(1.0)) } else { (wgpu::LoadOp::Load, wgpu::LoadOp::Load) };
                let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("visBlur"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &t.color, depth_slice: None, resolve_target: None, ops: wgpu::Operations { load, store: wgpu::StoreOp::Store } })],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment { view: &t.depth, depth_ops: Some(wgpu::Operations { load: dload, store: wgpu::StoreOp::Store }), stencil_ops: None }),
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                for b in &batches[pass_desc.batches.clone()] {
                    let Some(vispoly::Op::Polygon { start, end, uniform }) = b.vision else { continue };
                    let Some(p) = self.vision.polygon.as_ref() else { continue };
                    if start == end {
                        continue;
                    }
                    pass.set_viewport(0.0, 0.0, t.size[0].min(t.hw[0]) as f32, t.size[1].min(t.hw[1]) as f32, 0.0, 1.0);
                    pass.set_pipeline(p);
                    pass.set_bind_group(0, &visbind, &[uniform * vispoly::STRIDE as u32]);
                    pass.set_vertex_buffer(0, visvbuf.slice(..));
                    pass.draw(start..end, 0..1);
                }
                continue;
            }
            // The texture's pixels for each one of `tw` and `th`.
            let mut px = Pixels::default();
            let (color_view, depth_view, load, depth_ops, stencil_ops, tw, th) = match pass_desc.target {
                PassTarget::Main => {
                    let load = match clear_first.filter(|_| !main_cleared) {
                        Some(c) => wgpu::LoadOp::Clear(wgpu::Color { r: c[0], g: c[1], b: c[2], a: c[3] }),
                        None => wgpu::LoadOp::Load,
                    };
                    main_cleared = true;
                    let keep = wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store };
                    (view, &self.depth_stencil, load, Some(keep), Some(wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store }), self.width, self.height)
                }
                PassTarget::Chunk(id) | PassTarget::Atlas(id) => {
                    let Some(c) = self.chunks.get(&id) else { continue };
                    let (load, dload) = if pass_desc.clear {
                        (wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), wgpu::LoadOp::Clear(1.0))
                    } else {
                        (wgpu::LoadOp::Load, wgpu::LoadOp::Load)
                    };
                    (&c.color, &c.depth, load, Some(wgpu::Operations { load: dload, store: wgpu::StoreOp::Store }), None, c.width, c.height)
                }
                PassTarget::Sky(..) => continue,
                PassTarget::VisBlur | PassTarget::Upscale => continue,
                PassTarget::WeatherFx(i) => {
                    let Some(o) = self.weather[i].as_ref() else { continue };
                    let (load, dload) = if pass_desc.clear {
                        (wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), wgpu::LoadOp::Clear(1.0))
                    } else {
                        (wgpu::LoadOp::Load, wgpu::LoadOp::Load)
                    };
                    let keep_s = wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store };
                    (&o.color, &o.depth_stencil, load, Some(wgpu::Operations { load: dload, store: wgpu::StoreOp::Store }), Some(keep_s), o.width, o.height)
                }
                PassTarget::Outline(_) => continue,
                PassTarget::Offscreen => {
                    let Some(o) = self.offscreen.as_ref() else { continue };
                    px = Pixels { scale: o.scale, shift: plan.map_or([0.0; 2], |p| p.jitter), size: o.pixels };
                    let keep = wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store };
                    let keep_s = wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store };
                    (&o.color, &o.depth_stencil, wgpu::LoadOp::Load, Some(keep), Some(keep_s), o.width, o.height)
                }
            };
            // `Scene3DBegin`: clear the depth buffer, and the colour if asked.
            let (load, depth_ops) = match pass_desc.scene {
                Some(c) => (
                    match c {
                        Some(c) => wgpu::LoadOp::Clear(wgpu::Color { r: f64::from(c[0]), g: f64::from(c[1]), b: f64::from(c[2]), a: f64::from(c[3]) }),
                        None => load,
                    },
                    Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
                ),
                None => (load, depth_ops),
            };
            let Wipe { color, depth, stencil } = pass_desc.wipe;
            let load = color.map_or(load, |c| wgpu::LoadOp::Clear(wgpu::Color { r: c[0], g: c[1], b: c[2], a: c[3] }));
            let depth_ops = depth_ops.map(|o| if depth { wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), ..o } } else { o });
            let stencil_ops = stencil_ops.map(|o| stencil.map_or(o, |s| wgpu::Operations { load: wgpu::LoadOp::Clear(s), ..o }));
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("sprites"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: color_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment { view: depth_view, depth_ops, stencil_ops }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_vertex_buffer(0, vbuf.slice(..));
            pass.set_index_buffer(ibuf.slice(..), wgpu::IndexFormat::Uint32);
            let white = self.white.as_ref().expect("white texture");
            // The quads or the model drawn last, if nothing else changed the
            // pass since: what the next ones share with them stays set.
            let mut last: Option<(&Batch, &wgpu::BindGroup, [u32; 4])> = None;
            // The model whose vertices are bound in place of the quads'.
            let mut bound: Option<u64> = None;
            // The crowd's meshes are, and its blocks and textures.
            let mut crowded = false;
            for b in &batches[pass_desc.batches.clone()] {
                let prev = last.take();
                let [sx, sy, sw, sh] = match b.scissor {
                    Some(s) if !matches!(pass_desc.target, PassTarget::Chunk(_)) => clip_scissor(s, tw, th),
                    _ => [0, 0, tw, th],
                };
                if sw == 0 || sh == 0 {
                    continue;
                }
                let scissor = [sx, sy, sw, sh];
                let same_viewport = prev.is_some_and(|(p, _, _)| (p.viewport, p.origin) == (b.viewport, b.origin));
                let same_scissor = prev.is_some_and(|(_, _, s)| s == scissor);
                if let (Some((key, _, u)), Some(span), Some(c), Some(blocks)) = (b.model, b.crowd, &self.crowd, &crowd_blocks) {
                    let Some(p) = c.pipelines.get(&(key.pass, key.target, key.mark)) else { continue };
                    if !same_viewport {
                        set_viewport(&mut pass, b, tw, th, px, pass_desc.target != PassTarget::Main);
                    }
                    if !same_scissor {
                        set_scissor(&mut pass, scissor, px);
                    }
                    let before = prev.and_then(|(p, ..)| p.crowd.and(p.model));
                    if !before.is_some_and(|(k, ..)| (k.pass, k.target, k.mark) == (key.pass, key.target, key.mark)) {
                        pass.set_pipeline(p);
                    }
                    if let Some(mark) = b.mark.filter(|_| prev.and_then(|(p, ..)| p.mark) != b.mark) {
                        pass.set_stencil_reference(mark);
                    }
                    if !crowded {
                        c.bind(&mut pass, blocks);
                        bound = None;
                        crowded = true;
                    }
                    pass.draw_indexed(span.first..span.first + span.count, span.base, u.uniform..u.uniform + 1);
                    last = Some((b, white, scissor));
                    continue;
                }
                let prev = prev.filter(|(p, ..)| p.crowd.is_none());
                if let Some((key, mesh, u)) = b.model {
                    crowded = false;
                    let (Some(p), Some(m)) = (self.models.pipelines.get(&key), self.models.meshes.get(&mesh)) else { continue };
                    let tex = b.texture.and_then(|id| self.textures.get(&id)).unwrap_or(white);
                    if !same_viewport {
                        set_viewport(&mut pass, b, tw, th, px, pass_desc.target != PassTarget::Main);
                    }
                    if !same_scissor {
                        set_scissor(&mut pass, scissor, px);
                    }
                    let model = prev.and_then(|(p, t, _)| Some((p.model?.0, t)));
                    if model.is_none_or(|(k, _)| k != key) {
                        pass.set_pipeline(p);
                    }
                    if let Some(mark) = b.mark {
                        pass.set_stencil_reference(mark);
                    }
                    pass.set_bind_group(0, &mbind, &u.offsets());
                    if !model.is_some_and(|(_, t)| std::ptr::eq(t, tex)) {
                        pass.set_bind_group(1, tex, &[]);
                    }
                    if bound != Some(mesh) {
                        pass.set_vertex_buffer(0, m.vertices.slice(..));
                        pass.set_index_buffer(m.indices.slice(..), wgpu::IndexFormat::Uint32);
                        bound = Some(mesh);
                    }
                    pass.draw_indexed(0..m.count, 0, 0..1);
                    last = Some((b, tex, scissor));
                    continue;
                }
                if bound.take().is_some() | std::mem::take(&mut crowded) {
                    pass.set_vertex_buffer(0, vbuf.slice(..));
                    pass.set_index_buffer(ibuf.slice(..), wgpu::IndexFormat::Uint32);
                }
                if let Some(op) = b.vision {
                    let vispoly::Op::Blur { uniform, target, viewport } = op else { continue };
                    let fmt = match target {
                        TargetKind::Main => self.format,
                        TargetKind::Offscreen => state::OFFSCREEN_COLOR_FORMAT,
                        TargetKind::Chunk => state::CHUNK_COLOR_FORMAT,
                    };
                    let (Some(p), Some(t)) = (self.vision.blur.get(&(target, fmt)), self.vision.targets.as_ref()) else { continue };
                    // glViewport(screenLeft, screenTop, ...): GL counts y
                    // from the bottom, as texture targets store it.
                    let [vx, vy, vw, vh] = viewport;
                    let vy = if pass_desc.target == PassTarget::Main { th as f32 - vy - vh } else { vy };
                    let (x0, y0) = (vx.max(0.0), vy.max(0.0));
                    let (x1, y1) = ((vx + vw).min(tw as f32), (vy + vh).min(th as f32));
                    if x1 <= x0 || y1 <= y0 {
                        continue;
                    }
                    px.set_viewport(&mut pass, vx, vy, vw, vh);
                    set_scissor(&mut pass, [x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32], px);
                    pass.set_pipeline(p);
                    pass.set_bind_group(0, &visbind, &[uniform * vispoly::STRIDE as u32]);
                    pass.set_bind_group(1, &t.color_bind, &[]);
                    pass.set_bind_group(2, &t.depth_bind, &[]);
                    pass.draw(0..6, 0..1);
                    continue;
                }
                if let Some(op) = b.outline {
                    let outline::Op::Blit { target, uniform } = op else { continue };
                    let fmt = match target {
                        TargetKind::Main => self.format,
                        TargetKind::Offscreen => state::OFFSCREEN_COLOR_FORMAT,
                        TargetKind::Chunk => state::CHUNK_COLOR_FORMAT,
                    };
                    let (Some(p), Some(t)) = (self.outlines.blit.get(&(target, fmt)), self.outlines.targets.as_ref()) else { continue };
                    set_viewport(&mut pass, b, tw, th, px, pass_desc.target != PassTarget::Main);
                    set_scissor(&mut pass, [sx, sy, sw, sh], px);
                    pass.set_pipeline(p);
                    pass.set_bind_group(0, &obind, &[uniform * outline::PASS_STRIDE as u32]);
                    pass.set_bind_group(1, &t.binds[outline::THICK_V as usize], &[]);
                    pass.set_bind_group(2, &t.binds[outline::MASK as usize], &[]);
                    pass.draw(0..3, 0..1);
                    continue;
                }
                if let Some((u, kind, translucent)) = b.world3d {
                    let Some(p) = self.world3d.pipelines.get(&(kind, translucent)) else { continue };
                    let tex = b.texture.and_then(|id| self.textures.get(&id)).unwrap_or(white);
                    set_viewport(&mut pass, b, tw, th, px, pass_desc.target != PassTarget::Main);
                    set_scissor(&mut pass, [sx, sy, sw, sh], px);
                    pass.set_pipeline(p);
                    pass.set_bind_group(0, &w3bind, &[u * world3d::STRIDE as u32]);
                    pass.set_bind_group(1, tex, &[]);
                    pass.set_bind_group(2, &self.world3d.sampler_bind, &[]);
                    pass.set_vertex_buffer(0, w3vbuf.slice(..));
                    pass.draw(b.indices.clone(), 0..1);
                    pass.set_vertex_buffer(0, vbuf.slice(..));
                    continue;
                }
                if let Some((key, mesh, u, ids)) = b.vehicle {
                    let (Some(p), Some(m), Some(tex)) = (self.vehicles.pipelines.get(&key), self.vehicles.meshes.get(&mesh), self.vehicles.bind_groups.get(&ids)) else { continue };
                    set_viewport(&mut pass, b, tw, th, px, pass_desc.target != PassTarget::Main);
                    set_scissor(&mut pass, [sx, sy, sw, sh], px);
                    pass.set_pipeline(p);
                    if let Some(mark) = b.mark {
                        pass.set_stencil_reference(mark);
                    }
                    pass.set_bind_group(0, &vehbind, &[u * vehicle::VEHICLE_STRIDE as u32]);
                    pass.set_bind_group(1, tex, &[]);
                    pass.set_vertex_buffer(0, m.vertices.slice(..));
                    pass.set_index_buffer(m.indices.slice(..), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(0..m.count, 0, 0..1);
                    pass.set_vertex_buffer(0, vbuf.slice(..));
                    pass.set_index_buffer(ibuf.slice(..), wgpu::IndexFormat::Uint32);
                    continue;
                }
                let tex = match b.tex2 {
                    Tex2::Chunk(id, linear, small) => match self.chunks.get(&id) {
                        Some(c) => {
                            pass.set_bind_group(2, &c.depth_bind, &[]);
                            &c.composite[usize::from(linear) + 2 * usize::from(small)]
                        }
                        None => continue,
                    },
                    Tex2::Texture(id) => {
                        let Some(t2) = self.textures.get(&id) else { continue };
                        pass.set_bind_group(2, t2, &[]);
                        b.texture.and_then(|id| self.textures.get(&id)).unwrap_or(white)
                    }
                    Tex2::Nearest => match b.texture.and_then(|id| self.nearest.get(&id)) {
                        Some(bg) => bg,
                        None => continue,
                    },
                    Tex2::Sampled { nearest, repeat } => match b.texture.and_then(|id| {
                        let filter = sampled_filter(*self.filters.get(&id)?, nearest, repeat);
                        self.sampled.get(&(id, filter))
                    }) {
                        Some(bg) => bg,
                        None => continue,
                    },
                    Tex2::Upscaled => match &upscaled {
                        Some(bind) => bind,
                        None => continue,
                    },
                    Tex2::Offscreen => match self.offscreen.as_ref() {
                        Some(o) => &o.bind,
                        None => continue,
                    },
                    Tex2::Surface(id) => {
                        pass.set_bind_group(2, id.and_then(|id| self.textures.get(&id)).unwrap_or(white), &[]);
                        pass.set_bind_group(3, b.tex3.and_then(|id| self.textures.get(&id)).unwrap_or(white), &[]);
                        b.texture.and_then(|id| self.textures.get(&id)).unwrap_or(white)
                    }
                    Tex2::None => b.texture.and_then(|id| self.textures.get(&id)).unwrap_or(white),
                };
                if let (Some(id), false) = (b.tex3, matches!(b.tex2, Tex2::Surface(_))) {
                    let Some(t3) = self.textures.get(&id) else { continue };
                    pass.set_bind_group(3, t3, &[]);
                }
                let Some(pipeline) = self.pipelines.get(&b.key) else { continue };
                let same = |f: &dyn Fn(&Batch, &wgpu::BindGroup) -> bool| prev.is_some_and(|(p, t, _)| p.model.is_none() && f(p, t));
                if !same_viewport {
                    set_viewport(&mut pass, b, tw, th, px, pass_desc.target != PassTarget::Main);
                }
                if !same(&|p, _| p.key == b.key) {
                    pass.set_pipeline(pipeline);
                }
                if !same(&|p, _| p.globals == b.globals) {
                    pass.set_bind_group(0, &gbind, &[b.globals * GLOBALS_STRIDE as u32]);
                }
                if !same(&|_, t| std::ptr::eq(t, tex)) {
                    pass.set_bind_group(1, tex, &[]);
                }
                if !same(&|p, _| p.stencil_ref == b.stencil_ref) {
                    pass.set_stencil_reference(b.stencil_ref);
                }
                if !same_scissor {
                    set_scissor(&mut pass, scissor, px);
                }
                pass.draw_indexed(b.indices.clone(), 0, 0..1);
                last = Some((b, tex, scissor));
            }
            drop(pass);
        }
        };
        let mut generated = false;
        match (frame_gen.as_mut(), world) {
            (Some(fg), Some((world_end, camera))) => {
                let (world_passes, ui_passes) = split_passes(passes, world_end);
                let image = fg.next_image(&self.device, self.width, self.height).create_view(&Default::default());
                encode(&mut enc, &world_passes, &image, clear_first, true);
                generated = fg.analyse(&self.device, &self.queue, &mut enc, camera) && !between.is_empty();
                // The UI goes over every image; what it draws elsewhere
                // (avatars) once.
                let mut first = true;
                if generated {
                    for (i, target) in between.iter().enumerate() {
                        fg.between(&self.device, &self.queue, &mut enc, target, i as u32 + 1, between.len() as u32 + 1);
                        encode(&mut enc, &ui_passes, target, None, first);
                        first = false;
                    }
                }
                self.image_blitter.copy(&self.device, &mut enc, &image, view);
                encode(&mut enc, &ui_passes, view, None, first);
            }
            (fg, _) => {
                if let Some(fg) = fg {
                    fg.forget();
                }
                encode(&mut enc, &passes, view, clear_first, true);
            }
        }
        self.frame_gen = frame_gen;
        let recorded = recorded.into_inner();
        self.temporal = temporal.into_inner();
        if let Some((clock, _)) = &mut dynamic {
            clock.stop(&mut enc);
        }
        let times = dynamic.as_mut().and_then(|(clock, _)| clock.times());
        self.queue.send(sending::Frame { before: recorded, encoder: enc, times, window });
        self.dynamic = dynamic;
        for id in freed {
            self.chunks.remove(&id);
        }
        vertices.clear();
        indices.clear();
        batches.clear();
        model_blocks.clear();
        self.scratch = Scratch { vertices, indices, batches, model_blocks };
        generated
    }

    /// The chunk texture being drawn is done: where it has something.
    fn keep_drawn(&mut self, f: &mut FrameBuilder) {
        if let Some((id, drawn)) = f.drawn.take() {
            if let Some(c) = self.chunks.get_mut(&id) {
                c.drawn = drawn;
            }
        }
    }

    fn record(&mut self, f: &mut FrameBuilder, cmd: &DrawCmd) {
        match cmd {
            DrawCmd::Sprite(s) => {
                if f.blacks_out(&self.state, s) {
                    let black = GlState { clear_color: [0.0, 0.0, 0.0, 1.0], ..self.state.clone() };
                    if f.wipe(&black, gl::COLOR_BUFFER_BIT, (self.width, self.height)) {
                        return;
                    }
                }
                let g = f.globals(&self.state, f.mvp_for_target(), 0.5);
                let key = self.key(f, Program::Default);
                f.push(key, s.texture.as_ref().and_then(|t| t.id), Tex2::None, &self.state, g, sprite_vertices(s));
            }
            DrawCmd::SampledSprite { sprite, nearest, repeat } => {
                let g = f.globals(&self.state, f.mvp_for_target(), 0.5);
                let key = self.key(f, Program::Default);
                let texture = sprite.texture.as_ref().and_then(|t| t.id);
                let sampling = if texture.is_some() && (*nearest || *repeat) {
                    Tex2::Sampled { nearest: *nearest, repeat: *repeat }
                } else {
                    Tex2::None
                };
                f.push(key, texture, sampling, &self.state, g, sprite_vertices(sprite));
            }
            DrawCmd::WorldSprite(s, shader) => {
                let mut g = f.globals(&self.state, f.mvp_for_target(), 0.5);
                let mut v = sprite_vertices(s);
                let (program, tex2) = match shader {
                    WorldShader::Default { z } => {
                        // GL clip z (-1..1) to window depth.
                        let wz = (z + 1.0) * 0.5;
                        v.iter_mut().for_each(|v| v.depth = [wz, 0.0]);
                        (Program::WorldDefault, Tex2::None)
                    }
                    WorldShader::TileDepth { depth, uv1, front, far, opaque } => {
                        for (vx, uv) in v.iter_mut().zip(uv1) {
                            vx.uv1 = *uv;
                            vx.depth = [*front, *far];
                        }
                        let Some(id) = depth.id else { return };
                        (if *opaque { Program::OpaqueDepth } else { Program::TileDepth }, Tex2::Texture(id))
                    }
                    WorldShader::Cutaway { depth, uv1, stencil, uv2, front, far, discard_value } => {
                        for ((vx, a), b) in v.iter_mut().zip(uv1).zip(uv2) {
                            vx.uv1 = *a;
                            vx.uv2 = *b;
                            vx.depth = [*front, *far];
                        }
                        let (Some(id), Some(sid)) = (depth.id, stencil.id) else { return };
                        f.tex3 = Some(sid);
                        let mut gl = f.globals[g as usize];
                        gl.extra = *discard_value;
                        g = f.push_globals(gl);
                        (Program::Cutaway, Tex2::Texture(id))
                    }
                    WorldShader::CutawayNoDepth { stencil, uv2 } => {
                        for (vx, b) in v.iter_mut().zip(uv2) {
                            vx.uv2 = *b;
                        }
                        let Some(sid) = stencil.id else { return };
                        f.tex3 = Some(sid);
                        (Program::CutawayNoDepth, Tex2::Texture(sid))
                    }
                    WorldShader::Seam { depth, uv1, mask, uv2, front, far } => {
                        for ((vx, a), b) in v.iter_mut().zip(uv1).zip(uv2) {
                            vx.uv1 = *a;
                            vx.uv2 = *b;
                            vx.depth = [*front, *far];
                        }
                        let (Some(id), Some(mid)) = (depth.id, mask.id) else { return };
                        f.tex3 = Some(mid);
                        (Program::Seam, Tex2::Texture(id))
                    }
                };
                let key = self.key(f, program);
                f.push(key, s.texture.as_ref().and_then(|t| t.id), tex2, &self.state, g, v);
                f.tex3 = None;
            }
            DrawCmd::Quad { texture, x, y, w, h, color } => {
                let mut dl = DrawList::default();
                dl.render(texture.as_ref(), *x, *y, *w, *h, *color);
                for c in &dl.cmds {
                    self.record(f, c);
                }
            }
            DrawCmd::Clear(mask) => {
                let g = f.globals(&self.state, IDENTITY, 1.0);
                for bit in [gl::STENCIL_BUFFER_BIT, gl::DEPTH_BUFFER_BIT, gl::COLOR_BUFFER_BIT] {
                    if mask & bit != 0 && !f.wipe(&self.state, bit, (self.width, self.height)) {
                        f.clear(&self.state, g, bit, self.state.clear_color);
                    }
                }
            }
            DrawCmd::Ortho { left, right, bottom, top, width, height } => {
                f.mvp = gl::ortho2d(*left, *right, *bottom, *top);
                f.viewport = (*width, *height);
            }
            DrawCmd::Viewport { x, y, width, height } => {
                f.origin = (*x, *y);
                f.viewport = (*width, *height);
            }
            DrawCmd::ChunkBegin { id, width, height, clear } => {
                self.ensure_chunk(*id, *width, *height);
                // TextureFBO.startDrawing remembers the bound buffer.
                if !matches!(f.target, PassTarget::Chunk(_)) {
                    f.chunk_return = f.target;
                    f.chunk_origin = f.origin;
                }
                // StartFrameFlipY: glViewport(0, 0, w, h).
                f.origin = (0, 0);
                self.keep_drawn(f);
                let before = self.chunks.get(id).filter(|_| !clear).map(|c| c.drawn.clone());
                f.drawn = Some((*id, before.unwrap_or_else(|| Drawn::nothing(*width, *height))));
                f.target = PassTarget::Chunk(*id);
                f.passes.push(PassDesc { target: f.target, clear: *clear, mips: Vec::new(), scene: None, wipe: Wipe::default(), batches: f.batches.len()..f.batches.len() });
            }
            DrawCmd::ChunkEnd => {
                // FBORenderChunk.endRenderThread: glGenerateMipmap. Here once
                // it is seen from far enough, which may be never.
                if let PassTarget::Chunk(id) = f.target {
                    if let Some(c) = self.chunks.get_mut(&id) {
                        c.stale = true;
                    }
                }
                self.keep_drawn(f);
                f.target = f.chunk_return;
                f.origin = f.chunk_origin;
            }
            DrawCmd::ChunkComposite { id, x, y, w, h, color, chunk_depth, mag_linear } => {
                let Some(chunk) = self.chunks.get(id) else { return };
                // Its pixels for each one it is drawn on.
                let mvp = f.mvp_for_target();
                let across = |size: u32, side: f32, a: usize, pixels: u32| size as f32 / ((mvp[0][a] * side).hypot(mvp[1][a] * side) * 0.5 * pixels as f32 * f.pixel_scale()).max(1e-3);
                let bias = if f.target == PassTarget::Offscreen { self.mip_bias.exp2() } else { 1.0 };
                let turned = mvp[0][1] != 0.0 || mvp[1][0] != 0.0;
                let small = turned || across(chunk.width, *w, 0, f.viewport.0).max(across(chunk.height, *h, 1, f.viewport.1)) * bias > 1.001;
                // Where there is nothing nothing is drawn, whatever the last
                // draw left the alpha test at: with it off, that would only
                // write there the depth of what is farthest.
                let mut st = self.state.clone();
                if !st.discards_clear() {
                    (st.alpha_test, st.alpha_func, st.alpha_ref) = (true, gl::GREATER, 0.0);
                }
                let g = f.globals(&st, mvp, 0.5);
                let parts: Vec<drawn::Part> = chunk.drawn.parts().collect();
                let key = self.key(f, Program::Composite);
                for drawn::Part { u: [u0, u1], v: [v0, v1] } in parts {
                    let vertex = |u: f32, v: f32| Vertex { pos: [x + w * u, y + h * v], uv: [u, v], color: *color, uv1: [0.0; 2], uv2: [0.0; 2], depth: [*chunk_depth, 0.0] };
                    let v = [vertex(u0, v0), vertex(u1, v0), vertex(u1, v1), vertex(u0, v1)];
                    f.push(key, None, Tex2::Chunk(*id, *mag_linear, small), &self.state, g, v);
                }
                let stale = self.chunks.get_mut(id).filter(|c| small && c.stale);
                if let (Some(c), Some(pass)) = (stale, f.passes.last_mut()) {
                    c.stale = false;
                    pass.mips.push(*id);
                }
            }
            DrawCmd::ChunkFree(id) => f.freed.push(*id),
            DrawCmd::AtlasBegin { .. } | DrawCmd::AtlasEnd | DrawCmd::AtlasQuad { .. } => self.record_atlas(f, cmd),
            DrawCmd::OffscreenBegin { width, height } => {
                self.ensure_offscreen(*width, *height, f.plan);
                f.target = PassTarget::Offscreen;
            }
            DrawCmd::OffscreenEnd => f.target = PassTarget::Main,
            DrawCmd::WeatherFxBegin { index, width, height } => {
                let i = (*index).min(1);
                self.ensure_weather(i, *width, *height);
                // TextureFBO.startDrawing remembers the bound buffer.
                if !matches!(f.target, PassTarget::WeatherFx(_)) {
                    f.fx_return = f.target;
                    f.fx_origin = f.origin;
                }
                // Weather-mask FBOs are player-sized; reset any split-screen
                // shared-buffer viewport origin while drawing into them.
                f.origin = (0, 0);
                f.target = PassTarget::WeatherFx(i);
                f.passes.push(PassDesc { target: f.target, clear: true, mips: Vec::new(), scene: None, wipe: Wipe::default(), batches: f.batches.len()..f.batches.len() });
            }
            DrawCmd::WeatherFxEnd => {
                f.target = f.fx_return;
                f.origin = f.fx_origin;
            }
            DrawCmd::FogCircle { sprite, width, height } => {
                // The shader's own u_mvp, flipped like any texture target's.
                let mut m = gl::ortho2d(0.0, *width, *height, 0.0);
                if f.target != PassTarget::Main {
                    for col in &mut m {
                        col[1] = -col[1];
                    }
                }
                let g = f.globals(&self.state, m, 0.5);
                let key = self.key(f, Program::FogCircle);
                f.push(key, sprite.texture.as_ref().and_then(|t| t.id), Tex2::None, &self.state, g, sprite_vertices(sprite));
            }
            DrawCmd::ImprovedFog(d) => {
                // ImprovedFogDrawer.render: blend 770/771, depth test LESS
                // without writes, then GLStateRenderThread.restore.
                let saved = self.state.clone();
                self.state.blend = true;
                self.state.blend_func = [gl::SRC_ALPHA, gl::ONE_MINUS_SRC_ALPHA, gl::SRC_ALPHA, gl::ONE_MINUS_SRC_ALPHA];
                self.state.depth_test = true;
                self.state.depth_func = gl::LESS;
                self.state.depth_mask = false;
                self.state.alpha_test = false;
                let flip = if f.target == PassTarget::Main { f.viewport.1 as f32 } else { -f.pixel_scale() };
                let key = self.key(f, Program::Fog);
                let tex = d.noise.as_ref().and_then(|t| t.id);
                let color = pz_render::color_to_abgr(1.0, 1.0, 1.0, d.alpha);
                for (i, r) in d.rects.iter().enumerate() {
                    let u = d.uniforms(i);
                    let mut g = Globals::zeroed();
                    g.mvp = f.mvp_for_target();
                    g.alpha_func = 8;
                    g.clip_z = 0.5;
                    g.extra = flip;
                    g.screen = [u.screen_info, u.rectangle_info];
                    let c = u.color_info;
                    g.surface = [u.world_offset, u.param_info, u.camera_info, [c[0], c[1], c[2], u.texture_info[2]], [u.scaling_info[0], u.scaling_info[1], u.texture_info[0], u.texture_info[3]]];
                    let gi = f.push_globals(g);
                    let [sx, sy, ex, ey] = r.pos;
                    let [u0, v0, u1, v1] = r.uv;
                    let corner = |x: f32, y: f32, uu: f32, vv: f32, d: f32| Vertex { pos: [x, y], uv: [uu, vv], color, uv1: [0.0; 2], uv2: [0.0; 2], depth: [d, 0.0] };
                    let v = [corner(sx, sy, u0, v0, r.depth[0]), corner(ex, sy, u1, v0, r.depth[1]), corner(ex, ey, u1, v1, r.depth[2]), corner(sx, ey, u0, v1, r.depth[3])];
                    f.push_split(key, tex, Tex2::None, &self.state, gi, v, true);
                }
                self.state = saved;
            }
            DrawCmd::Model(d) => {
                if d.alpha < 0.01 {
                    return;
                }
                let span = self.crowd.as_mut().and_then(|c| c.mesh(&self.device, &self.queue, &d.mesh));
                if span.is_none() && !self.models.meshes.contains_key(&d.mesh.id) {
                    let m = model::upload(&self.device, &self.queue, &d.mesh);
                    self.models.meshes.insert(d.mesh.id, m);
                }
                let flip = f.target != PassTarget::Main;
                let u = f.model_blocks.push(d, flip);
                if f.drawing_chunk() {
                    let corners = *self.boxes.entry(d.mesh.id).or_insert_with(|| drawn::corners(&d.mesh.vertices, d.mesh.kind.stride()));
                    f.drew(drawn::around(d, corners, flip));
                }
                let mark = f.mark(&d.mvp, None);
                let key = model::ModelKey { kind: d.mesh.kind, pass: d.pass, target: f.target.kind(), mark: mark.is_some() };
                f.push_model(key, d.mesh.id, u, d.texture.as_ref().and_then(|t| t.id), &self.state);
                let b = f.batches.last_mut().expect("batch");
                (b.crowd, b.mark) = (span, mark);
            }
            DrawCmd::VisibilityPolygon(d) => {
                if d.blur_size[0] == 0 || d.blur_size[1] == 0 {
                    return;
                }
                // initBlur: GL_LINEAR, GL_REPEAT.
                let sampler = self.sampler((false, false, false, false));
                self.vision.ensure_targets(&self.device, &self.texture_layout, &self.chunk_depth_layout, &sampler, d.blur_size);
                let hw = self.vision.targets.as_ref().expect("targets").hw;
                let back = f.target;
                // renderPolygons: the cleared blur target, the current
                // projection, viewport 0, 0, blur size.
                f.target = PassTarget::VisBlur;
                let mvp = f.mvp_for_target();
                let start = f.vis_vertices.len() as u32;
                f.vis_vertices.extend_from_slice(&d.vertices);
                let end = f.vis_vertices.len() as u32;
                f.vis_uniforms.push(vispoly::Uniforms { mvp, a: [0.0; 4], b: [0.0; 4], c: [0.0; 4], d: [0.0; 4] });
                let uniform = (f.vis_uniforms.len() - 1) as u32;
                let at = f.batches.len();
                f.passes.push(PassDesc { target: PassTarget::VisBlur, clear: true, mips: Vec::new(), scene: None, wipe: Wipe::default(), batches: at..at });
                f.push_vision(vispoly::Op::Polygon { start, end, uniform }, &self.state);
                f.target = back;
                // renderToScreen over the player's screen rectangle.
                let main_height = (back == PassTarget::Main).then_some(self.height);
                f.vis_uniforms.push(vispoly::blur_uniforms(d, hw, main_height, f.pixel_scale()));
                let uniform = (f.vis_uniforms.len() - 1) as u32;
                let [x, y, w, h] = d.screen;
                f.push_vision(vispoly::Op::Blur { uniform, target: back.kind(), viewport: [x as f32, y as f32, w as f32, h as f32] }, &self.state);
            }
            DrawCmd::Surface(d) => {
                // The original pushes and pops the GL attributes around the
                // draw.
                let saved = self.state.clone();
                self.state.depth_test = true;
                self.state.depth_func = d.depth_func;
                self.state.depth_mask = false;
                self.state.blend = true;
                self.state.blend_func = d.blend_func;
                self.state.alpha_test = false;
                let u = &d.uniforms;
                let flip = if f.target == PassTarget::Main { f.viewport.1 as f32 } else { 0.0 };
                let mut g = Globals::zeroed();
                g.mvp = f.mvp_for_target();
                g.alpha_func = 8;
                g.clip_z = 0.5;
                g.surface = [[u.time, u.reflection_param, flip, f.pixel_scale()], u.offset, u.viewport, u.params[0], u.params[1]];
                let gi = f.push_globals(g);
                let key = self.key(f, Program::Surface(d.program));
                let tex = d.ground.as_ref().and_then(|t| t.id);
                let refl = |i: usize| d.reflection[i].as_ref().and_then(|t| t.id);
                f.tex3 = refl(1);
                for q in &d.quads {
                    let v: [Vertex; 4] = std::array::from_fn(|i| {
                        let s = &q[i];
                        Vertex { pos: s.pos, uv: [s.attr[0], s.attr[1]], color: s.color, uv1: [s.attr[2], s.attr[3]], uv2: [0.0; 2], depth: [s.depth, 0.0] }
                    });
                    // IsoWater.renderSome splits on the 0-2 diagonal when
                    // corners 0 and 2 have the same depth; IsoPuddles always.
                    let split02 = !d.program.is_water() || q[0].attr[0] == q[2].attr[0];
                    f.push_split(key, tex, Tex2::Surface(refl(0)), &self.state, gi, v, split02);
                }
                f.tex3 = None;
                self.state = saved;
            }
            DrawCmd::Particles(d) => {
                // RenderParticles pushes and pops the GL attributes around
                // the two draws; this port leaves the depth test off.
                let saved = self.state.clone();
                let saved_viewport = f.viewport;
                self.state.depth_test = false;
                self.state.blend = true;
                self.state.blend_func = [d.blend_func[0], d.blend_func[1], d.blend_func[0], d.blend_func[1]];
                self.state.alpha_test = false;
                f.viewport = d.viewport;
                let mut mvp = d.mvp;
                if f.target != PassTarget::Main {
                    for col in &mut mvp {
                        col[1] = -col[1];
                    }
                }
                let mut g = Globals::zeroed();
                g.mvp = mvp;
                g.alpha_func = 8;
                g.clip_z = 0.5;
                let col = |c: usize| [d.param[c][0], d.param[c][1], d.param[c][2], 0.0];
                g.surface = [[d.time, 0.0, 0.0, 0.0], col(0), col(1), col(2), [0.0; 4]];
                let gi = f.push_globals(g);
                let key = self.key(f, Program::Particles(d.program));
                let tex = d.texture.as_ref().and_then(|t| t.id);
                // The strip (-1,-1), (1,-1), (-1,1), (1,1) as a quad split
                // on its 1-3 diagonal.
                let corners = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];
                for p in &d.particles {
                    let v: [Vertex; 4] = std::array::from_fn(|i| Vertex { pos: corners[i], uv: [p[0], p[1]], color: 0xFFFF_FFFF, uv1: [p[2], p[3]], uv2: [0.0; 2], depth: [0.0; 2] });
                    f.push_split(key, tex, Tex2::None, &self.state, gi, v, false);
                }
                f.viewport = saved_viewport;
                self.state = saved;
            }
            DrawCmd::SkyBox(d) => {
                let id = pz_render::SKYBOX_TEXTURE_IDS[d.target.min(1)];
                self.ensure_sky_target(id);
                let u = &d.uniforms;
                let v3 = |v: [f32; 3]| [v[0], v[1], v[2], 0.0];
                f.sky.push(SkyUniforms {
                    a: [u.time, u.cloud_count, u.cloud_size, u.fog],
                    sun_light: v3(u.sun_light),
                    sun_colour: v3(u.sun_colour),
                    sky_h: v3(u.sky_h_colour),
                    sky_l: v3(u.sky_l_colour),
                    b: [u.cloud_light, u.stars, if d.hires { 1.0 } else { 0.0 }, 0.0],
                    wind: v3(u.wind),
                });
                let at = f.batches.len();
                f.passes.push(PassDesc { target: PassTarget::Sky(id, f.sky.len() - 1), clear: true, mips: Vec::new(), scene: None, wipe: Wipe::default(), batches: at..at });
            }
            DrawCmd::VehicleModel(d) => {
                if !self.vehicles.meshes.contains_key(&d.base.mesh.id) {
                    let m = vehicle::upload(&self.device, &self.queue, &d.base.mesh);
                    self.vehicles.meshes.insert(d.base.mesh.id, m);
                }
                let flip = f.target != PassTarget::Main;
                f.vehicle_uniforms.push(vehicle::VehicleUniforms::new(d, flip));
                let u = (f.vehicle_uniforms.len() - 1) as u32;
                let mark = f.mark(&d.base.mvp, Some(temporal::VEHICLE));
                let key = vehicle::VehicleKey {
                    kind: vehicle::layout_kind(d.base.mesh.kind),
                    shader: d.shader,
                    reflect: !d.noreflect,
                    invert_x: d.invert_x,
                    target: f.target.kind(),
                    mark: mark.is_some(),
                };
                let ids = std::array::from_fn(|i| d.textures[i].as_ref().and_then(|t| t.id).unwrap_or(NO_TEXTURE));
                f.push_vehicle(key, d.base.mesh.id, u, ids, &self.state);
                f.batches.last_mut().expect("batch").mark = mark;
            }
            DrawCmd::OutlineBegin { width, height, clear } => {
                let sampler = self.sampler((false, false, false, true));
                self.outlines.ensure_targets(&self.device, &self.texture_layout, &sampler, *width, *height);
                // TextureFBO.startDrawing remembers the bound buffer.
                if !matches!(f.target, PassTarget::Outline(_)) {
                    f.outline_return = f.target;
                }
                f.target = PassTarget::Outline(outline::MASK);
                let at = f.batches.len();
                f.passes.push(PassDesc { target: f.target, clear: *clear, mips: Vec::new(), scene: None, wipe: Wipe::default(), batches: at..at });
            }
            DrawCmd::OutlineEnd => f.target = f.outline_return,
            DrawCmd::OutlineModel { draw, color } => {
                if f.target != PassTarget::Outline(outline::MASK) {
                    return;
                }
                if !self.models.meshes.contains_key(&draw.mesh.id) {
                    let m = model::upload(&self.device, &self.queue, &draw.mesh);
                    self.models.meshes.insert(draw.mesh.id, m);
                }
                let uniform = f.model_blocks.push(draw, true);
                f.model_blocks.uniforms[uniform.uniform as usize].tint = [color[0], color[1], color[2], 1.0];
                let cull = match draw.pass {
                    pz_render::model::ModelPass::Character { cull } | pz_render::model::ModelPass::AnimatedModel { cull } | pz_render::model::ModelPass::Item { cull } => cull,
                    // The mask pipeline culls GL_FRONT only.
                    pz_render::model::ModelPass::AnimatedModelCullBack => false,
                };
                let op = outline::Op::Solid { kind: draw.mesh.kind, cull, mesh: draw.mesh.id, uniform, texture: draw.texture.as_ref().and_then(|t| t.id) };
                f.push_outline(op, &self.state);
            }
            DrawCmd::OutlineSprite { texture, atlas, pos, uv, color } => {
                if f.target != PassTarget::Outline(outline::MASK) {
                    return;
                }
                let source = match (atlas, texture.as_ref().and_then(|t| t.id)) {
                    (Some(a), _) if self.chunks.contains_key(a) => outline::SpriteSource::Atlas(*a),
                    (None, Some(id)) => outline::SpriteSource::Texture(id),
                    _ => return,
                };
                let g = f.globals(&self.state, f.mvp_for_target(), 0.5);
                let c = pz_render::color_to_abgr(color[0], color[1], color[2], color[3]);
                let v: [Vertex; 4] = std::array::from_fn(|i| Vertex { pos: pos[i], uv: uv[i], color: c, uv1: [0.0; 2], uv2: [0.0; 2], depth: [0.0; 2] });
                f.push_outline_quad(outline::Op::Sprite { texture: source, globals: g }, &self.state, v);
            }
            DrawCmd::OutlineThicken { color, radius, resolution } => {
                if self.outlines.targets.is_none() {
                    return;
                }
                f.outline_uniforms.push(outline::PassUniforms { color: *color, params: [resolution[0], resolution[1], *radius, 0.0] });
                let uniform = (f.outline_uniforms.len() - 1) as u32;
                let back = f.target;
                for (i, vertical) in [(outline::THICK_H, false), (outline::THICK_V, true)] {
                    f.target = PassTarget::Outline(i);
                    let at = f.batches.len();
                    f.passes.push(PassDesc { target: f.target, clear: true, mips: Vec::new(), scene: None, wipe: Wipe::default(), batches: at..at });
                    f.push_outline(outline::Op::Thicken { vertical, uniform }, &self.state);
                }
                f.target = back;
            }
            DrawCmd::OutlineBlit => {
                if self.outlines.targets.is_none() || matches!(f.target, PassTarget::Outline(_)) {
                    return;
                }
                let uniform = f.outline_uniforms.len() as u32;
                f.outline_uniforms.push(outline::PassUniforms { color: [0.0; 4], params: [0.0, 0.0, 0.0, f.pixel_scale()] });
                f.push_outline(outline::Op::Blit { target: f.target.kind(), uniform }, &self.state);
            }
            DrawCmd::ProjectedQuad { texture, pos, uv, color, nearest } => {
                let Some(id) = texture.id else { return };
                // The corners are already in normalised device coordinates.
                let g = {
                    let m = f.mvp;
                    f.mvp = IDENTITY;
                    let mm = f.mvp_for_target();
                    f.mvp = m;
                    f.globals(&self.state, mm, 0.5)
                };
                let v: [Vertex; 4] = std::array::from_fn(|i| Vertex { pos: [pos[i][0], pos[i][1]], uv: uv[i], color: *color, uv1: [0.0; 2], uv2: [0.0; 2], depth: [pos[i][2], 0.0] });
                let key = self.key(f, Program::Projected);
                f.push(key, Some(id), if *nearest { Tex2::Nearest } else { Tex2::None }, &self.state, g, v);
            }
            DrawCmd::ProjectedDepthQuad { texture, pos, uv, color } => {
                let Some(id) = texture.id else { return };
                let g = {
                    let m = f.mvp;
                    f.mvp = IDENTITY;
                    let mm = f.mvp_for_target();
                    f.mvp = m;
                    f.globals(&self.state, mm, 0.5)
                };
                let v: [Vertex; 4] = std::array::from_fn(|i| Vertex { pos: [pos[i][0], pos[i][1]], uv: uv[i], color: *color, uv1: [0.0; 2], uv2: [0.0; 2], depth: [pos[i][2], 0.0] });
                let key = self.key(f, Program::ProjectedDepth);
                f.push(key, Some(id), Tex2::None, &self.state, g, v);
            }
            DrawCmd::Mover(id) => {
                f.mover = f.plan.and(*id).map(|id| {
                    f.movers.push(temporal::Mover::new(id));
                    f.movers.len() - 1
                });
            }
            DrawCmd::WorldCamera { offset, zoom } => {
                // Two cameras (split screen) have no one motion to follow.
                let view = WorldView { offset: *offset, zoom: *zoom };
                f.world_view = if f.world_end.is_none() { Some(view) } else { None };
            }
            DrawCmd::ScreenPass { x, y, w, h, tex, params } => {
                let Some(o) = self.offscreen.as_ref() else { return };
                let mut size = (o.width as f32, o.height as f32);
                let mut sampling = o.sampling();
                let mut from = Tex2::Offscreen;
                if let Some(p) = f.plan {
                    let at = f.batches.len();
                    f.passes.push(PassDesc { target: PassTarget::Upscale, clear: false, mips: Vec::new(), scene: None, wipe: Wipe::default(), batches: at..at });
                    size = (p.screen[0] as f32, p.screen[1] as f32);
                    sampling = ([size.0, size.1], 0.0);
                    from = Tex2::Upscaled;
                }
                let (tw, th) = size;
                // Texture.rendershader2: v runs bottom-up in the buffer.
                let (u0, u1) = (tex[0] / tw, (tex[0] + tex[2]) / tw);
                let (v_top, v_bottom) = ((tex[1] + tex[3]) / th, tex[1] / th);
                let mut g = Globals::zeroed();
                g.mvp = f.mvp_for_target();
                g.alpha_func = 8;
                g.clip_z = 0.5;
                // WeatherShader.startRenderThread's uniforms; a zero
                // offscreen size stands for the viewport.
                let mut p = *params;
                if p.offscreen_width <= 0.0 || p.offscreen_height <= 0.0 {
                    (p.offscreen_width, p.offscreen_height) = (f.viewport.0 as f32, f.viewport.1 as f32);
                }
                let (texture_size, enlarged) = sampling;
                let u = p.uniforms(texture_size);
                // gl_FragCoord counts rows up from the bottom of the window;
                // texture targets are already stored bottom row first.
                g.extra = if f.target == PassTarget::Main { self.height as f32 } else { 0.0 };
                g.screen = [[u.desaturation_val, u.timer, u.bgl_rendered_texture_width, u.bgl_rendered_texture_height], [u.texture_size[0], u.texture_size[1], u.timer_wrap, u.night_value]];
                g.surface = [u.search_mode, u.screen_info, u.param_info, u.var_info, [u.night_vision_goggles, u.drunk_factor, u.blur_factor, u.zoom]];
                g.screen_ext = [[u.light[0], u.light[1], u.light[2], u.light_intensity], [u.exterior, enlarged, 0.0, 0.0]];
                let gi = f.push_globals(g);
                let corner = |px: f32, py: f32, u: f32, v: f32| Vertex { pos: [px, py], uv: [u, v], color: 0xFFFF_FFFF, uv1: [0.0; 2], uv2: [0.0; 2], depth: [0.0; 2] };
                let v = [corner(*x, *y, u0, v_top), corner(x + w, *y, u1, v_top), corner(x + w, y + h, u1, v_bottom), corner(*x, y + h, u0, v_bottom)];
                let key = PipeKey { blend: None, ..self.key(f, Program::Screen) };
                f.push(key, None, from, &self.state, gi, v);
                if f.target == PassTarget::Main {
                    f.world_end = Some(f.batches.len());
                }
            }
            DrawCmd::ProjectedQuadF32 { texture, pos, uv, color, nearest } => {
                let Some(id) = texture.id else { return };
                let g = {
                    let m = f.mvp;
                    f.mvp = IDENTITY;
                    let mm = f.mvp_for_target();
                    f.mvp = m;
                    f.globals(&self.state, mm, 0.5)
                };
                // The float colour rides in uv1/uv2, which the
                // `ProjectedF32` vertex layout reads as one vec4.
                let v: [Vertex; 4] = std::array::from_fn(|i| Vertex { pos: [pos[i][0], pos[i][1]], uv: uv[i], color: 0, uv1: [color[0], color[1]], uv2: [color[2], color[3]], depth: [pos[i][2], 0.0] });
                let key = self.key(f, Program::ProjectedF32);
                f.push(key, Some(id), if *nearest { Tex2::Nearest } else { Tex2::None }, &self.state, g, v);
            }
            DrawCmd::Scene3DBegin { view_proj, clear } => {
                let mut m = *view_proj;
                if f.target != PassTarget::Main {
                    for col in &mut m {
                        col[1] = -col[1];
                    }
                }
                f.w3d_uniforms.push(m);
                f.scene3d = Some((f.w3d_uniforms.len() - 1) as u32);
                let at = f.batches.len();
                f.passes.push(PassDesc { target: f.target, clear: false, mips: Vec::new(), scene: Some(*clear), wipe: Wipe::default(), batches: at..at });
            }
            DrawCmd::Scene3DEnd => f.scene3d = None,
            DrawCmd::Quad3D { texture, pos, uv, color, translucent } => {
                let Some(u) = f.scene3d else { return };
                let v: [world3d::World3dVertex; 4] = std::array::from_fn(|i| world3d::World3dVertex { pos: pos[i], uv: uv[i], color: color[i] });
                f.push_quad3d(u, texture.id, *translucent, v, &self.state);
            }
            DrawCmd::VboRun(run) => self.record_vbo_run(f, run),
            DrawCmd::PushAttrib => self.state_stack.push(self.state.clone()),
            DrawCmd::PopAttrib => {
                if let Some(s) = self.state_stack.pop() {
                    self.state = s;
                }
            }
            other => self.state.apply(other),
        }
    }

    /// `VBORenderer.flush` for one run: the run's own model-view-projection
    /// (vertices projected here; `vs_world` takes the window depth), its
    /// depth test (`GL_LEQUAL`, the state's depth mask), the current blend
    /// state, target and viewport. Quad strips draw as the triangles of
    /// [`pz_render::vbo::VboRun::triangles`], lines one pixel wide.
    fn record_vbo_run(&mut self, f: &mut FrameBuilder, run: &pz_render::vbo::VboRun) {
        use pz_render::vbo::VboMode;
        if run.vertices.is_empty() {
            return;
        }
        let g = {
            let m = f.mvp;
            f.mvp = IDENTITY;
            let mm = f.mvp_for_target();
            f.mvp = m;
            f.globals(&self.state, mm, 0.5)
        };
        let clip = run.clip_positions();
        let verts: Vec<Vertex> = clip
            .iter()
            .zip(&run.vertices)
            .map(|(c, v)| {
                let w = c[3];
                let col = v.color;
                Vertex { pos: [c[0] / w, c[1] / w], uv: [0.0; 2], color: 0, uv1: [col[0], col[1]], uv2: [col[2], col[3]], depth: [(c[2] / w + 1.0) / 2.0, 0.0] }
            })
            .collect();
        let program = match run.mode {
            VboMode::Lines => Program::VboLines,
            VboMode::QuadStrip => Program::VboTriangles,
        };
        let mut st = self.state.clone();
        st.alpha_test = false;
        st.depth_test = run.depth_test;
        let key = PipeKey { program, target: f.target.kind(), ..st.pipe_key() };
        let indices: Vec<u32> = match run.mode {
            VboMode::Lines => (0..(verts.len() / 2 * 2) as u32).collect(),
            VboMode::QuadStrip => run.triangles().into_iter().flatten().map(|i| i as u32).collect(),
        };
        if indices.is_empty() {
            return;
        }
        f.push_indexed(key, None, Tex2::None, &st, g, &verts, &indices);
    }

    fn key(&self, f: &FrameBuilder, program: Program) -> PipeKey {
        PipeKey { program, target: f.target.kind(), ..self.state.pipe_key() }
    }

    /// `glGenerateMipmap` for chunk texture `id`: each level the box filter
    /// of the one above.
    fn generate_mips(&self, enc: &mut wgpu::CommandEncoder, id: u64) {
        let Some(c) = self.chunks.get(&id) else { return };
        let _ = &c.color_texture;
        for l in 1..c.levels.len() {
            let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &self.mip_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&c.levels[l - 1]) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.mip_sampler) },
                ],
            });
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("mipmap"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &c.levels[l],
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.mip_pipeline);
            pass.set_bind_group(0, &bg, &[]);
            // The rest is as empty as it is cleared to.
            let size = [c.width, c.height].map(|n| (n >> l).max(1));
            for part in c.drawn.parts() {
                let edges = |[from, to]: [f32; 2], n: u32| ((from * n as f32) as u32, ((to * n as f32).ceil() as u32).min(n));
                let ((x0, x1), (y0, y1)) = (edges(part.u, size[0]), edges(part.v, size[1]));
                if x1 > x0 && y1 > y0 {
                    pass.set_scissor_rect(x0, y0, x1 - x0, y1 - y0);
                    pass.draw(0..3, 0..1);
                }
            }
        }
    }

    /// `SkyBox`'s `TextureFBO`: a 512x512 colour texture, registered under
    /// its reserved id so surface draws sample it (`GL_LINEAR` both ways).
    fn ensure_sky_target(&mut self, id: u32) {
        if self.sky_targets.contains_key(&id) {
            return;
        }
        let n = pz_render::SKYBOX_TEXTURE_SIZE;
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("SkyBox.textureFbo"),
            size: wgpu::Extent3d { width: n, height: n, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: state::OFFSCREEN_COLOR_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let sampler = self.sampler((false, false, false, true));
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.texture_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&sampler) },
            ],
        });
        self.textures.insert(id, bg);
        self.views.insert(id, view.clone());
        self.filters.insert(id, (false, false, false, true));
        self.unbind_texture(id);
        self.sky_targets.insert(id, view);
    }

    /// `ModelManager.RenderSkyBox`: clear, then the sky over the whole
    /// texture.
    fn sky_pass(&self, enc: &mut wgpu::CommandEncoder, id: u32, u: &SkyUniforms) {
        let Some(view) = self.sky_targets.get(&id) else { return };
        let buf = self.buffer(bytemuck::bytes_of(u), wgpu::BufferUsages::UNIFORM);
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.sky_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: buf.as_entire_binding() }],
        });
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("skybox"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.sky_pipeline);
        pass.set_bind_group(0, &bg, &[]);
        pass.draw(0..3, 0..1);
    }

    /// `MultiTextureFBO2.create`: the offscreen buffer, with a
    /// `GL_DEPTH24_STENCIL8` renderbuffer.
    fn ensure_offscreen(&mut self, width: u32, height: u32, plan: Option<temporal::Plan>) {
        let scaled = |side: u32| ((side as f32 * self.world_scale).round() as u32).max(1);
        let (pixels, scale) = match plan {
            Some(p) => ((p.render[0], p.render[1]), p.scale()),
            None => {
                let pixels = (scaled(width), scaled(height));
                (pixels, [pixels.0 as f32 / width as f32, pixels.1 as f32 / height as f32])
            }
        };
        if self.offscreen.as_ref().is_some_and(|o| (o.width, o.height, o.pixels, o.scale) == (width, height, pixels, scale)) {
            return;
        }
        let tex = |device: &wgpu::Device, format, usage, label| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: pixels.0, height: pixels.1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        let usage = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING;
        let Some((color, depth_stencil)) = self.allocate(&format!("offscreen buffer {}x{}", pixels.0, pixels.1), |d| {
            (tex(d, state::OFFSCREEN_COLOR_FORMAT, usage, "offscreen"), tex(d, state::DEPTH_STENCIL_FORMAT, usage, "offscreen depth"))
        }) else {
            self.offscreen = None;
            return;
        };
        let color = color.create_view(&Default::default());
        let depth_stencil = depth_stencil.create_view(&Default::default());
        let sampler = self.sampler((true, true, false, true));
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.texture_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&color) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&sampler) },
            ],
        });
        self.offscreen = Some(OffscreenTarget { width, height, pixels, scale, color, depth_stencil, bind });
    }

    /// `WeatherFxMask.checkFbos`: weather texture `i` (`new Texture(w, h,
    /// 16)` in a `TextureFBO`), sampled linearly by its reserved id.
    fn ensure_weather(&mut self, i: usize, width: u32, height: u32) {
        let (width, height) = (width.max(1), height.max(1));
        if self.weather[i].as_ref().is_some_and(|o| o.width == width && o.height == height) {
            return;
        }
        let tex = |format, usage, label| {
            self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        let usage = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING;
        let color = tex(state::OFFSCREEN_COLOR_FORMAT, usage, "weather fx").create_view(&Default::default());
        let depth_stencil = tex(state::DEPTH_STENCIL_FORMAT, wgpu::TextureUsages::RENDER_ATTACHMENT, "weather fx depth").create_view(&Default::default());
        let sampler = self.sampler((false, false, false, true));
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.texture_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&color) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&sampler) },
            ],
        });
        let id = pz_render::WEATHER_FX_TEXTURE_IDS[i];
        self.textures.insert(id, bind.clone());
        self.views.insert(id, color.clone());
        self.filters.insert(id, (false, false, false, true));
        self.nearest.remove(&id);
        self.unbind_texture(id);
        self.weather[i] = Some(OffscreenTarget { width, height, pixels: (width, height), scale: [1.0; 2], color, depth_stencil, bind });
    }

    /// `FBORenderChunk.init`: colour and 16-bit depth textures of the
    /// given size.
    fn ensure_chunk(&mut self, id: u64, width: u32, height: u32) {
        if self.chunks.get(&id).is_some_and(|c| c.width == width && c.height == height) {
            return;
        }
        let mips = (32 - width.max(height).max(1).leading_zeros()).min(CHUNK_LEVELS);
        let tex = |device: &wgpu::Device, format, label, mips| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                mip_level_count: mips,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
        };
        // A target that cannot be allocated is left out (an old one of
        // another size freed): its passes and composites are skipped.
        let Some((color_texture, depth_texture)) = self.allocate(&format!("chunk texture {id} {width}x{height}"), |d| {
            (tex(d, state::CHUNK_COLOR_FORMAT, "FBORenderChunk.tex", mips), tex(d, state::CHUNK_DEPTH_FORMAT, "FBORenderChunk.depth", 1))
        }) else {
            self.chunks.remove(&id);
            return;
        };
        let levels: Vec<wgpu::TextureView> = (0..mips)
            .map(|l| color_texture.create_view(&wgpu::TextureViewDescriptor { base_mip_level: l, mip_level_count: Some(1), ..Default::default() }))
            .collect();
        let color = levels[0].clone();
        let all = color_texture.create_view(&Default::default());
        let depth = depth_texture.create_view(&Default::default());
        // Minification GL_LINEAR_MIPMAP_LINEAR over the generated levels,
        // magnification GL_NEAREST or GL_LINEAR.
        let composite = [(&color, true), (&color, false), (&all, true), (&all, false)].map(|(view, mag_nearest)| {
            let sampler = self.sampler((false, mag_nearest, true, true));
            self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &self.texture_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(view) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&sampler) },
                ],
            })
        });
        let depth_bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.chunk_depth_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&depth) }],
        });
        self.chunks.insert(id, ChunkTarget { width, height, color_texture, levels, color, depth, composite, depth_bind, drawn: Drawn::nothing(width, height), stale: false });
    }

    fn buffer(&self, data: &[u8], usage: wgpu::BufferUsages) -> wgpu::Buffer {
        let size = (data.len() as u64).div_ceil(4) * 4;
        let buf = self.device.create_buffer(&wgpu::BufferDescriptor { label: None, size, usage: usage | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let mut padded = data.to_vec();
        padded.resize(size as usize, 0);
        self.queue.write_buffer(&buf, 0, &padded);
        buf
    }

    /// Uploads one of the frame's buffers, into the last frame's when it is
    /// large enough: a frame draws thousands of quads, and new buffers for
    /// each cost more than writing them.
    fn frame_buffer(&mut self, slot: FrameBuffer, data: &[u8], usage: wgpu::BufferUsages) -> wgpu::Buffer {
        let slot = &mut self.frame_buffers[slot as usize];
        let size = data.len() as u64;
        debug_assert!(size.is_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT));
        let buf = match slot.take().filter(|b| b.size() >= size) {
            Some(b) => b,
            None => self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("frame"),
                size: size.next_power_of_two(),
                usage: usage | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
        };
        self.queue.write_buffer(&buf, 0, data);
        slot.insert(buf).clone()
    }

    /// What reads `buffers`, the last ones of `slot`: made again only when
    /// they are others.
    fn frame_bind(&mut self, slot: FrameBuffer, buffers: [&wgpu::Buffer; 2], make: impl FnOnce(&Self) -> wgpu::BindGroup) -> wgpu::BindGroup {
        match &self.frame_binds[slot as usize] {
            Some((of, bind)) if [&of[0], &of[1]] == buffers => bind.clone(),
            _ => {
                let bind = make(self);
                self.frame_binds[slot as usize] = Some((buffers.map(Clone::clone), bind.clone()));
                bind
            }
        }
    }

    /// [`Self::frame_bind`] for one that reads blocks of `size` bytes.
    fn frame_block(&mut self, slot: FrameBuffer, label: &str, buffer: &wgpu::Buffer, size: u64, layout: impl FnOnce(&Self) -> &wgpu::BindGroupLayout) -> wgpu::BindGroup {
        self.frame_bind(slot, [buffer, buffer], |gpu| {
            gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some(label),
                layout: layout(gpu),
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer, offset: 0, size: wgpu::BufferSize::new(size) }),
                }],
            })
        })
    }

    fn ensure_pipeline(&mut self, key: PipeKey) {
        if !self.pipelines.contains_key(&key) {
            let p = state::create_pipeline(&self.device, &self.programs, self.format, key, self.mip_bias);
            self.pipelines.insert(key, p);
            self.warm.saw(Key::Sprite(key));
        }
    }

    /// Keeps in `file` which pipelines the game uses, and builds in a thread
    /// those of the other times, so that the first person or the first fire
    /// does not stop the game while its own is built.
    pub fn remember_pipelines(&mut self, file: std::path::PathBuf) {
        self.warm = warm::Warm::open(file);
        // How sharp the enlarged world is, and with it its pipelines, is
        // known before there is a world.
        if let Some(mut t) = self.temporal.take() {
            match t.begin(&self.device.clone(), &self.queue.clone(), [self.width, self.height], |view| self.bind_upscaled(view)) {
                Ok(plan) => {
                    self.temporal = Some(t);
                    self.sharpen(sharpness(&plan));
                }
                Err(e) => self.stop_dlss(e),
            }
        }
        self.warm_up();
    }

    fn stop_dlss(&mut self, why: String) {
        eprintln!("DLSS stopped: {why}");
        self.no_dlss = Some(why);
        self.sharpen(0.0);
    }

    /// Builds in a thread the pipelines known and not there.
    fn warm_up(&mut self) {
        self.take_warmed();
        let mut keys = Vec::new();
        for &key in self.warm.seen() {
            // People and cars mark their pixels for the images to come.
            if self.temporal.is_some() && key.target() == TargetKind::Offscreen { keys.push(key.marked()); }
            keys.push(key);
        }
        let mut known = rustc_hash::FxHashSet::default();
        keys.retain(|key| known.insert(*key) && !self.has_pipeline(key));
        self.build_apart(keys);
    }

    fn has_pipeline(&self, key: &Key) -> bool {
        match key {
            Key::Sprite(k) => self.pipelines.contains_key(k),
            Key::Model(k) => self.models.pipelines.contains_key(k),
            Key::Vehicle(k) => self.vehicles.pipelines.contains_key(k),
            Key::Crowd(k) => self.crowd.as_ref().is_none_or(|c| c.pipelines.contains_key(k)),
        }
    }

    fn build_apart(&mut self, keys: Vec<Key>) {
        let (device, format, bias) = (self.device.clone(), self.format, self.mip_bias);
        let (programs, model, crowd) = (self.programs.clone(), self.models.builder(), self.crowd.as_ref().map(|c| c.builder()));
        let (mut modules, layout) = (self.vehicles.modules.clone(), self.vehicles.layout.clone());
        let build = move |key| match key {
            Key::Sprite(k) => Some(state::create_pipeline(&device, &programs, format, k, bias)),
            Key::Model(k) => Some(model(&device, format, k, bias)),
            Key::Vehicle(k) => Some(vehicle::build(&device, &mut modules, &layout, format, k, bias)),
            Key::Crowd(k) => crowd.as_ref().map(|c| c(&device, format, k, bias)),
        };
        self.warm.start(&self.device, keys, Box::new(build));
    }

    /// This frame goes without these, which a thread builds before any other.
    fn hurry(&mut self, late: Vec<Key>) {
        let mut rest = Vec::new();
        for key in late {
            self.warm.saw(key);
            if !rest.contains(&key) && !self.warm.hurry(key) { rest.push(key); }
        }
        if !rest.is_empty() {
            self.take_warmed();
            self.build_apart(rest);
        }
    }

    /// Puts in their place the pipelines the thread has finished.
    fn take_warmed(&mut self) {
        for (key, p) in self.warm.arrived() {
            match key {
                Key::Sprite(k) => drop(self.pipelines.entry(k).or_insert(p)),
                Key::Model(k) => drop(self.models.pipelines.entry(k).or_insert(p)),
                Key::Vehicle(k) => drop(self.vehicles.pipelines.entry(k).or_insert(p)),
                Key::Crowd(k) => {
                    if let Some(c) = &mut self.crowd {
                        c.pipelines.entry(k).or_insert(p);
                    }
                }
            }
        }
    }

    /// `TextureID.generateHwId` + `assignFilteringFlags`: uploads the image
    /// (every mip level for `MIPMAPS` textures) and picks the sampler.
    fn ensure_texture(&mut self, id: u32, textures: &mut TextureManager) {
        if pz_render::SKYBOX_TEXTURE_IDS.contains(&id) {
            self.ensure_sky_target(id);
            return;
        }
        let Some(d) = textures.data(id) else { return };
        let one = d.width == 1 && d.height == 1;
        let filter = (d.min_nearest() || one, d.mag_nearest() || one, d.mipmaps() && !one, d.clamp_to_edge());
        if self.textures.contains_key(&id) {
            // A respecified image (`glTexImage2D` on a live texture, e.g. a
            // video frame) replaces the upload.
            if self.versions.get(&id) == Some(&d.version) || (d.ready && !d.has_upload()) {
                return;
            }
            // glTexImage2D can keep the existing allocation and sampler
            // bindings when a movie supplies its next frame at the same size.
            if d.ready && !d.mipmaps() && self.filters.get(&id) == Some(&filter) {
                if let (Some(view), Some(image)) = (self.views.get(&id), &d.image) {
                    let texture = view.texture();
                    let level = &image.data;
                    if texture.width() == level.width as u32 && texture.height() == level.height as u32
                        && texture.mip_level_count() == 1 && texture.format() == wgpu::TextureFormat::Rgba8Unorm
                        && texture.usage().contains(wgpu::TextureUsages::COPY_DST)
                    {
                        self.upload_level(texture, 0, texture.width(), texture.height(), &level.pixels);
                        self.versions.insert(id, d.version);
                        textures.data_mut(id).unwrap().image = None;
                        return;
                    }
                }
            }
            self.forget_texture(id);
        }
        if !d.ready {
            return;
        }
        let version = d.version;
        let Some(image) = textures.data_mut(id).and_then(TextureData::take_upload) else { return };
        let (bind_group, view) = self.create_texture(&image, filter);
        self.textures.insert(id, bind_group);
        self.versions.insert(id, version);
        self.filters.insert(id, filter);
        self.views.insert(id, view);
        self.unbind_texture(id);
    }

    /// Whether the card reads compressed textures
    /// ([`TextureManager::card_compression`]).
    pub fn has_compression(&self) -> bool {
        self.device.features().contains(wgpu::Features::TEXTURE_COMPRESSION_BC)
    }

    /// Lets go of the card's copy of texture `id`.
    fn forget_texture(&mut self, id: u32) {
        self.textures.remove(&id);
        self.views.remove(&id);
        if let Some(c) = &mut self.crowd {
            c.drop_texture(id);
        }
        self.versions.remove(&id);
        self.filters.remove(&id);
        self.nearest.remove(&id);
        self.unbind_texture(id);
    }

    /// What was bound with texture `id` is made again: it has another
    /// image, or has none any more, or one that had not arrived yet.
    fn unbind_texture(&mut self, id: u32) {
        self.sampled.retain(|(texture, _), _| *texture != id);
        self.vehicles.bind_groups.retain(|ids, _| !ids.contains(&id));
    }

    /// The vehicle shaders' texture bind group for texture ids `ids`
    /// (missing textures sample transparent black, like an empty unit).
    fn ensure_vehicle_textures(&mut self, ids: [u32; 10]) {
        if self.vehicles.bind_groups.contains_key(&ids) {
            return;
        }
        if !self.views.contains_key(&NO_TEXTURE) {
            let (_, view) = self.create_texture(&one_pixel([0; 4]), (true, true, false, false));
            self.views.insert(NO_TEXTURE, view);
        }
        let mut views = Vec::new();
        let mut samplers = Vec::new();
        for id in ids {
            let (view, filter) = match (self.views.get(&id), self.filters.get(&id)) {
                (Some(v), Some(f)) => (v.clone(), *f),
                _ => (self.views[&NO_TEXTURE].clone(), (true, true, false, false)),
            };
            views.push(view);
            samplers.push(self.sampler(filter));
        }
        let mut entries = Vec::new();
        for (i, v) in views.iter().enumerate() {
            entries.push(wgpu::BindGroupEntry { binding: i as u32, resource: wgpu::BindingResource::TextureView(v) });
        }
        for (i, s) in samplers.iter().enumerate() {
            entries.push(wgpu::BindGroupEntry { binding: 10 + i as u32, resource: wgpu::BindingResource::Sampler(s) });
        }
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("vehicle textures"), layout: &self.vehicles.texture_layout, entries: &entries });
        self.vehicles.bind_groups.insert(ids, bg);
    }

    fn sampler(&mut self, filter: Filter) -> wgpu::Sampler {
        let device = &self.device;
        self.samplers
            .entry(filter)
            .or_insert_with(|| {
                let (min_nearest, mag_nearest, mips, clamp) = filter;
                let wrap = if clamp { wgpu::AddressMode::ClampToEdge } else { wgpu::AddressMode::Repeat };
                let f = |nearest: bool| if nearest { wgpu::FilterMode::Nearest } else { wgpu::FilterMode::Linear };
                device.create_sampler(&wgpu::SamplerDescriptor {
                    address_mode_u: wrap,
                    address_mode_v: wrap,
                    mag_filter: f(mag_nearest),
                    // GL_LINEAR_MIPMAP_LINEAR for mip-mapped textures.
                    min_filter: if mips { wgpu::FilterMode::Linear } else { f(min_nearest) },
                    mipmap_filter: if mips { wgpu::MipmapFilterMode::Linear } else { wgpu::MipmapFilterMode::Nearest },
                    lod_max_clamp: if mips { 32.0 } else { 0.0 },
                    ..Default::default()
                })
            })
            .clone()
    }

    /// The bind group sampling texture `id` with `GL_NEAREST` both ways.
    fn ensure_nearest(&mut self, id: u32) {
        if self.nearest.contains_key(&id) {
            return;
        }
        let Some(view) = self.views.get(&id).cloned() else { return };
        let sampler = self.sampler((true, true, false, false));
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.texture_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&sampler) },
            ],
        });
        self.nearest.insert(id, bg);
    }

    fn ensure_sampled(&mut self, id: u32, nearest: bool, repeat: bool) {
        let Some(uploaded) = self.filters.get(&id).copied() else { return };
        let filter = sampled_filter(uploaded, nearest, repeat);
        if self.sampled.contains_key(&(id, filter)) {
            return;
        }
        let Some(view) = self.views.get(&id).cloned() else { return };
        let sampler = self.sampler(filter);
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("captured run sampler"),
            layout: &self.texture_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&sampler) },
            ],
        });
        self.sampled.insert((id, filter), bg);
    }

    fn upload_level(&self, texture: &wgpu::Texture, level: u32, w: u32, h: u32, pixels: &[u8]) {
        // Compressed: whole blocks of 4 x 4, 16 bytes each.
        let (w, h, row, rows) = match texture.format() {
            wgpu::TextureFormat::Bc3RgbaUnorm => (w.next_multiple_of(4), h.next_multiple_of(4), w.div_ceil(4) * 16, h.div_ceil(4)),
            wgpu::TextureFormat::R8Unorm => (w, h, w, h),
            _ => (w, h, w * 4, h),
        };
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture, mip_level: level, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            pixels,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(rows) },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
    }

    /// A texture with its `levels`.
    fn whole_texture(&self, desc: &wgpu::TextureDescriptor<'_>, levels: &[Vec<u8>]) -> wgpu::Texture {
        let texture = self.device.create_texture(desc);
        let (mut w, mut h) = (desc.size.width, desc.size.height);
        for (level, px) in levels.iter().enumerate() {
            self.upload_level(&texture, level as u32, w, h, px);
            w = (w / 2).max(1);
            h = (h / 2).max(1);
        }
        texture
    }

    fn create_texture(&mut self, image: &Upload, filter: Filter) -> (wgpu::BindGroup, wgpu::TextureView) {
        let Upload { width, height, layout, ref levels } = *image;
        let desc = wgpu::TextureDescriptor {
            label: Some(match layout {
                Layout::Rgba => "loaded texture",
                Layout::Blocks => "compressed texture",
                Layout::Red => "depth map",
            }),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: levels.len() as u32,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: match layout {
                Layout::Rgba => wgpu::TextureFormat::Rgba8Unorm,
                Layout::Blocks => wgpu::TextureFormat::Bc3RgbaUnorm,
                Layout::Red => wgpu::TextureFormat::R8Unorm,
            },
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        };
        #[cfg(any(windows, target_os = "linux"))]
        let made = (layout == Layout::Blocks).then(|| old_gl::compressed(&self.device, &desc, levels)).flatten();
        #[cfg(not(any(windows, target_os = "linux")))]
        let made: Option<wgpu::Texture> = None;
        let texture = match made {
            Some(t) => t,
            None => self.whole_texture(&desc, levels),
        };
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let sampler = self.sampler(filter);
        let device = &self.device;
        let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.texture_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&sampler) },
            ],
        });
        (bg, view)
    }
}

/// How a target's texture holds what is drawn into it.
#[derive(Clone, Copy)]
struct Pixels {
    /// Its pixels for each one the frame counts.
    scale: [f32; 2],
    /// How many of them everything is moved by.
    shift: [f32; 2],
    size: (u32, u32),
}

impl Default for Pixels {
    fn default() -> Self {
        Pixels { scale: [1.0; 2], shift: [0.0; 2], size: (u32::MAX, u32::MAX) }
    }
}

impl Pixels {
    fn set_viewport(self, pass: &mut wgpu::RenderPass<'_>, x: f32, y: f32, w: f32, h: f32) {
        let ([sx, sy], [dx, dy]) = (self.scale, self.shift);
        pass.set_viewport(x * sx + dx, y * sy + dy, w * sx, h * sy, 0.0, 1.0);
    }
}

/// `glViewport` for a batch on a `tw` x `th` target. GL counts the origin
/// from the bottom row; texture targets are drawn with y flipped (their
/// first row is GL's bottom row), the main target is not.
fn set_viewport(pass: &mut wgpu::RenderPass<'_>, b: &Batch, tw: u32, th: u32, px: Pixels, texture_target: bool) {
    let (x, y) = (b.origin.0.min(tw), b.origin.1.min(th));
    let (w, h) = (b.viewport.0.min(tw - x), b.viewport.1.min(th - y));
    let top = if texture_target { y } else { th - y - h };
    px.set_viewport(pass, x as f32, top as f32, w.max(1) as f32, h.max(1) as f32);
}

/// `glScissor`: every pixel the rectangle touches.
fn set_scissor(pass: &mut wgpu::RenderPass<'_>, [x, y, w, h]: [u32; 4], px: Pixels) {
    let span = |at: u32, len: u32, scale: f32, side: u32| {
        let start = ((at as f32 * scale).floor() as u32).min(side);
        (start, (((at + len) as f32 * scale).ceil() as u32).min(side) - start)
    };
    let ((x, w), (y, h)) = (span(x, w, px.scale[0], px.size.0), span(y, h, px.scale[1], px.size.1));
    pass.set_scissor_rect(x, y, w, h);
}

/// What `AtlasBegin` saves: target, projection, viewport, GL state.
type AtlasSave = (PassTarget, [[f32; 4]; 4], (u32, u32), (u32, u32), GlState);

/// Vertices, indices, uniform blocks, draw runs and passes of one frame.
struct FrameBuilder {
    vertices: Vec<Vertex>,
    indices: Vec<u32>,
    globals: Vec<Globals>,
    /// The index [`FrameBuilder::push_globals`] gave last.
    last_globals: u32,
    batches: Vec<Batch>,
    passes: Vec<PassDesc>,
    /// Chunk textures released once the frame is drawn.
    freed: Vec<u64>,
    target: PassTarget,
    /// The target a chunk texture's `ChunkEnd` returns to.
    chunk_return: PassTarget,
    /// The target bound before `WeatherFxBegin`.
    fx_return: PassTarget,
    /// The batches up to the last screen pass: the world. The UI follows.
    world_end: Option<usize>,
    /// The camera the frame's one world was drawn from.
    world_view: Option<WorldView>,
    /// [`Gpu::set_world_scale`]'s.
    world_scale: f32,
    /// How the world is drawn for [`temporal`], if it is.
    plan: Option<temporal::Plan>,
    /// What moves by itself in it, and the one being drawn.
    movers: Vec<temporal::Mover>,
    mover: Option<usize>,
    /// The seam mask of the quad being pushed.
    tex3: Option<u32>,
    model_blocks: model::ModelBlocks,
    /// The frame's sky renders' uniforms.
    sky: Vec<SkyUniforms>,
    vehicle_uniforms: Vec<vehicle::VehicleUniforms>,
    mvp: [[f32; 4]; 4],
    viewport: (u32, u32),
    /// `glViewport`'s origin (GL window coordinates, bottom-left).
    origin: (u32, u32),
    /// The origin `ChunkEnd` brings back.
    chunk_origin: (u32, u32),
    /// The origin `WeatherFxEnd` brings back.
    fx_origin: (u32, u32),
    /// What `AtlasBegin` saved: target, projection, viewport, GL state.
    atlas_stack: Vec<AtlasSave>,
    /// The target `OutlineEnd` returns to.
    outline_return: PassTarget,
    outline_uniforms: Vec<outline::PassUniforms>,
    /// `VisibilityPolygon2`'s polygon vertices and uniform blocks.
    vis_vertices: Vec<[f32; 5]>,
    vis_uniforms: Vec<vispoly::Uniforms>,
    /// `Scene3DBegin` view-projections, the open scene's index and the scene quads' vertices.
    w3d_uniforms: Vec<[[f32; 4]; 4]>,
    scene3d: Option<u32>,
    w3d_vertices: Vec<world3d::World3dVertex>,
    /// The chunk texture being drawn and where it has something.
    drawn: Option<(u64, Drawn)>,
}

impl Default for FrameBuilder {
    fn default() -> Self {
        FrameBuilder {
            vertices: Vec::new(),
            indices: Vec::new(),
            globals: Vec::new(),
            last_globals: 0,
            batches: Vec::new(),
            passes: Vec::new(),
            freed: Vec::new(),
            target: PassTarget::Main,
            chunk_return: PassTarget::Main,
            fx_return: PassTarget::Main,
            world_end: None,
            world_scale: 1.0,
            plan: None,
            movers: Vec::new(),
            mover: None,
            world_view: None,
            tex3: None,
            model_blocks: Default::default(),
            sky: Vec::new(),
            vehicle_uniforms: Vec::new(),
            mvp: IDENTITY,
            viewport: (1, 1),
            origin: (0, 0),
            chunk_origin: (0, 0),
            fx_origin: (0, 0),
            atlas_stack: Vec::new(),
            outline_return: PassTarget::Main,
            outline_uniforms: Vec::new(),
            vis_vertices: Vec::new(),
            vis_uniforms: Vec::new(),
            w3d_uniforms: Vec::new(),
            scene3d: None,
            w3d_vertices: Vec::new(),
            drawn: None,
        }
    }
}

impl FrameBuilder {
    /// The projection, with y flipped when drawing into a texture.
    /// The target's pixels for each one the frame counts, which the shaders
    /// reading their own position divide it by.
    fn pixel_scale(&self) -> f32 {
        if self.target == PassTarget::Offscreen { self.world_scale } else { 1.0 }
    }

    /// The mark for a draw with `mvp` of the mover being drawn, whose place
    /// is the origin of its first one.
    fn mark(&mut self, mvp: &[[f32; 4]; 4], reach: Option<[f32; 4]>) -> Option<u32> {
        let n = self.mover.filter(|_| self.target == PassTarget::Offscreen)?;
        let [x, y, _, w] = mvp[3];
        let (width, height) = (self.viewport.0 as f32, self.viewport.1 as f32);
        let m = &mut self.movers[n];
        m.at.get_or_insert([(x / w + 1.0) / 2.0 * width, (1.0 - y / w) / 2.0 * height]);
        if let Some(reach) = reach {
            m.reach = reach;
        }
        Some(temporal::Mover::mark(n))
    }

    fn drawing_chunk(&self) -> bool {
        matches!((self.target, &self.drawn), (PassTarget::Chunk(id), Some((of, _))) if id == *of)
    }

    /// Something was drawn around the points `clip`, in clip space.
    fn drew(&mut self, clip: impl Iterator<Item = [f32; 2]>) {
        let [x, y, w, h] = [self.origin.0, self.origin.1, self.viewport.0, self.viewport.1].map(|v| v as f32);
        let here = self.drawing_chunk();
        if let Some((_, drawn)) = self.drawn.as_mut().filter(|_| here) {
            drawn.add(clip, [x, y, w, h]);
        }
    }

    /// Something was drawn, who knows where.
    fn drew_anywhere(&mut self) {
        let here = self.drawing_chunk();
        if let Some((_, drawn)) = self.drawn.as_mut().filter(|_| here) {
            drawn.all();
        }
    }

    fn mvp_for_target(&self) -> [[f32; 4]; 4] {
        let mut m = self.mvp;
        if self.target != PassTarget::Main {
            for col in &mut m {
                col[1] = -col[1];
            }
        }
        m
    }

    fn globals(&mut self, st: &GlState, mvp: [[f32; 4]; 4], clip_z: f32) -> u32 {
        let (alpha_func, alpha_ref) = if st.alpha_test { (st.alpha_func.wrapping_sub(gl::NEVER), st.alpha_ref) } else { (8, 0.0) };
        let g = Globals { mvp, alpha_func, alpha_ref, clip_z, extra: 0.0, screen: [[0.0; 4]; 2], surface: [[0.0; 4]; 5], screen_ext: [[0.0; 4]; 2] };
        self.push_globals(g)
    }

    fn push_globals(&mut self, g: Globals) -> u32 {
        // The last ones used first: consecutive draws mostly share them.
        let same = |x: &Globals| bytemuck::bytes_of(x) == bytemuck::bytes_of(&g);
        if !self.globals.get(self.last_globals as usize).is_some_and(same) {
            self.last_globals = match self.globals.iter().rposition(same) {
                Some(i) => i as u32,
                None => {
                    self.globals.push(g);
                    self.globals.len() as u32 - 1
                }
            };
        }
        self.last_globals
    }

    /// A vehicle draw as its own batch.
    fn push_vehicle(&mut self, key: vehicle::VehicleKey, mesh: u64, uniform: u32, textures: [u32; 10], st: &GlState) {
        self.drew_anywhere();
        if self.passes.last().is_none_or(|p| p.target != self.target) {
            let at = self.batches.len();
            self.passes.push(PassDesc { target: self.target, clear: false, mips: Vec::new(), scene: None, wipe: Wipe::default(), batches: at..at });
        }
        let at = self.indices.len() as u32;
        self.batches.push(Batch {
            key: st.pipe_key(),
            texture: None,
            tex2: Tex2::None,
            tex3: None,
            model: None,
            crowd: None,
            vehicle: Some((key, mesh, uniform, textures)),
            outline: None,
            vision: None,
            world3d: None,
            mark: None,
            stencil_ref: st.stencil_ref,
            scissor: st.scissor_box(),
            globals: 0,
            viewport: self.viewport,
            origin: self.origin,
            indices: at..at,
        });
        self.passes.last_mut().expect("pass").batches.end = self.batches.len();
    }

    /// An outline draw as its own batch.
    /// An outline op drawing a quad of the frame's vertices.
    fn push_outline_quad(&mut self, op: outline::Op, st: &GlState, verts: [Vertex; 4]) {
        let base = self.vertices.len() as u32;
        self.vertices.extend_from_slice(&verts);
        let start = self.indices.len() as u32;
        self.indices.extend_from_slice(&quad_indices(base, verts[0].color, verts[2].color));
        let end = self.indices.len() as u32;
        self.push_outline(op, st);
        self.batches.last_mut().expect("batch").indices = start..end;
    }

    fn push_outline(&mut self, op: outline::Op, st: &GlState) {
        self.drew_anywhere();
        if self.passes.last().is_none_or(|p| p.target != self.target) {
            let at = self.batches.len();
            self.passes.push(PassDesc { target: self.target, clear: false, mips: Vec::new(), scene: None, wipe: Wipe::default(), batches: at..at });
        }
        let at = self.indices.len() as u32;
        self.batches.push(Batch {
            key: st.pipe_key(),
            texture: None,
            tex2: Tex2::None,
            tex3: None,
            model: None,
            crowd: None,
            vehicle: None,
            outline: Some(op),
            vision: None,
            world3d: None,
            mark: None,
            stencil_ref: st.stencil_ref,
            scissor: st.scissor_box(),
            globals: 0,
            viewport: self.viewport,
            origin: self.origin,
            indices: at..at,
        });
        self.passes.last_mut().expect("pass").batches.end = self.batches.len();
    }

    /// A vision-cone draw as its own batch.
    fn push_vision(&mut self, op: vispoly::Op, st: &GlState) {
        self.drew_anywhere();
        if self.passes.last().is_none_or(|p| p.target != self.target) {
            let at = self.batches.len();
            self.passes.push(PassDesc { target: self.target, clear: false, mips: Vec::new(), scene: None, wipe: Wipe::default(), batches: at..at });
        }
        let at = self.indices.len() as u32;
        self.batches.push(Batch {
            key: st.pipe_key(),
            texture: None,
            tex2: Tex2::None,
            tex3: None,
            model: None,
            crowd: None,
            vehicle: None,
            outline: None,
            vision: Some(op),
            world3d: None,
            mark: None,
            stencil_ref: st.stencil_ref,
            scissor: st.scissor_box(),
            globals: 0,
            viewport: self.viewport,
            origin: self.origin,
            indices: at..at,
        });
        self.passes.last_mut().expect("pass").batches.end = self.batches.len();
    }

    /// A 3D scene quad, batched with the previous one on the same texture and scene.
    fn push_quad3d(&mut self, uniform: u32, texture: Option<u32>, translucent: bool, verts: [world3d::World3dVertex; 4], st: &GlState) {
        self.drew_anywhere();
        if self.passes.last().is_none_or(|p| p.target != self.target) {
            let at = self.batches.len();
            self.passes.push(PassDesc { target: self.target, clear: false, mips: Vec::new(), scene: None, wipe: Wipe::default(), batches: at..at });
        }
        let start = self.w3d_vertices.len() as u32;
        self.w3d_vertices.extend_from_slice(&world3d::fan(verts));
        let end = self.w3d_vertices.len() as u32;
        let kind = self.target.kind();
        let (scissor, viewport, origin) = (st.scissor_box(), self.viewport, self.origin);
        let pass = self.passes.last_mut().expect("pass");
        match self.batches.last_mut() {
            Some(b) if pass.batches.end > pass.batches.start && b.world3d == Some((uniform, kind, translucent)) && b.texture == texture && b.scissor == scissor && b.viewport == viewport && b.origin == origin && b.indices.end == start => b.indices.end = end,
            _ => {
                self.batches.push(Batch {
                    key: st.pipe_key(),
                    texture,
                    tex2: Tex2::None,
                    tex3: None,
                    model: None,
                    crowd: None,
                    vehicle: None,
                    outline: None,
                    vision: None,
                    world3d: Some((uniform, kind, translucent)),
                    mark: None,
                    stencil_ref: st.stencil_ref,
                    scissor,
                    globals: 0,
                    viewport,
                    origin,
                    indices: start..end,
                });
                pass.batches.end = self.batches.len();
            }
        }
    }

    /// A model draw as its own batch.
    fn push_model(&mut self, key: model::ModelKey, mesh: u64, uniform: model::ModelBlock, texture: Option<u32>, st: &GlState) {
        if self.passes.last().is_none_or(|p| p.target != self.target) {
            let at = self.batches.len();
            self.passes.push(PassDesc { target: self.target, clear: false, mips: Vec::new(), scene: None, wipe: Wipe::default(), batches: at..at });
        }
        let at = self.indices.len() as u32;
        self.batches.push(Batch {
            key: st.pipe_key(),
            texture,
            tex2: Tex2::None,
            tex3: None,
            model: Some((key, mesh, uniform)),
            crowd: None,
            vehicle: None,
            outline: None,
            vision: None,
            world3d: None,
            mark: None,
            stencil_ref: st.stencil_ref,
            scissor: st.scissor_box(),
            globals: 0,
            viewport: self.viewport,
            origin: self.origin,
            indices: at..at,
        });
        self.passes.last_mut().expect("pass").batches.end = self.batches.len();
    }

    fn push(&mut self, key: PipeKey, texture: Option<u32>, tex2: Tex2, st: &GlState, globals: u32, verts: [Vertex; 4]) {
        let split02 = verts[0].color == verts[2].color;
        self.push_split(key, texture, tex2, st, globals, verts, split02);
    }

    /// [`FrameBuilder::push`] with the quad's diagonal given: 0-2 when
    /// `split02`, else 1-3.
    #[allow(clippy::too_many_arguments)]
    fn push_split(&mut self, key: PipeKey, texture: Option<u32>, tex2: Tex2, st: &GlState, globals: u32, verts: [Vertex; 4], split02: bool) {
        let idx = if split02 { quad_indices(0, 0, 0) } else { quad_indices(0, 0, 1) };
        self.push_indexed(key, texture, tex2, st, globals, &verts, &idx);
    }

    /// Vertices with their indices (relative to the first), batched with
    /// the previous draw when the state matches.
    #[allow(clippy::too_many_arguments)]
    fn push_indexed(&mut self, key: PipeKey, texture: Option<u32>, tex2: Tex2, st: &GlState, globals: u32, verts: &[Vertex], idx: &[u32]) {
        if self.passes.last().is_none_or(|p| p.target != self.target) {
            let at = self.batches.len();
            self.passes.push(PassDesc { target: self.target, clear: false, mips: Vec::new(), scene: None, wipe: Wipe::default(), batches: at..at });
        }
        let (stencil_ref, scissor) = (st.stencil_ref, st.scissor_box());
        let viewport = self.viewport;
        let origin = self.origin;
        let tex3 = self.tex3;
        if self.drawing_chunk() {
            match key.program {
                Program::Particles(_) | Program::Surface(_) | Program::Fog | Program::Screen | Program::DepthAtlas => self.drew_anywhere(),
                _ => {
                    let m = self.globals[globals as usize].mvp;
                    self.drew(verts.iter().map(|v| std::array::from_fn(|r| m[0][r] * v.pos[0] + m[1][r] * v.pos[1] + m[3][r])));
                }
            }
        }
        let base = self.vertices.len() as u32;
        self.vertices.extend_from_slice(verts);
        let start = self.indices.len() as u32;
        self.indices.extend(idx.iter().map(|i| base + i));
        let end = self.indices.len() as u32;
        let pass = self.passes.last_mut().expect("pass");
        match self.batches.last_mut() {
            Some(b)
                if pass.batches.end > pass.batches.start
                    && b.key == key
                    && b.texture == texture
                    && b.tex2 == tex2
                    && b.tex3 == tex3
                    && b.model.is_none()
                    && b.outline.is_none()
                    && b.vision.is_none()
                    && b.world3d.is_none()
                    && b.stencil_ref == stencil_ref
                    && b.scissor == scissor
                    && b.globals == globals
                    && b.viewport == viewport
                    && b.origin == origin
                    && b.indices.end == start =>
            {
                b.indices.end = end
            }
            _ => {
                self.batches.push(Batch { model: None, crowd: None, vehicle: None, outline: None, vision: None, world3d: None, mark: None, key, texture, tex2, tex3, stencil_ref, scissor, globals, viewport, origin, indices: start..end });
                pass.batches.end = self.batches.len();
            }
        }
    }

    /// Whether `s` leaves all the viewport black, as the world's frame begins.
    fn blacks_out(&self, st: &GlState, s: &pz_render::Sprite) -> bool {
        let over = !st.blend || st.blend_equation == gl::FUNC_ADD && st.blend_func == [gl::SRC_ALPHA, gl::ONE_MINUS_SRC_ALPHA, gl::SRC_ALPHA, gl::ONE_MINUS_SRC_ALPHA];
        s.texture.is_none()
            && s.color == [0xFF00_0000; 4]
            && over
            && !(st.depth_test || st.stencil_test || st.alpha_test)
            && self.target == PassTarget::Main
            && {
                let m = &self.mvp;
                let at = |i: usize| -> [f32; 2] { std::array::from_fn(|r| m[0][r] * s.x[i] + m[1][r] * s.y[i] + m[3][r]) };
                let [a, b, c, d] = [at(0), at(1), at(2), at(3)];
                a[0] <= -1.0 && d[0] <= -1.0 && b[0] >= 1.0 && c[0] >= 1.0 && a[1] >= 1.0 && b[1] >= 1.0 && c[1] <= -1.0 && d[1] <= -1.0
            }
    }

    /// [`Self::clear`] of all of the target, which is `screen` if that is
    /// the main one, by the pass that begins. Whether it could be so.
    fn wipe(&mut self, st: &GlState, bit: u32, screen: (u32, u32)) -> bool {
        let whole = match self.target {
            PassTarget::Main => self.viewport.0 >= screen.0 && self.viewport.1 >= screen.1,
            // What there is out of the viewport is of another frame.
            PassTarget::Offscreen => !self.passes.iter().any(|p| p.target == self.target && !p.batches.is_empty()),
            _ => false,
        };
        let writes = match bit {
            gl::STENCIL_BUFFER_BIT => st.stencil_write_mask & 0xFF == 0xFF,
            gl::DEPTH_BUFFER_BIT => st.depth_mask,
            _ => st.color_mask == [true; 4],
        };
        if !whole || !writes || self.origin != (0, 0) || st.scissor_box().is_some() {
            return false;
        }
        let c = st.clear_color;
        let color = pz_render::color_to_abgr(c[0] as f32, c[1] as f32, c[2] as f32, c[3] as f32).to_le_bytes().map(|c| f64::from(c) / 255.0);
        let done = |w: &Wipe| match bit {
            gl::STENCIL_BUFFER_BIT => w.stencil == Some(st.clear_stencil),
            gl::DEPTH_BUFFER_BIT => w.depth,
            _ => w.color == Some(color),
        };
        // The interface goes over several images: it begins anew.
        let from = self.world_end.unwrap_or(0);
        for p in self.passes.iter().rev().filter(|p| p.target == self.target).take_while(|p| p.batches.start >= from) {
            if p.scene.is_some() || self.batches[p.batches.clone()].iter().any(|b| b.writes(bit)) {
                break;
            }
            if done(&p.wipe) {
                return true;
            }
        }
        if !self.passes.last().is_some_and(|p| p.target == self.target && p.batches.is_empty() && p.batches.start >= from && p.scene.is_none()) {
            let at = self.batches.len();
            self.passes.push(PassDesc { target: self.target, clear: false, mips: Vec::new(), scene: None, wipe: Wipe::default(), batches: at..at });
        }
        let wipe = &mut self.passes.last_mut().expect("pass").wipe;
        match bit {
            gl::STENCIL_BUFFER_BIT => wipe.stencil = Some(st.clear_stencil),
            gl::DEPTH_BUFFER_BIT => wipe.depth = true,
            _ => wipe.color = Some(color),
        }
        true
    }

    /// `glClear` through the render queue: a viewport quad that honours the
    /// scissor box and the colour/stencil/depth write masks. Depth clears
    /// write the quad's depth, 1.
    fn clear(&mut self, st: &GlState, g: u32, bit: u32, color: [f64; 4]) {
        let writes = match bit {
            gl::STENCIL_BUFFER_BIT => st.stencil_write_mask & 0xFF != 0,
            gl::DEPTH_BUFFER_BIT => st.depth_mask,
            _ => st.color_mask != [false; 4],
        };
        if !writes {
            return;
        }
        let c = pz_render::color_to_abgr(color[0] as f32, color[1] as f32, color[2] as f32, color[3] as f32);
        let verts = [(-1.0, 1.0), (1.0, 1.0), (1.0, -1.0), (-1.0, -1.0)].map(|(x, y)| Vertex { pos: [x, y], uv: [0.0; 2], color: c, uv1: [0.0; 2], uv2: [0.0; 2], depth: [0.0; 2] });
        let key = PipeKey { target: self.target.kind(), ..st.clear_key(bit) };
        let stencil = if bit == gl::STENCIL_BUFFER_BIT { st.clear_stencil } else { st.stencil_ref };
        let mut st2 = st.clone();
        st2.stencil_ref = stencil;
        self.push(key, None, Tex2::None, &st2, g, verts);
    }
}

/// Splits a frame's passes at batch `at`: those before it, and the rest.
fn split_passes(mut passes: Vec<PassDesc>, at: usize) -> (Vec<PassDesc>, Vec<PassDesc>) {
    let Some(i) = passes.iter().position(|p| p.batches.contains(&(at.max(1) - 1))) else {
        return (passes, Vec::new());
    };
    let mut rest = passes.split_off(i + 1);
    let end = passes[i].batches.end;
    if end > at {
        passes[i].batches.end = at;
        rest.insert(0, PassDesc { target: passes[i].target, mips: Vec::new(), clear: false, scene: None, wipe: Wipe::default(), batches: at..end });
    }
    (passes, rest)
}

/// A texture of one pixel.
fn one_pixel(rgba: [u8; 4]) -> Upload {
    Upload { width: 1, height: 1, layout: Layout::Rgba, levels: vec![rgba.to_vec()] }
}

/// What the renderer asks of a card.
fn device_descriptor(adapter: &wgpu::Adapter) -> wgpu::DeviceDescriptor<'static> {
    let has = adapter.limits();
    let mut required_features = adapter.features() & (wgpu::Features::TEXTURE_COMPRESSION_BC | dynamic::Clock::features());
    // An old card has none of what these say of compute and storage, and only
    // the crowd uses it.
    let mut required_limits = wgpu::Limits::downlevel_defaults().using_resolution(has.clone()).or_worse_values_from(&has);
    if let Some(textures) = crowd::textures(adapter.features(), &has) {
        required_features |= crowd::features();
        required_limits.max_binding_array_elements_per_shader_stage = textures + crowd::SAMPLERS;
        required_limits.max_binding_array_sampler_elements_per_shader_stage = has.max_binding_array_sampler_elements_per_shader_stage;
        required_limits.max_storage_buffer_binding_size = has.max_storage_buffer_binding_size;
        required_limits.max_buffer_size = has.max_buffer_size;
    }
    wgpu::DeviceDescriptor { label: Some("pz-gpu"), required_features, required_limits, ..Default::default() }
}

fn request_device(adapter: &wgpu::Adapter) -> Result<(wgpu::Device, wgpu::Queue), GpuError> {
    pollster::block_on(adapter.request_device(&device_descriptor(adapter))).map_err(|e| GpuError::Device(e.to_string()))
}

fn headless_texture(device: &wgpu::Device, format: wgpu::TextureFormat, width: u32, height: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("headless"),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    })
}

fn depth_stencil_view(device: &wgpu::Device, width: u32, height: u32) -> wgpu::TextureView {
    device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("depth stencil"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: state::DEPTH_STENCIL_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
        .create_view(&wgpu::TextureViewDescriptor::default())
}

/// GL scissor boxes are clamped to the framebuffer.
/// The mip bias of a world drawn as `plan` says. As NVIDIA asks: the detail
/// of the enlarged image, and one level more for what the images before add.
fn sharpness(plan: &temporal::Plan) -> f32 {
    plan.scale()[0].log2() - 1.0
}

fn clip_scissor(s: [u32; 4], w: u32, h: u32) -> [u32; 4] {
    let x0 = s[0].min(w);
    let y0 = s[1].min(h);
    let x1 = s[0].saturating_add(s[2]).min(w);
    let y1 = s[1].saturating_add(s[3]).min(h);
    [x0, y0, x1 - x0, y1 - y0]
}

/// The four corners of a sprite as `RingBuffer.add` writes them: texture
/// coordinates mirrored left-right for flipped sprites, zero without a
/// texture.
pub fn sprite_vertices(s: &pz_render::Sprite) -> [Vertex; 4] {
    let flip = [1usize, 0, 3, 2];
    std::array::from_fn(|i| {
        let ui = if s.flipped { flip[i] } else { i };
        let uv = if s.texture.is_some() { [s.u[ui], s.v[i]] } else { [0.0, 0.0] };
        Vertex { pos: [s.x[i], s.y[i]], uv, color: s.color[i], uv1: [0.0; 2], uv2: [0.0; 2], depth: [0.0; 2] }
    })
}

/// `RingBuffer.add`'s index order: split on the 0-2 diagonal when corners
/// 0 and 2 share a colour, else on 1-3.
pub fn quad_indices(base: u32, c0: u32, c2: u32) -> [u32; 6] {
    if c0 == c2 {
        [base, base + 1, base + 2, base, base + 2, base + 3]
    } else {
        [base + 1, base + 2, base + 3, base + 1, base + 3, base]
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod drawn_tests;

#[cfg(test)]
mod model_tests;

#[cfg(test)]
mod texture_tests;

#[cfg(test)]
mod sampled_sprite_tests;

#[cfg(test)]
#[path = "screen_tests.rs"]
mod screen_tests;

#[cfg(test)]
mod world3d_tests;

#[cfg(test)]
mod frame_gen_tests;
#[cfg(test)]
mod temporal_tests;
#[cfg(test)]
mod world_scale_tests;
