//! Dynamic resolution: the world is drawn with fewer pixels while the card
//! cannot keep the pace, and with all of them when it can again.
//!
//! Only the card's own time counts ([`Clock`]). A frame that is late because
//! of the processor would be as late with half the pixels, and uglier.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::MIN_WORLD_SCALE;

/// Frames whose times are not known yet.
const SLOTS: usize = 8;
/// Frames before a frame is asked how long it took. A card driven through
/// an OpenGL before 4.4 answers only once it has drawn it, and the
/// processor would wait for that in every frame.
const LATER: u64 = 4;
const FREE: u8 = 0;
/// Its commands are on their way.
const DRAWN: u8 = 1;
/// It has been asked for its times.
const SENT: u8 = 2;
const HERE: u8 = 3;

struct Slot {
    buffer: wgpu::Buffer,
    state: Arc<AtomicU8>,
    /// The frame it is of.
    frame: u64,
}

/// The times of a frame that is about to be sent.
pub(crate) struct Times {
    buffer: wgpu::Buffer,
    state: Arc<AtomicU8>,
}

impl Times {
    /// Once the frame is sent.
    pub(crate) fn sent(self) {
        let state = self.state;
        self.buffer.map_async(wgpu::MapMode::Read, .., move |read| {
            state.store(if read.is_ok() { HERE } else { FREE }, Ordering::Release);
        });
    }
}

/// How long the card takes for each frame.
pub(crate) struct Clock {
    queries: wgpu::QuerySet,
    resolved: wgpu::Buffer,
    slots: Vec<Slot>,
    /// The next to be read: they come back in order.
    oldest: usize,
    /// The one being recorded.
    recording: Option<usize>,
    /// The one being asked for.
    asking: Option<usize>,
    /// Frames so far.
    frame: u64,
    /// The last one whose time does not matter any more.
    forgotten: u64,
    /// Nanoseconds of a tick.
    period: f32,
}

impl Clock {
    pub(crate) fn features() -> wgpu::Features {
        wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS
    }

    /// `None` where the card does not tell.
    pub(crate) fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Option<Clock> {
        if !device.features().contains(Self::features()) {
            return None;
        }
        let buffer = |usage| device.create_buffer(&wgpu::BufferDescriptor { label: Some("frame times"), size: 16, usage, mapped_at_creation: false });
        let slot = |_| Slot { buffer: buffer(wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ), state: Arc::new(AtomicU8::new(FREE)), frame: 0 };
        Some(Clock {
            queries: device.create_query_set(&wgpu::QuerySetDescriptor { label: Some("frame times"), ty: wgpu::QueryType::Timestamp, count: 2 * SLOTS as u32 }),
            resolved: buffer(wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC),
            slots: (0..SLOTS).map(slot).collect(),
            oldest: 0,
            recording: None,
            asking: None,
            frame: 0,
            forgotten: 0,
            period: queue.get_timestamp_period(),
        })
    }

    /// Before a frame's commands.
    pub(crate) fn start(&mut self, enc: &mut wgpu::CommandEncoder) {
        self.frame += 1;
        let next = self.in_order().find(|&i| self.is(i, FREE));
        self.recording = next;
        if let Some(i) = next {
            self.slots[i].frame = self.frame;
            enc.write_timestamp(&self.queries, 2 * i as u32);
        }
    }

    /// After them.
    pub(crate) fn stop(&mut self, enc: &mut wgpu::CommandEncoder) {
        if let Some(i) = self.recording.take() {
            enc.write_timestamp(&self.queries, 2 * i as u32 + 1);
            self.slots[i].state.store(DRAWN, Ordering::Release);
        }
        self.asking = self.in_order().find(|&i| self.is(i, DRAWN)).filter(|&i| self.slots[i].frame + LATER <= self.frame);
        if let Some(i) = self.asking {
            let first = 2 * i as u32;
            enc.resolve_query_set(&self.queries, first..first + 2, &self.resolved, 0);
            enc.copy_buffer_to_buffer(&self.resolved, 0, &self.slots[i].buffer, 0, 16);
        }
    }

