//! End-to-end input latency measurement.
//!
//! The phone stamps every reverse-HID event with its monotonic clock (`elapsedRealtime`, µs) at the
//! moment the app hands it to the transport. The PC records the time right after the event has
//! been injected into Windows. The two clocks are related through NTP-style four-timestamp PINGs:
//!
//! ```text
//! PC t1 ──PING──▶ phone t2      offset = ((t2 - t1) + (t3 - t4)) / 2   (phone - PC)
//! PC t4 ◀──PONG── phone t3      rtt    = (t4 - t1) - (t3 - t2)
//! ```
//!
//! Only the sample with the smallest RTT in a short sliding window is trusted (queueing delay
//! inflates RTT and skews the offset), so the offset error is bounded by half of that minimum RTT
//! (`error_bound_us`). The window is short enough that oscillator drift stays negligible.

use std::collections::VecDeque;
use std::sync::OnceLock;
use std::time::Instant;

/// Monotonic microseconds since the first call in this process (the PC's clock for PING and stats).
pub fn mono_us() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_micros() as u64
}

const CLOCK_WINDOW: usize = 16;
const STATS_WINDOW: usize = 4096;
/// Samples outside this range are clock-sync glitches, not latency.
const MAX_PLAUSIBLE_US: i64 = 2_000_000;

#[derive(Clone, Copy, Debug)]
struct ClockSample {
    rtt_us: i64,
    offset_us: i64,
}

#[derive(Default)]
pub struct ClockSync {
    samples: VecDeque<ClockSample>,
}

impl ClockSync {
    /// Adds one PING/PONG exchange: `t1`, `t4` on the PC clock, `t2`, `t3` on the phone clock.
    pub fn add(&mut self, t1: u64, t2: u64, t3: u64, t4: u64) {
        let (t1, t2, t3, t4) = (t1 as i64, t2 as i64, t3 as i64, t4 as i64);
        let rtt = (t4 - t1) - (t3 - t2);
        if rtt < 0 || t4 < t1 || t3 < t2 {
            return;
        }
        let offset = ((t2 - t1) + (t3 - t4)) / 2;
        if self.samples.len() == CLOCK_WINDOW {
            self.samples.pop_front();
        }
        self.samples.push_back(ClockSample { rtt_us: rtt, offset_us: offset });
    }

    fn best(&self) -> Option<ClockSample> {
        self.samples.iter().copied().min_by_key(|s| s.rtt_us)
    }

    /// Phone clock minus PC clock, from the lowest-RTT exchange in the window.
    pub fn offset_us(&self) -> Option<i64> {
        self.best().map(|s| s.offset_us)
    }

    /// Worst-case error of [`offset_us`](Self::offset_us): half of the smallest RTT.
    pub fn error_bound_us(&self) -> Option<i64> {
        self.best().map(|s| s.rtt_us / 2)
    }

    pub fn last_rtt_us(&self) -> Option<i64> {
        self.samples.back().map(|s| s.rtt_us)
    }

