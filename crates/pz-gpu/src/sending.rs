//! Finishes and sends the drawn frame from a thread of its own.
//!
//! wgpu only writes down what a pass draws; it is checked and turned into the
//! driver's commands when the encoder is finished, which with a horde on the
//! screen takes longer than drawing the lists did. Nothing in the game waits
//! for it, so it is done while the game thinks of the next frame.
//!
//! What the game writes with the queue takes effect with whatever is sent
//! next, so nobody may use the queue while a frame that was drawn before is
//! still to be sent. [`Queue`] sees to that: reaching the queue waits.

use std::ops::Deref;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Condvar, Mutex};

/// A frame with everything recorded.
pub(crate) struct Frame {
    /// Sent before `encoder`, in order.
    pub before: Vec<wgpu::CommandBuffer>,
    pub encoder: wgpu::CommandEncoder,
    /// Read back once the frame is sent.
    pub times: Option<crate::dynamic::Times>,
    /// Shown once the frame is sent.
    pub window: Option<wgpu::SurfaceTexture>,
}

impl Frame {
    fn send(self, queue: &wgpu::Queue) {
        queue.submit(self.before.into_iter().chain([self.encoder.finish()]));
        if let Some(times) = self.times {
            times.sent();
        }
        if let Some(window) = self.window {
            queue.present(window);
        }
    }
}

/// How many frames were given to the thread and how many it has sent.
#[derive(Default)]
struct Progress {
    given: AtomicU64,
    sent: AtomicU64,
    sleeping: Mutex<()>,
    more: Condvar,
}

impl Progress {
    fn wait(&self, frame: u64) {
        if self.sent.load(Ordering::Acquire) >= frame {
            return;
        }
        let mut sleeping = self.sleeping.lock().unwrap_or_else(|p| p.into_inner());
        while self.sent.load(Ordering::Acquire) < frame {
            sleeping = self.more.wait(sleeping).unwrap_or_else(|p| p.into_inner());
        }
    }
}

/// Counts a frame as sent when dropped: also when sending it panics, as
/// otherwise the game would wait for it for ever.
struct Sent<'a>(&'a Progress);

impl Drop for Sent<'_> {
    fn drop(&mut self) {
        let _sleeping = self.0.sleeping.lock().unwrap_or_else(|p| p.into_inner());
        self.0.sent.fetch_add(1, Ordering::Release);
        self.0.more.notify_all();
    }
}

struct Thread {
    frames: Option<Sender<Frame>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Thread {
    fn drop(&mut self) {
        self.frames = None;
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

/// The card's queue.
#[derive(Clone)]
pub(crate) struct Queue {
    queue: wgpu::Queue,
    progress: Arc<Progress>,
    thread: Arc<Thread>,
}

impl Queue {
    pub fn new(queue: wgpu::Queue) -> Self {
        let progress = Arc::new(Progress::default());
        let (frames, todo) = channel::<Frame>();
        let (cards, done) = (queue.clone(), progress.clone());
        let handle = std::thread::Builder::new().name("frame sender".into()).spawn(move || {
            while let Ok(frame) = todo.recv() {
                let _sent = Sent(&done);
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| frame.send(&cards)));
            }
        });
        let thread = Thread { frames: handle.is_ok().then_some(frames), handle: handle.ok() };
        Queue { queue, progress, thread: Arc::new(thread) }
    }

    /// Sends a frame, after those given before.
    pub fn send(&self, frame: Frame) {
        let Some(frames) = &self.thread.frames else { return frame.send(self) };
        self.progress.given.fetch_add(1, Ordering::Relaxed);
        if let Err(back) = frames.send(frame) {
            let _sent = Sent(&self.progress);
            back.0.send(&self.queue);
        }
    }

    /// Which frame was given last: see [`Queue::wait_for`].
    pub fn given(&self) -> u64 {
        self.progress.given.load(Ordering::Relaxed)
    }

    /// Until the frames up to this one are sent.
    pub fn wait_for(&self, frame: u64) {
        self.progress.wait(frame);
    }

    /// Until every frame given is sent.
    pub fn wait(&self) {
        self.wait_for(self.given());
    }

    /// The queue, for who has waited for what it needs.
    pub fn at_once(&self) -> &wgpu::Queue {
        &self.queue
    }
}

impl Deref for Queue {
    type Target = wgpu::Queue;
    fn deref(&self) -> &wgpu::Queue {
        self.wait();
        &self.queue
    }
}
