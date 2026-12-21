//! Drift-compensated 20 ms frame pacer and jitter statistics tracker.

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::time::Duration;
use tokio::time::{Instant, Interval, MissedTickBehavior};

/// Standard Discord Voice frame duration (20 ms = 50 frames/sec).
pub const FRAME_DURATION: Duration = Duration::from_millis(20);
/// Default sliding-window size for percentile calculation (1 minute of 20 ms frames).
pub const DEFAULT_JITTER_WINDOW: usize = 3_000;

/// Snapshot of frame pacing and jitter metrics usable by live players and `cinder bench`.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
pub struct FrameJitterStats {
    pub avg_us: f64,
    pub p50_us: u64,
    pub p95_us: u64,
    pub p99_us: u64,
    pub max_us: u64,
    pub sent: u64,
    pub nulled: u64,
    pub deficit: i64,
}

/// Bounded-memory tracker for frame pacing jitter and send/null/deficit counters.
#[derive(Debug, Clone)]
pub struct JitterTracker {
    samples_us: VecDeque<u64>,
    capacity: usize,
    total_samples: u64,
    sum_us: u128,
    max_us: u64,
    sent: u64,
    nulled: u64,
    expected: u64,
}

impl Default for JitterTracker {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_JITTER_WINDOW)
    }
}

impl JitterTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            samples_us: VecDeque::with_capacity(cap),
            capacity: cap,
            total_samples: 0,
            sum_us: 0,
            max_us: 0,
            sent: 0,
            nulled: 0,
            expected: 0,
        }
    }

    /// Records a single tick jitter sample (microseconds).
    pub fn record_jitter(&mut self, jitter_us: u64) {
        if self.samples_us.len() == self.capacity {
            self.samples_us.pop_front();
        }
        self.samples_us.push_back(jitter_us);
        self.total_samples = self.total_samples.saturating_add(1);
        self.sum_us = self.sum_us.saturating_add(jitter_us as u128);
        if jitter_us > self.max_us {
            self.max_us = jitter_us;
        }
    }

    /// Records a successfully sent frame along with its pacing jitter.
    pub fn record_sent(&mut self, jitter_us: u64) {
        self.record_jitter(jitter_us);
        self.sent = self.sent.saturating_add(1);
        self.expected = self.expected.saturating_add(1);
    }

    /// Records a missed/nulled frame (no audio data available at tick deadline).
    pub fn record_nulled(&mut self) {
        self.nulled = self.nulled.saturating_add(1);
        self.expected = self.expected.saturating_add(1);
    }

    /// Explicitly updates the expected frame count (for deficit calculation).
    pub fn set_expected(&mut self, expected: u64) {
        self.expected = expected;
    }

    /// Returns a point-in-time snapshot of all jitter metrics.
    pub fn snapshot(&self) -> FrameJitterStats {
        let avg_us = if self.total_samples == 0 {
            0.0
        } else {
            self.sum_us as f64 / self.total_samples as f64
        };

        let (p50_us, p95_us, p99_us) = if self.samples_us.is_empty() {
            (0, 0, 0)
        } else {
            let mut sorted: Vec<u64> = self.samples_us.iter().copied().collect();
            sorted.sort_unstable();
            (
                percentile(&sorted, 50.0),
                percentile(&sorted, 95.0),
                percentile(&sorted, 99.0),
            )
        };

        let deficit = (self.expected as i128 - (self.sent + self.nulled) as i128) as i64;

        FrameJitterStats {
            avg_us,
            p50_us,
            p95_us,
            p99_us,
            max_us: self.max_us,
            sent: self.sent,
            nulled: self.nulled,
            deficit,
        }
    }

    pub fn reset(&mut self) {
        self.samples_us.clear();
        self.total_samples = 0;
        self.sum_us = 0;
        self.max_us = 0;
        self.sent = 0;
        self.nulled = 0;
        self.expected = 0;
    }
}