    /// What there is to do with them once the frame is sent.
    pub(crate) fn times(&mut self) -> Option<Times> {
        let slot = &self.slots[self.asking.take()?];
        slot.state.store(SENT, Ordering::Release);
        Some(Times { buffer: slot.buffer.clone(), state: slot.state.clone() })
    }

    fn in_order(&self) -> impl Iterator<Item = usize> {
        let oldest = self.oldest;
        (0..SLOTS).map(move |i| (oldest + i) % SLOTS)
    }

    fn is(&self, slot: usize, state: u8) -> bool {
        self.slots[slot].state.load(Ordering::Acquire) == state
    }

    /// The frames so far were not like those to come.
    pub(crate) fn forget(&mut self) {
        self.forgotten = self.frame;
    }

    /// The time of a frame that has been drawn, if there is one not read
    /// yet, in milliseconds.
    pub(crate) fn read(&mut self) -> Option<f32> {
        while self.is(self.oldest, HERE) {
            let slot = &self.slots[self.oldest];
            let frame = slot.frame;
            let ticks = slot.buffer.get_mapped_range(..).ok().and_then(|bytes| {
                let at = |i: usize| Some(u64::from_le_bytes(bytes.get(i..i + 8)?.try_into().ok()?));
                at(8)?.checked_sub(at(0)?)
            });
            slot.buffer.unmap();
            slot.state.store(FREE, Ordering::Release);
            self.oldest = (self.oldest + 1) % SLOTS;
            if let (true, Some(ticks)) = (frame > self.forgotten, ticks) {
                return Some(ticks as f32 * self.period / 1e6);
            }
        }
        None
    }
}

/// How much of the screen's resolution there can be, a side.
const STEPS: [f32; 5] = [1.0, 0.875, 0.75, 0.625, MIN_WORLD_SCALE];
/// Frames looked at together.
const WINDOW: u32 = 30;
/// Of a frame's time, what the card may take before there are fewer pixels,
/// and what it should take then.
const FULL: f32 = 0.92;
const EASY: f32 = 0.8;
/// Windows with time to spare before there are more pixels; twice as many
/// each time that was a mistake, up to these.
const CAUTION: u32 = 4;
const MOST_CAUTION: u32 = 64;
/// What a window counts for when all but certain, for one with just some
/// time left: a card with little to do slows down, and seems busy.
const CERTAIN: u32 = 6;

/// Decides the resolution from the card's times.
#[derive(Debug)]
pub(crate) struct Governor {
    /// The most the player wants.
    most: f32,
    /// How long a frame may take, in milliseconds.
    budget: f32,
    /// The place in `STEPS`, times `most`.
    step: usize,
    sum: f32,
    longest: f32,
    frames: u32,
    late: u32,
    spare: u32,
    caution: u32,
    /// Windows since there were more pixels.
    since: u32,
}

impl Governor {
    pub(crate) fn new(most: f32, budget: Duration) -> Governor {
        Governor { most, budget: budget.as_secs_f32() * 1000.0, step: 0, sum: 0.0, longest: 0.0, frames: 0, late: 0, spare: 0, caution: CAUTION, since: u32::MAX }
    }

    pub(crate) fn set_budget(&mut self, budget: Duration) {
        self.budget = budget.as_secs_f32() * 1000.0;
    }

    pub(crate) fn scale(&self) -> f32 {
        self.at(self.step)
    }

    fn at(&self, step: usize) -> f32 {
        (self.most * STEPS[step]).max(MIN_WORLD_SCALE)
    }

    /// The time a frame would take, at the most, at another step.
    fn guess(&self, time: f32, step: usize) -> f32 {
        time * (self.at(step) / self.scale()).powi(2)
    }

