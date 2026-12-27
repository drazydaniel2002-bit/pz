//! Shows finished images on the window from a thread of its own, each at
//! its time. With frame generation one drawn frame gives several images
//! that belong evenly spaced until the next one; waiting for their turn
//! (or for the monitor, with VSync) must not hold the game up.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::sending::Queue;
use super::{Faults, GpuError};

/// A window surface and how it is configured. Whoever acquires, presents
/// or configures holds the lock: a surface cannot be configured while one
/// of its images is out.
#[derive(Clone)]
pub(super) struct WindowSurface {
    pub surface: Arc<wgpu::Surface<'static>>,
    pub config: Arc<Mutex<wgpu::SurfaceConfiguration>>,
}

impl WindowSurface {
    /// Changes the configuration and applies it.
    pub fn configure(&self, device: &wgpu::Device, change: impl FnOnce(&mut wgpu::SurfaceConfiguration)) {
        let mut config = self.config.lock().unwrap_or_else(|p| p.into_inner());
        change(&mut config);
        self.surface.configure(device, &config);
    }
}

struct Job {
    texture: wgpu::Texture,
    /// The frame that draws it.
    frame: u64,
    due: Instant,
}

/// Images drawn by the game and images shown on the window so far.
#[derive(Default)]
struct Counts {
    shown: AtomicU64,
}

pub(super) struct Presenter {
    jobs: Option<Sender<Job>>,
    /// Textures already shown, to draw into again.
    free: Receiver<wgpu::Texture>,
    /// Textures handed out so far, up to `limit`.
    made: usize,
    limit: usize,
    counts: Arc<Counts>,
    pace: Pace,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// The time between drawn frames, smoothed: how far apart to show the
/// images that came with one.
#[derive(Clone, Copy, Debug, Default)]
struct Pace {
    last: Option<Instant>,
    interval: Duration,
}

impl Pace {
    /// A frame is ready at `now`; the time until the next one.
    fn frame(&mut self, now: Instant) -> Duration {
        let Some(last) = self.last.replace(now) else { return Duration::ZERO };
        let took = now.saturating_duration_since(last);
        // After a stall (loading, a dragged window) start over.
        if self.interval.is_zero() || took > self.interval * 4 || took * 4 < self.interval {
            self.interval = took.min(Duration::from_millis(100));
        } else {
            self.interval = (self.interval * 7 + took) / 8;
        }
        self.interval
    }
}

/// Sleeps until `due`: the system's timer for most of it, then yields, as
/// timers wake up to a millisecond late.
fn wait_until(due: Instant) {
    const EARLY: Duration = Duration::from_micros(1200);
    loop {
        let left = due.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        if left > EARLY {
            std::thread::sleep(left - EARLY);
        } else {
            std::thread::yield_now();
        }
    }
}

impl Presenter {
    /// `images` is the most images one drawn frame gives.
    pub fn start(device: wgpu::Device, queue: Queue, window: WindowSurface, faults: Faults, images: usize) -> std::io::Result<Self> {
        let (jobs, todo) = channel::<Job>();
        let (done, free) = channel();
        let counts = Arc::new(Counts::default());
        let shared = counts.clone();
        let thread = std::thread::Builder::new().name("presenter".into()).spawn(move || {
            let format = window.config.lock().unwrap_or_else(|p| p.into_inner()).format;
            let blitter = wgpu::util::TextureBlitter::new(&device, format);
            while let Ok(job) = todo.recv() {
                wait_until(job.due);
                queue.wait_for(job.frame);
                if show(&device, queue.at_once(), &window, &blitter, &job.texture, &faults) {
                    shared.shown.fetch_add(1, Ordering::Relaxed);
                }
                if done.send(job.texture).is_err() {
                    break;
                }
            }
        })?;
        // One frame's images on their way to the window while the next
        // one's are drawn.
        Ok(Presenter { jobs: Some(jobs), free, made: 0, limit: images * 2, counts, pace: Pace::default(), thread: Some(thread) })
    }

