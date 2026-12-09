//! Receive statistics for one video stream.
//!
//! The bridge feeds every accepted frame in and snapshots the counters every
//! couple of seconds as `FeedbackBody::Stats`, which is the signal a future
//! adaptive bitrate will read. `now` is a parameter so the math is testable
//! without sleeping.

use std::time::{Duration, Instant};

/// How far ahead a frame may be before it stops looking like loss and starts
/// looking like a new stream (reconnect, resync): gaps at or above this
/// reset the expectation instead of counting drops.
const MAX_COUNTED_GAP: u32 = 1024;

/// Rates and totals for one interval.
#[derive(Clone, Debug, PartialEq)]
pub struct StreamSnapshot {
    pub fps: f32,
    pub bitrate_bps: u64,
    pub dropped: u32,
}

/// Counters for frames accepted since the last reset.
#[derive(Clone, Debug)]
pub struct StreamStats {
    frames: u64,
    bytes: u64,
    dropped: u32,
    /// When the current interval started; `None` until the first frame.
    start: Option<Instant>,
    /// Next `frame_id` the agent was expected to send.
    expected_frame_id: Option<u32>,
}

impl StreamStats {
    pub fn new() -> Self {
        Self {
            frames: 0,
            bytes: 0,
            dropped: 0,
            start: None,
            expected_frame_id: None,
        }
    }

    /// Record an accepted frame. Gaps in `frame_id` count as dropped: the
    /// agent numbered them and we never saw them.
    pub fn observe(&mut self, frame_id: u32, payload_len: usize, now: Instant) {
        if self.start.is_none() {
            self.start = Some(now);
        }
        match self.expected_frame_id {
            None => {}
            Some(expected) => {
                let delta = frame_id.wrapping_sub(expected);
                if delta != 0 && delta < MAX_COUNTED_GAP {
                    // Frames `expected..frame_id` never arrived.
                    self.dropped += delta;
                }
                // A huge jump (or a replay) is a resync, not mass loss:
                // adopt the new numbering without counting.
            }
        }
        self.expected_frame_id = Some(frame_id.wrapping_add(1));
        self.frames += 1;
        self.bytes += payload_len as u64;
    }

    /// Rates since the first observation after the last reset, then restart
    /// the interval. `None` before any frame.
    pub fn snapshot_and_reset(&mut self, now: Instant) -> Option<StreamSnapshot> {
        let start = self.start?;
        let elapsed = now.saturating_duration_since(start);
        let snapshot = StreamSnapshot {
            fps: rate(self.frames, elapsed),
            bitrate_bps: rate(self.bytes.saturating_mul(8), elapsed) as u64,
            dropped: self.dropped,
        };
        self.frames = 0;
        self.bytes = 0;
        self.dropped = 0;
        self.start = None;
        // Keep the numbering: a reset is about time, not about the stream.
        Some(snapshot)
    }
}

impl Default for StreamStats {
    fn default() -> Self {
        Self::new()
    }
}

fn rate(count: u64, elapsed: Duration) -> f32 {
    let secs = elapsed.as_secs_f32();
    if secs <= 0.0 {
        0.0
    } else {
        count as f32 / secs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t0() -> Instant {
        Instant::now()
    }

    #[test]
    fn empty_stats_have_no_snapshot() {
        let mut stats = StreamStats::new();
        assert_eq!(stats.snapshot_and_reset(t0()), None);
    }

    #[test]
    fn rates_follow_frames_and_bytes_over_time() {
        let mut stats = StreamStats::new();
        let start = t0();
        for id in 0..10 {
            stats.observe(id, 1000, start);
        }
        let snapshot = stats
            .snapshot_and_reset(start + Duration::from_secs(2))
            .unwrap();
        assert_eq!(snapshot.fps, 5.0);
        // 10 frames * 1000 bytes * 8 bits / 2 s.
        assert_eq!(snapshot.bitrate_bps, 40_000);
        assert_eq!(snapshot.dropped, 0);

        // The reset restarts the interval but keeps the numbering.
        stats.observe(10, 500, start + Duration::from_secs(2));
        let snapshot = stats
            .snapshot_and_reset(start + Duration::from_secs(3))
            .unwrap();
        assert_eq!(snapshot.fps, 1.0);
        assert_eq!(snapshot.dropped, 0);
    }

    #[test]
    fn gaps_in_frame_ids_count_as_dropped() {
        let mut stats = StreamStats::new();
        let start = t0();
        stats.observe(0, 10, start);
        stats.observe(1, 10, start);
        // Frames 2 and 3 never arrived.
        stats.observe(4, 10, start);
        let snapshot = stats
            .snapshot_and_reset(start + Duration::from_secs(1))
            .unwrap();
        assert_eq!(snapshot.dropped, 2);
        assert_eq!(snapshot.fps, 3.0);
    }

    #[test]
    fn a_huge_jump_resyncs_instead_of_counting_mass_loss() {
        let mut stats = StreamStats::new();
        let start = t0();
        stats.observe(0, 10, start);
        // A reconnect restarts the numbering far away.
        stats.observe(1_000_000, 10, start);
        stats.observe(1_000_001, 10, start);
        let snapshot = stats
            .snapshot_and_reset(start + Duration::from_secs(1))
            .unwrap();
        assert_eq!(snapshot.dropped, 0);
        assert_eq!(snapshot.fps, 3.0);
    }

    #[test]
    fn a_replayed_frame_resyncs() {
        let mut stats = StreamStats::new();
        let start = t0();
        stats.observe(5, 10, start);
        stats.observe(6, 10, start);
        // An old duplicate arrives late.
        stats.observe(5, 10, start);
        let snapshot = stats
            .snapshot_and_reset(start + Duration::from_secs(1))
            .unwrap();
        assert_eq!(snapshot.dropped, 0);
    }

    #[test]
    fn zero_elapsed_reports_zero_rates() {
        let mut stats = StreamStats::new();
        let start = t0();
        stats.observe(0, 100, start);
        let snapshot = stats.snapshot_and_reset(start).unwrap();
        assert_eq!(snapshot.fps, 0.0);
        assert_eq!(snapshot.bitrate_bps, 0);
    }
}