    /// Takes the time of a frame; whether the scale changes.
    pub(crate) fn frame(&mut self, ms: f32) -> bool {
        self.sum += ms;
        self.longest = self.longest.max(ms);
        self.frames += 1;
        if self.frames < WINDOW {
            return false;
        }
        // One long frame is something being loaded.
        let time = (self.sum - self.longest) / (WINDOW - 1) as f32;
        (self.sum, self.longest, self.frames) = (0.0, 0.0, 0);
        self.since = self.since.saturating_add(1);
        if time > self.budget * FULL {
            self.spare = 0;
            self.late += 1;
            // Two windows in a row, unless there is no doubt.
            if self.late < 2 && time < self.budget * 1.15 {
                return false;
            }
            return self.fewer(time);
        }
        self.late = 0;
        if self.step == 0 {
            return false;
        }
        self.spare += if self.guess(time, self.step - 1) < self.budget * EASY { CERTAIN } else { 1 };
        if self.spare < self.caution * CERTAIN {
            return false;
        }
        (self.spare, self.since) = (0, 0);
        let before = self.scale();
        self.step -= 1;
        self.scale() != before
    }

    fn fewer(&mut self, time: f32) -> bool {
        self.late = 0;
        self.caution = if self.since < 8 { (self.caution * 2).min(MOST_CAUTION) } else { CAUTION };
        let last = STEPS.len() - 1;
        let down = (self.step + 1).min(last);
        let step = (down..=(self.step + 2).min(last)).find(|&s| self.guess(time, s) < self.budget * EASY).unwrap_or((self.step + 2).min(last));
        let before = self.scale();
        self.step = step;
        self.scale() != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUDGET: Duration = Duration::from_millis(16);

    /// Plays `seconds` at 60 frames per second on a card that takes `fixed`
    /// milliseconds and `pixels` more for the whole screen.
    fn play(g: &mut Governor, seconds: u32, fixed: f32, pixels: f32) -> Vec<f32> {
        let mut scales = vec![g.scale()];
        for _ in 0..seconds * 60 {
            if g.frame(fixed + pixels * g.scale().powi(2)) {
                scales.push(g.scale());
            }
        }
        scales
    }

    #[test]
    fn a_card_that_can_draws_everything() {
        let mut g = Governor::new(1.0, BUDGET);
        assert_eq!(play(&mut g, 60, 2.0, 12.0), [1.0]);
        // Even if a frame now and then is long.
        for i in 0..600 {
            assert!(!g.frame(if i % 40 == 0 { 90.0 } else { 13.0 }));
        }
    }

    #[test]
    fn a_weak_card_gets_fewer_pixels_in_a_second_and_keeps_them() {
        let mut g = Governor::new(1.0, BUDGET);
        let mut first = play(&mut g, 2, 3.0, 24.0);
        assert_eq!(first.pop(), Some(0.625));
        // 12.4 ms: there is no room for more, and it does not go up and down.
        let changes = play(&mut g, 300, 3.0, 24.0).len() - 1;
        assert!(changes <= 12, "{changes} changes in five minutes");
        assert!(g.scale() <= 0.75);
    }

    #[test]
    fn the_pixels_come_back_when_the_horde_has_gone() {
        let mut g = Governor::new(1.0, BUDGET);
        play(&mut g, 5, 10.0, 20.0);
        assert_eq!(g.scale(), MIN_WORLD_SCALE);
        play(&mut g, 20, 2.0, 8.0);
        assert_eq!(g.scale(), 1.0);
    }

    #[test]
    fn a_card_that_slows_down_when_idle_still_gets_them_back() {
        let mut g = Governor::new(1.0, BUDGET);
        play(&mut g, 5, 10.0, 20.0);
        for _ in 0..60 * 60 {
            g.frame(13.0);
        }
        assert_eq!(g.scale(), 1.0);
    }

    #[test]
    fn it_never_leaves_what_the_player_chose() {
        let mut g = Governor::new(0.75, BUDGET);
        assert_eq!(g.scale(), 0.75);
        play(&mut g, 10, 3.0, 90.0);
        assert_eq!(g.scale(), MIN_WORLD_SCALE);
        play(&mut g, 60, 1.0, 1.0);
        assert_eq!(g.scale(), 0.75);
        // Nothing to gain: no change is reported.
        let mut g = Governor::new(MIN_WORLD_SCALE, BUDGET);
        assert_eq!(play(&mut g, 10, 3.0, 90.0), [MIN_WORLD_SCALE]);
    }
}