    /// `count` textures to draw into, made by `create` or shown already and
    /// accepted by `fits`. Waits when all of them are still to be shown:
    /// the game does not get further ahead of the screen than that.
    pub fn take(&mut self, count: usize, fits: impl Fn(&wgpu::Texture) -> bool, create: impl Fn() -> wgpu::Texture) -> Vec<wgpu::Texture> {
        (0..count)
            .map(|_| {
                let shown = if self.made < self.limit { self.free.try_recv().ok() } else { self.free.recv().ok() };
                match shown {
                    Some(t) if fits(&t) => t,
                    Some(_) => create(),
                    None => {
                        self.made += 1;
                        create()
                    }
                }
            })
            .collect()
    }

    /// Gives back textures [`Presenter::take`] returned that were not used.
    pub fn give_back(&mut self, count: usize) {
        self.made = self.made.saturating_sub(count);
    }

    /// Shows one drawn frame's images, the drawn one last, spaced over the
    /// time a frame takes. `frame` is the one of [`Queue::given`] they are
    /// drawn with.
    pub fn show(&mut self, images: Vec<wgpu::Texture>, frame: u64) {
        let now = Instant::now();
        let step = self.pace.frame(now) / images.len().max(1) as u32;
        for (i, texture) in images.into_iter().enumerate() {
            if let Some(jobs) = &self.jobs {
                let _ = jobs.send(Job { texture, frame, due: now + step * i as u32 });
            }
        }
    }

    pub fn shown(&self) -> u64 {
        self.counts.shown.load(Ordering::Relaxed)
    }
}

impl Drop for Presenter {
    fn drop(&mut self) {
        self.jobs = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn show(device: &wgpu::Device, queue: &wgpu::Queue, window: &WindowSurface, blitter: &wgpu::util::TextureBlitter, texture: &wgpu::Texture, faults: &Faults) -> bool {
    let config = window.config.lock().unwrap_or_else(|p| p.into_inner());
    let frame = match window.surface.get_current_texture() {
        wgpu::CurrentSurfaceTexture::Success(frame) | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => frame,
        wgpu::CurrentSurfaceTexture::Occluded | wgpu::CurrentSurfaceTexture::Timeout => return false,
        wgpu::CurrentSurfaceTexture::Outdated => {
            window.surface.configure(device, &config);
            return false;
        }
        wgpu::CurrentSurfaceTexture::Lost => {
            faults.record(GpuError::Surface("window surface lost".into()));
            return false;
        }
        wgpu::CurrentSurfaceTexture::Validation => {
            faults.record(GpuError::Surface("window surface validation failed".into()));
            return false;
        }
    };
    let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("present") });
    blitter.copy(device, &mut enc, &texture.create_view(&Default::default()), &frame.texture.create_view(&Default::default()));
    queue.submit([enc.finish()]);
    queue.present(frame);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pace_follows_the_frame_time_and_starts_over_after_a_stall() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut p = Pace::default();
        assert_eq!(p.frame(at(0)), Duration::ZERO);
        assert_eq!(p.frame(at(16)), Duration::from_millis(16));
        // One slow frame moves the pace a little, not all the way.
        let slow = p.frame(at(48));
        assert!(slow > Duration::from_millis(16) && slow < Duration::from_millis(20), "{slow:?}");
        // Two seconds of loading are no pace.
        assert_eq!(p.frame(at(2048)), Duration::from_millis(100));
        assert_eq!(p.frame(at(2064)), Duration::from_millis(16));
    }

    #[test]
    fn waiting_ends_on_time() {
        let due = Instant::now() + Duration::from_millis(12);
        wait_until(due);
        let late = Instant::now().saturating_duration_since(due);
        assert!(Instant::now() >= due && late < Duration::from_millis(5), "{late:?} late");
    }
}
