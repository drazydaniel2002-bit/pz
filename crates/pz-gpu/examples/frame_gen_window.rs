//! A window with a scrolling floor and walking figures at a fixed drawing
//! rate, to see and measure frame generation without the game:
//!
//! `cargo run --release -p pz-gpu --example frame_gen_window -- [images per
//! frame, 1 to 4] [drawn frames per second] [seconds]`

use std::sync::Arc;
use std::time::{Duration, Instant};

use pz_gpu::{FrameParams, Gpu};
use pz_render::{DrawCmd, DrawList, Rgba, ScreenParams, TextureManager};
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::{Window, WindowId};

struct App {
    images: u32,
    fps: u32,
    seconds: f32,
    window: Option<Arc<Window>>,
    gpu: Option<Gpu>,
    textures: TextureManager,
    start: Instant,
    next: Instant,
    drawn: u64,
    busy: Duration,
}

fn colour(x: i32, y: i32) -> Rgba {
    let h = (x as u32).wrapping_mul(0x9E37_79B1) ^ (y as u32).wrapping_mul(0x85EB_CA77);
    let v = |s: u32| ((h >> s) & 63) as f32 / 255.0;
    Rgba(0.15 + v(8), 0.3 + v(14), 0.12 + v(20), 1.0)
}

fn frame(t: f32, w: u32, h: u32) -> DrawList {
    let camera = [(t * 240.0).round(), (t * 120.0).round()];
    let mut dl = DrawList::default();
    dl.cmds.push(DrawCmd::OffscreenBegin { width: w.next_power_of_two(), height: h.next_power_of_two() });
    dl.cmds.push(DrawCmd::Ortho { left: 0.0, right: w as f32, bottom: h as f32, top: 0.0, width: w, height: h });
    let (cx, cy) = (camera[0] as i32, camera[1] as i32);
    for y in cy.div_euclid(24)..=(cy + h as i32).div_euclid(24) {
        for x in cx.div_euclid(24)..=(cx + w as i32).div_euclid(24) {
            dl.render_rect(x * 24 - cx, y * 24 - cy, 24, 24, colour(x, y));
        }
    }
    for i in 0..24 {
        let a = i as f32;
        let x = (a * 97.0 + (t * (0.7 + a * 0.05)).sin() * 60.0) as i32 + (w / 8) as i32;
        let y = (a * 53.0 + (t * (0.5 + a * 0.03)).cos() * 40.0) as i32;
        dl.render_rect(x.rem_euclid(w as i32), y.rem_euclid(h as i32), 14, 40, Rgba(0.8, 0.3 + a * 0.02, 0.3, 1.0));
    }
    dl.cmds.push(DrawCmd::OffscreenEnd);
    dl.cmds.push(DrawCmd::Ortho { left: 0.0, right: w as f32, bottom: h as f32, top: 0.0, width: w, height: h });
    dl.cmds.push(DrawCmd::WorldCamera { offset: camera, zoom: 1.0 });
    dl.cmds.push(DrawCmd::ScreenPass { x: 0.0, y: 0.0, w: w as f32, h: h as f32, tex: [0.0, 0.0, w as f32, h as f32], params: ScreenParams::default() });
    dl.render_rect(16, 16, 180, 40, Rgba(0.05, 0.05, 0.08, 1.0));
    dl
}

impl ApplicationHandler for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        let attrs = Window::default_attributes().with_title("frame generation").with_inner_size(winit::dpi::PhysicalSize::new(960, 540));
        let window = Arc::new(el.create_window(attrs).expect("window"));
        let size = window.inner_size();
        let mut gpu = Gpu::new(window.clone(), size.width, size.height).expect("gpu");
        gpu.set_vsync(false);
        gpu.set_frame_generation(self.images);
        (self.window, self.gpu) = (Some(window), Some(gpu));
        (self.start, self.next) = (Instant::now(), Instant::now());
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::Resized(s) => {
                if let Some(g) = self.gpu.as_mut() {
                    g.resize(s.width, s.height);
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        let Some(gpu) = self.gpu.as_mut() else { return };
        let now = Instant::now();
        let t = now.duration_since(self.start).as_secs_f32();
        if t > self.seconds {
            println!(
                "{} images per frame: {:.1} drawn/s, {:.1} shown/s, {:.2} ms of the game's thread per frame, fault: {:?}",
                self.images,
                self.drawn as f32 / t,
                gpu.images_shown() as f32 / t,
                self.busy.as_secs_f32() * 1000.0 / self.drawn as f32,
                gpu.error(),
            );
            el.exit();
            return;
        }
        if now < self.next {
            el.set_control_flow(ControlFlow::WaitUntil(self.next));
            return;
        }
        self.next += Duration::from_secs(1) / self.fps;
        let (w, h) = gpu.size();
        let params = FrameParams { clear: Some([0.0, 0.0, 0.0, 1.0]), ..FrameParams::ui(w, h) };
        gpu.render_frame(&[(params, &frame(t, w, h))], &mut self.textures);
        self.drawn += 1;
        self.busy += now.elapsed();
        el.set_control_flow(ControlFlow::WaitUntil(self.next));
    }
}

fn main() {
    let arg = |i: usize, or: f32| std::env::args().nth(i).and_then(|a| a.parse().ok()).unwrap_or(or);
    let mut app = App {
        images: arg(1, 2.0) as u32,
        fps: arg(2, 60.0).max(1.0) as u32,
        seconds: arg(3, 10.0),
        window: None,
        gpu: None,
        textures: TextureManager::new(),
        start: Instant::now(),
        next: Instant::now(),
        drawn: 0,
        busy: Duration::ZERO,
    };
    EventLoop::new().expect("event loop").run_app(&mut app).expect("run");
}
