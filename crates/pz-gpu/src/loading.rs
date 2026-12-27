//! The loading screen, on a thread of its own: the game loads on the thread
//! that draws, and its window would stand still for as long as it takes.
//! What can show is drawn beforehand, one picture a layer over black; the
//! thread only adds them up, each as bright as its moment says.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::presenter::WindowSurface;
use super::{headless_texture, DrawList, FrameParams, Gpu, Target, TextureManager};

/// How bright a layer is so many seconds after the start.
pub type Glow = Box<dyn Fn(f32) -> f32 + Send>;

const FRAME: Duration = Duration::from_millis(16);

/// Shows the loading screen until it is dropped.
pub struct LoadingScreen {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for LoadingScreen {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Painter {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::RenderPipeline,
    layers: Vec<(wgpu::BindGroup, Glow)>,
}

impl Painter {
    fn new(device: wgpu::Device, queue: wgpu::Queue, format: wgpu::TextureFormat, layers: Vec<(wgpu::Texture, Glow)>) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("loading"),
            source: wgpu::ShaderSource::Wgsl(include_str!("loading.wgsl").into()),
        });
        let add = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::Constant, dst_factor: wgpu::BlendFactor::One, operation: wgpu::BlendOperation::Add };
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("loading"),
            layout: None,
            vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format, blend: Some(wgpu::BlendState { color: add, alpha: add }), write_mask: wgpu::ColorWrites::ALL })],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        let group = pipeline.get_bind_group_layout(0);
        let layers = layers.into_iter().map(|(texture, glow)| {
            let view = texture.create_view(&Default::default());
            let bound = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("loading"),
                layout: &group,
                entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) }],
            });
            (bound, glow)
        }).collect();
        Self { device, queue, pipeline, layers }
    }

    fn paint(&self, target: &wgpu::TextureView, time: f32) {
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("loading") });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("loading"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            pass.set_pipeline(&self.pipeline);
            for (layer, glow) in &self.layers {
                let glow = f64::from(glow(time).clamp(0.0, 1.0));
                if glow > 0.0 {
                    pass.set_blend_constant(wgpu::Color { r: glow, g: glow, b: glow, a: glow });
                    pass.set_bind_group(0, layer, &[]);
                    pass.draw(0..3, 0..1);
                }
            }
        }
        self.queue.submit([encoder.finish()]);
    }

    /// One picture on the window. Whatever is wrong with it is left for the
    /// next ordinary frame to find.
    fn show(&self, window: &WindowSurface, time: f32) {
        let config = window.config.lock().unwrap_or_else(|p| p.into_inner());
        match window.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame) | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => {
                self.paint(&frame.texture.create_view(&Default::default()), time);
                self.queue.present(frame);
            }
            wgpu::CurrentSurfaceTexture::Outdated => window.surface.configure(&self.device, &config),
            _ => {}
        }
    }
}

impl Gpu {
    fn painter(&mut self, layers: Vec<(DrawList, Glow)>, textures: &mut TextureManager) -> Painter {
        let (w, h) = self.size();
        let params = FrameParams { clear: Some([0.0, 0.0, 0.0, 1.0]), ..FrameParams::ui(w, h) };
        let layers = layers.into_iter().map(|(list, glow)| {
            let texture = headless_texture(&self.device, self.format, w, h);
            self.draw(&[(params, &list)], textures, &texture.create_view(&Default::default()), &[]);
            (texture, glow)
        }).collect();
        Painter::new(self.device.clone(), wgpu::Queue::clone(&self.queue), self.format, layers)
    }

    /// Shows `layers` on the window, from `time` seconds on, while this
    /// thread does something else. Nothing without a window.
    pub fn show_loading(&mut self, layers: Vec<(DrawList, Glow)>, time: f32, textures: &mut TextureManager) -> Option<LoadingScreen> {
        let Target::Surface(window) = &self.target else { return None };
        if self.error().is_some() { return None; }
        let window = window.clone();
        let painter = self.painter(layers, textures);
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let start = Instant::now();
        let thread = std::thread::Builder::new().name("loading screen".into()).spawn(move || {
            while !stopped.load(Ordering::Acquire) {
                let begun = Instant::now();
                painter.show(&window, time + start.elapsed().as_secs_f32());
                std::thread::sleep(FRAME.saturating_sub(begun.elapsed()));
            }
        }).ok()?;
        Some(LoadingScreen { stop, thread: Some(thread) })
    }

    /// The same picture at `time`, into the offscreen target.
    pub fn draw_loading(&mut self, layers: Vec<(DrawList, Glow)>, time: f32, textures: &mut TextureManager) {
        let Target::Headless { texture } = &self.target else { return };
        let view = texture.create_view(&Default::default());
        self.painter(layers, textures).paint(&view, time);
    }
}