fn percentile(sorted: &[u64], pct: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = ((pct / 100.0) * (sorted.len() - 1) as f64).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

/// Drift-compensated async frame pacer using `tokio::time::Interval` (`MissedTickBehavior::Delay`)
/// paired with monotonic `Instant` target tracking.
pub struct FramePacer {
    interval: Interval,
    frame_duration: Duration,
    next_deadline: Instant,
    started: bool,
    tracker: JitterTracker,
}

impl Default for FramePacer {
    fn default() -> Self {
        Self::new()
    }
}

impl FramePacer {
    /// Creates a 20 ms frame pacer.
    pub fn new() -> Self {
        Self::with_interval(FRAME_DURATION)
    }

    /// Creates a frame pacer with a custom tick interval.
    pub fn with_interval(frame_duration: Duration) -> Self {
        let now = Instant::now();
        let mut interval = tokio::time::interval_at(now + frame_duration, frame_duration);
        interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
        Self {
            interval,
            frame_duration,
            next_deadline: now + frame_duration,
            started: false,
            tracker: JitterTracker::new(),
        }
    }

    /// Waits until the next frame boundary and returns the measured absolute jitter in microseconds.
    pub async fn tick(&mut self) -> u64 {
        if !self.started {
            self.started = true;
            self.next_deadline = Instant::now() + self.frame_duration;
            self.interval.reset();
        }

        self.interval.tick().await;
        let now = Instant::now();
        let jitter_us = if now >= self.next_deadline {
            (now - self.next_deadline).as_micros() as u64
        } else {
            (self.next_deadline - now).as_micros() as u64
        };

        // Drift-compensate: advance target deadline monotonically, or re-sync if delayed past 1 frame.
        let proposed = self.next_deadline + self.frame_duration;
        self.next_deadline = if now > proposed {
            now + self.frame_duration
        } else {
            proposed
        };

        jitter_us
    }

    /// Waits for the next tick, records a sent frame, and returns jitter in microseconds.
    pub async fn tick_sent(&mut self) -> u64 {
        let jitter_us = self.tick().await;
        self.tracker.record_sent(jitter_us);
        jitter_us
    }

    /// Marks the current tick as sent with an externally measured jitter value.
    pub fn mark_sent(&mut self, jitter_us: u64) {
        self.tracker.record_sent(jitter_us);
    }

    /// Marks the current tick as nulled (no frame produced).
    pub fn mark_nulled(&mut self) {
        self.tracker.record_nulled();
    }

    pub fn tracker(&self) -> &JitterTracker {
        &self.tracker
    }

    pub fn tracker_mut(&mut self) -> &mut JitterTracker {
        &mut self.tracker
    }

    pub fn stats(&self) -> FrameJitterStats {
        self.tracker.snapshot()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jitter_tracker_stats_and_percentiles() {
        let mut t = JitterTracker::with_capacity(100);
        for v in 1..=100u64 {
            t.record_sent(v * 10);
        }
        t.record_nulled();
        t.set_expected(105);

        let s = t.snapshot();
        assert_eq!(s.sent, 100);
        assert_eq!(s.nulled, 1);
        assert_eq!(s.deficit, 4);
        assert_eq!(s.max_us, 1000);
        assert!((s.avg_us - 505.0).abs() < 1e-6);
        assert!(s.p50_us >= 490 && s.p50_us <= 520);
        assert!(s.p95_us >= 940 && s.p95_us <= 960);
        assert!(s.p99_us >= 980 && s.p99_us <= 1000);
    }

    #[test]
    fn jitter_tracker_window_is_bounded() {
        let mut t = JitterTracker::with_capacity(4);
        for v in [10, 20, 30, 40, 100] {
            t.record_sent(v);
        }
        let s = t.snapshot();
        assert_eq!(s.sent, 5);
        assert_eq!(s.max_us, 100);
        assert!((s.avg_us - 40.0).abs() < 1e-6);
    }

    #[tokio::test]
    async fn frame_pacer_ticks_and_tracks_stats() {
        let mut pacer = FramePacer::with_interval(Duration::from_millis(5));
        for _ in 0..3 {
            let _ = pacer.tick_sent().await;
        }
        let stats = pacer.stats();
        assert_eq!(stats.sent, 3);
        assert_eq!(stats.nulled, 0);
        assert_eq!(stats.deficit, 0);
    }
}
