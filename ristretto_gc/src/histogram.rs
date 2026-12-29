//! Allocation-free atomic log-linear latency histogram for GC phase and stall telemetry.
//!
//! Uses 100 fixed buckets (4 linear sub-buckets per power-of-two octave starting at 64 ns)
//! covering `[0 ns, 4.29 s]` with `< 12.5%` relative bucket error plus an overflow bucket,
//! requiring zero heap allocation and a single branchless `leading_zeros()` index computation.

use portable_atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// Number of fixed log-linear histogram buckets (`4` base linear buckets + `23 * 4` octave buckets + `1` overflow + `3` spare).
const NUM_BUCKETS: usize = 100;
const OVERFLOW_BUCKET: usize = NUM_BUCKETS - 1;
const BASE_LINEAR_LIMIT: u64 = 256;

/// Point-in-time percentile summary of a `LatencyHistogram`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct LatencyHistogramSnapshot {
    /// Total number of recorded samples (including clockless hosts).
    pub count: u64,
    /// Cumulative latency in nanoseconds across all timed samples.
    pub total_ns: u64,
    /// Minimum observed latency in nanoseconds (`0` if empty).
    pub min_ns: u64,
    /// 50th percentile (median) latency in nanoseconds.
    pub p50_ns: u64,
    /// 95th percentile latency in nanoseconds.
    pub p95_ns: u64,
    /// 99th percentile latency in nanoseconds.
    pub p99_ns: u64,
    /// 99.9th percentile latency in nanoseconds.
    pub p999_ns: u64,
    /// 99.99th percentile latency in nanoseconds.
    pub p9999_ns: u64,
    /// Maximum observed latency in nanoseconds.
    pub max_ns: u64,
}

/// Wait-free, allocation-free atomic latency histogram.
#[derive(Debug)]
pub(crate) struct LatencyHistogram {
    count: AtomicU64,
    timed_count: AtomicU64,
    total_ns: AtomicU64,
    min_ns: AtomicU64,
    max_ns: AtomicU64,
    buckets: [AtomicU64; NUM_BUCKETS],
}

impl Default for LatencyHistogram {
    fn default() -> Self {
        Self::new()
    }
}