    /// Converts a phone timestamp to the PC clock.
    pub fn phone_to_pc(&self, phone_us: u64) -> Option<i64> {
        self.offset_us().map(|o| phone_us as i64 - o)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LatencySummary {
    pub count: usize,
    pub p50_us: u32,
    pub p90_us: u32,
    pub p99_us: u32,
    pub max_us: u32,
}

/// Sliding window of latency samples with percentile queries.
#[derive(Default)]
pub struct LatencyStats {
    samples: VecDeque<u32>,
    total: u64,
}

impl LatencyStats {
    pub fn record(&mut self, us: u32) {
        if self.samples.len() == STATS_WINDOW {
            self.samples.pop_front();
        }
        self.samples.push_back(us);
        self.total += 1;
    }

    /// Records `pc_done_us - phone_send_us` if the clocks are synchronised and the value is plausible.
    /// Small negative values (within the sync error bound) are clamped to 0.
    pub fn record_event(&mut self, clock: &ClockSync, phone_send_us: u64, pc_done_us: u64) -> Option<u32> {
        let sent_pc = clock.phone_to_pc(phone_send_us)?;
        let lat = pc_done_us as i64 - sent_pc;
        let bound = clock.error_bound_us().unwrap_or(0);
        if lat < -bound || lat > MAX_PLAUSIBLE_US {
            return None;
        }
        let us = lat.max(0) as u32;
        self.record(us);
        Some(us)
    }

    pub fn total(&self) -> u64 {
        self.total
    }

    pub fn clear(&mut self) {
        self.samples.clear();
    }

    pub fn samples(&self) -> impl Iterator<Item = u32> + '_ {
        self.samples.iter().copied()
    }

    pub fn summary(&self) -> LatencySummary {
        if self.samples.is_empty() {
            return LatencySummary::default();
        }
        let mut v: Vec<u32> = self.samples.iter().copied().collect();
        v.sort_unstable();
        // Nearest-rank percentile.
        let pick = |p: f64| v[((p * v.len() as f64).ceil() as usize).clamp(1, v.len()) - 1];
        LatencySummary {
            count: v.len(),
            p50_us: pick(0.50),
            p90_us: pick(0.90),
            p99_us: pick(0.99),
            max_us: *v.last().unwrap_or(&0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Phone clock = PC clock + 5 s; uplink/downlink delays vary; the min-RTT sample is symmetric.
    #[test]
    fn clock_sync_picks_min_rtt_sample() {
        let offset = 5_000_000i64;
        let mut c = ClockSync::default();
        let mut t = 1_000_000i64;
        for (up, proc_, down) in [(9_000, 100, 1_000), (800, 50, 800), (3_000, 80, 12_000), (2_000, 60, 500)] {
            let t1 = t;
            let t2 = t1 + up + offset;
            let t3 = t2 + proc_;
            let t4 = t3 - offset + down;
            c.add(t1 as u64, t2 as u64, t3 as u64, t4 as u64);
            t += 1_000_000;
        }
        assert_eq!(c.offset_us(), Some(offset));
        assert_eq!(c.error_bound_us(), Some(800));
        assert_eq!(c.phone_to_pc((offset + 42) as u64), Some(42));
    }

    #[test]
    fn asymmetric_path_error_stays_within_bound() {
        let offset = -3_000_000i64 + 7;
        let mut c = ClockSync::default();
        // Worst case: all delay on one leg.
        let (t1, up, down) = (10_000_000i64, 4_000i64, 0i64);
        let t2 = t1 + up + offset;
        let t3 = t2 + 10;
        let t4 = t3 - offset + down;
        c.add(t1 as u64, t2 as u64, t3 as u64, t4 as u64);
        let err = (c.offset_us().unwrap() - offset).abs();
        assert!(err <= c.error_bound_us().unwrap(), "err {err}");
    }

    #[test]
    fn invalid_exchanges_are_ignored() {
        let mut c = ClockSync::default();
        c.add(100, 50, 40, 200); // t3 < t2
        c.add(100, 0, 1_000, 150); // negative RTT
        assert_eq!(c.offset_us(), None);
    }

    #[test]
    fn percentiles_use_nearest_rank() {
        let mut s = LatencyStats::default();
        for v in 1..=100u32 {
            s.record(v * 10);
        }
        let m = s.summary();
        assert_eq!((m.count, m.p50_us, m.p90_us, m.p99_us, m.max_us), (100, 500, 900, 990, 1000));
    }

    #[test]
    fn records_events_against_synced_clock() {
        let mut c = ClockSync::default();
        c.add(1_000, 1_001_000, 1_001_100, 1_100); // offset 1_000_000, rtt 0
        let mut s = LatencyStats::default();
        assert_eq!(s.record_event(&c, 1_002_000, 5_500), Some(3_500));
        assert_eq!(s.record_event(&c, 1_002_000, 1_000), None, "event before it was sent");
        assert_eq!(s.record_event(&c, 1_002_000, 9_000_000), None, "implausibly late");
        assert_eq!(s.summary().count, 1);
        assert!(LatencyStats::default().record_event(&ClockSync::default(), 1, 2).is_none());
    }
}
