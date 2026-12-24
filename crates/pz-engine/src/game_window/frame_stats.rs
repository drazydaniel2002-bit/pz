//! Frames per second as the player sees them: how many the engine draws,
//! how many reach the screen (frame generation adds to those) and how long
//! the slowest ones take, which is what is felt as lag.
use std::time::{Duration, Instant};

/// Frame times kept for the summary: over two hours at 144 per second.
const KEPT: usize = 1 << 20;

pub(super) struct FrameStats {
    since: Instant,
    /// Frames of the running second, in milliseconds.
    second: Vec<f32>,
    all: Vec<f32>,
    shown: u64,
}

/// One second, or a whole session.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Rates {
    pub drawn: f32,
    pub shown: f32,
    /// The time 99 of every 100 frames stay under.
    pub slowest_ms: f32,
}

impl std::fmt::Display for Rates {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:.0} FPS", self.shown)?;
        if self.shown > self.drawn * 1.05 {
            write!(f, " ({:.0} drawn)", self.drawn)?;
        }
        write!(f, ", 1% low {:.0} FPS", 1000.0 / self.slowest_ms.max(0.001))
    }
}

/// The value 99 % of `ms` do not pass.
fn slowest(ms: &[f32]) -> f32 {
    let mut sorted = ms.to_vec();
    sorted.sort_by(f32::total_cmp);
    sorted.get((sorted.len() * 99).div_ceil(100).saturating_sub(1)).copied().unwrap_or(0.0)
}

impl FrameStats {
    pub(super) fn new(now: Instant) -> Self {
        Self { since: now, second: Vec::new(), all: Vec::new(), shown: 0 }
    }

    /// Counts a frame that took `dt`; `shown` is the running count of
    /// images on the screen. The last second's rates once it is over.
    pub(super) fn frame(&mut self, now: Instant, dt: Duration, shown: u64) -> Option<Rates> {
        let ms = dt.as_secs_f32() * 1000.0;
        self.second.push(ms);
        if self.all.len() < KEPT {
            self.all.push(ms);
        }
        let elapsed = now.saturating_duration_since(self.since).as_secs_f32();
        if elapsed < 1.0 {
            return None;
        }
        let rates = Rates {
            drawn: self.second.len() as f32 / elapsed,
            shown: shown.saturating_sub(self.shown) as f32 / elapsed,
            slowest_ms: slowest(&self.second),
        };
        self.since = now;
        self.second.clear();
        self.shown = shown;
        Some(rates)
    }

    /// The session so far: frames, mean and slowest times.
    pub(super) fn summary(&self) -> Option<String> {
        let total: f32 = self.all.iter().sum();
        (self.all.len() > 1 && total > 0.0).then(|| {
            format!(
                "{} frames, {:.1} drawn per second, 1% low {:.1}",
                self.all.len(),
                self.all.len() as f32 * 1000.0 / total,
                1000.0 / slowest(&self.all).max(0.001)
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates_come_once_a_second_and_count_generated_images() {
        let start = Instant::now();
        let mut s = FrameStats::new(start);
        let mut got = Vec::new();
        for i in 1..=120u64 {
            let ms = Duration::from_micros(16_667);
            if let Some(r) = s.frame(start + ms * i as u32, ms, i * 2) {
                got.push(r);
            }
        }
        assert_eq!(got.len(), 2);
        assert!((got[0].drawn - 60.0).abs() < 0.5 && (got[0].shown - 120.0).abs() < 0.5, "{:?}", got[0]);
        assert_eq!(got[0].to_string(), "120 FPS (60 drawn), 1% low 60 FPS");
    }

    #[test]
    fn a_stall_shows_in_the_slowest_frames() {
        let mut ms = vec![10.0; 98];
        ms.extend([100.0, 100.0]);
        assert_eq!(slowest(&ms), 100.0);
        assert_eq!(slowest(&[10.0; 100]), 10.0);
        assert_eq!(slowest(&[]), 0.0);
    }
}