impl LatencyHistogram {
    /// Creates an empty histogram with all buckets initialized to zero.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            count: AtomicU64::new(0),
            timed_count: AtomicU64::new(0),
            total_ns: AtomicU64::new(0),
            min_ns: AtomicU64::new(u64::MAX),
            max_ns: AtomicU64::new(0),
            buckets: std::array::from_fn(|_| AtomicU64::new(0)),
        }
    }

    /// Maps a nanosecond sample to its log-linear bucket index in `0..NUM_BUCKETS`.
    #[inline]
    #[must_use]
    pub(crate) fn bucket_index(ns: u64) -> usize {
        if ns < BASE_LINEAR_LIMIT {
            return usize::try_from(ns >> 6).unwrap_or(0);
        }
        let msb = ns.ilog2();
        // `ns >= 256` guarantees `msb >= 8`.
        let octave = usize::try_from(msb - 8).unwrap_or(0);
        let sub = usize::try_from((ns >> (msb - 2)) & 0b11).unwrap_or(0);
        4usize
            .saturating_add(octave.saturating_mul(4))
            .saturating_add(sub)
            .min(OVERFLOW_BUCKET)
    }

    /// Returns the inclusive upper latency bound (ns) represented by `bucket_idx`, clamped to `max_ns`.
    #[inline]
    #[must_use]
    fn bucket_upper_ns(bucket_idx: usize, max_ns: u64) -> u64 {
        let raw = if bucket_idx < 4 {
            ((bucket_idx as u64) + 1).saturating_mul(64)
        } else if bucket_idx < OVERFLOW_BUCKET {
            let rel = bucket_idx - 4;
            let octave = u32::try_from(rel / 4).unwrap_or(0);
            let sub = (rel % 4) as u64;
            let base = BASE_LINEAR_LIMIT.checked_shl(octave).unwrap_or(u64::MAX);
            let step = 64u64.checked_shl(octave).unwrap_or(u64::MAX);
            base.saturating_add((sub + 1).saturating_mul(step))
        } else {
            max_ns
        };
        raw.min(max_ns)
    }

    /// Records a single sample in nanoseconds (wait-free).
    #[inline]
    pub(crate) fn record_ns(&self, ns: u64) {
        self.count.fetch_add(1, Ordering::Relaxed);
        self.timed_count.fetch_add(1, Ordering::Relaxed);
        self.total_ns.fetch_add(ns, Ordering::Relaxed);
        self.min_ns.fetch_min(ns, Ordering::Relaxed);
        self.max_ns.fetch_max(ns, Ordering::Relaxed);
        let idx = Self::bucket_index(ns);
        if let Some(slot) = self.buckets.get(idx) {
            slot.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Records an optional [`Duration`] (increments count even on clockless bare wasm).
    #[inline]
    pub(crate) fn record_duration(&self, duration: Option<Duration>) {
        if let Some(d) = duration {
            let ns = u64::try_from(d.as_nanos()).unwrap_or(u64::MAX);
            self.record_ns(ns);
        } else {
            self.count.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Computes a consistent point-in-time percentile snapshot.
    #[must_use]
    pub(crate) fn snapshot(&self) -> LatencyHistogramSnapshot {
        let count = self.count.load(Ordering::Relaxed);
        let timed = self.timed_count.load(Ordering::Relaxed);
        if timed == 0 {
            return LatencyHistogramSnapshot {
                count,
                ..LatencyHistogramSnapshot::default()
            };
        }
        let total_ns = self.total_ns.load(Ordering::Relaxed);
        let raw_min = self.min_ns.load(Ordering::Relaxed);
        let min_ns = if raw_min == u64::MAX { 0 } else { raw_min };
        let max_ns = self.max_ns.load(Ordering::Relaxed);

        let mut bucket_counts = [0u64; NUM_BUCKETS];
        let mut observed_total = 0u64;
        for (dst, src) in bucket_counts.iter_mut().zip(self.buckets.iter()) {
            let c = src.load(Ordering::Relaxed);
            *dst = c;
            observed_total = observed_total.saturating_add(c);
        }
        if observed_total == 0 {
            return LatencyHistogramSnapshot {
                count,
                total_ns,
                min_ns,
                p50_ns: max_ns,
                p95_ns: max_ns,
                p99_ns: max_ns,
                p999_ns: max_ns,
                p9999_ns: max_ns,
                max_ns,
            };
        }

        let quantile = |num: u64, den: u64| -> u64 {
            // Rank in `1..=observed_total` (ceiling).
            let rank = observed_total.saturating_mul(num).saturating_add(den - 1) / den;
            let target = rank.max(1);
            let mut acc = 0u64;
            for (idx, &c) in bucket_counts.iter().enumerate() {
                acc = acc.saturating_add(c);
                if acc >= target {
                    return Self::bucket_upper_ns(idx, max_ns).max(min_ns);
                }
            }
            max_ns
        };

        LatencyHistogramSnapshot {
            count,
            total_ns,
            min_ns,
            p50_ns: quantile(50, 100),
            p95_ns: quantile(95, 100),
            p99_ns: quantile(99, 100),
            p999_ns: quantile(999, 1_000),
            p9999_ns: quantile(9_999, 10_000),
            max_ns,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_mapping_is_monotonic_across_entire_range() {
        let samples = [
            0u64,
            1,
            63,
            64,
            127,
            255,
            256,
            319,
            320,
            511,
            512,
            1_000,
            10_000,
            100_000,
            1_000_000,
            100_000_000,
            4_000_000_000,
            100_000_000_000,
        ];
        let mut prev = 0usize;
        for &ns in &samples {
            let idx = LatencyHistogram::bucket_index(ns);
            assert!(idx < NUM_BUCKETS);
            assert!(idx >= prev, "bucket index decreased at {ns} ns");
            prev = idx;
        }
        assert_eq!(
            LatencyHistogram::bucket_index(100_000_000_000),
            OVERFLOW_BUCKET
        );
    }

    #[test]
    fn percentiles_track_known_distribution_within_bucket_tolerance() {
        let hist = LatencyHistogram::new();
        // 990 fast samples at 1_000 ns (1 us), 9 samples at 100_000 ns (100 us), 1 outlier at 10_000_000 ns (10 ms).
        for _ in 0..990 {
            hist.record_ns(1_000);
        }
        for _ in 0..9 {
            hist.record_ns(100_000);
        }
        hist.record_ns(10_000_000);

        let snap = hist.snapshot();
        assert_eq!(snap.count, 1_000);
        assert_eq!(snap.min_ns, 1_000);
        assert_eq!(snap.max_ns, 10_000_000);
        assert!(snap.p50_ns >= 1_000 && snap.p50_ns <= 1_280);
        assert!(snap.p95_ns >= 1_000 && snap.p95_ns <= 1_280);
        assert!(snap.p99_ns >= 1_000 && snap.p99_ns <= 1_280);
        assert!(snap.p999_ns >= 98_304 && snap.p999_ns <= 131_072);
        assert_eq!(snap.p9999_ns, 10_000_000);
    }

    #[test]
    fn clockless_samples_increment_count_without_fabricating_durations() {
        let hist = LatencyHistogram::new();
        hist.record_duration(None);
        hist.record_duration(None);
        let snap = hist.snapshot();
        assert_eq!(snap.count, 2);
        assert_eq!(snap.max_ns, 0);
        assert_eq!(snap.p99_ns, 0);
        hist.record_duration(Some(Duration::from_nanos(120)));
        assert_eq!(hist.snapshot().count, 3);
        assert_eq!(hist.snapshot().max_ns, 120);
    }

    #[test]
    fn overflow_bucket_and_empty_buckets_snapshot_paths() {
        // Overflow bucket upper bound returns max_ns directly.
        let hist = LatencyHistogram::new();
        hist.record_ns(100_000_000_000);
        let snap = hist.snapshot();
        assert_eq!(snap.count, 1);
        assert_eq!(snap.max_ns, 100_000_000_000);
        assert_eq!(snap.p99_ns, 100_000_000_000);

        // Simulate concurrent snapshot where `timed_count` incremented before bucket slot update.
        let racing = LatencyHistogram::new();
        racing.count.store(1, Ordering::Relaxed);
        racing.timed_count.store(1, Ordering::Relaxed);
        racing.total_ns.store(500, Ordering::Relaxed);
        racing.min_ns.store(500, Ordering::Relaxed);
        racing.max_ns.store(500, Ordering::Relaxed);
        let snap = racing.snapshot();
        assert_eq!(snap.count, 1);
        assert_eq!(snap.total_ns, 500);
        assert_eq!(snap.min_ns, 500);
        assert_eq!(snap.p50_ns, 500);
        assert_eq!(snap.p9999_ns, 500);
    }
}
