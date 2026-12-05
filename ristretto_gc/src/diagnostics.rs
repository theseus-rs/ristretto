//! Optional, allocation-free collector diagnostics. Durations are not global pauses.

use portable_atomic::AtomicU64;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

/// Aggregate duration of a slow path. Counts include hosts without a clock.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TimingStatistics {
    /// Number of recorded events.
    pub count: u64,
    /// Total elapsed duration in nanoseconds.
    pub total_ns: u64,
    /// Maximum single event duration in nanoseconds.
    pub max_ns: u64,
}

/// Point-in-time diagnostic counters. Concurrent fields are sampled independently.
#[derive(Clone, Copy, Debug, Default)]
pub struct Diagnostics {
    /// Whether detailed timing diagnostics are enabled.
    pub enabled: bool,
    /// Whether a monotonic clock is available on this target.
    pub clock_available: bool,
    /// Synchronous allocation recovery timing.
    pub allocation_recovery: TimingStatistics,
    /// Awaited allocation recovery timing, including suspension.
    pub async_allocation_recovery: TimingStatistics,
    /// Number of async collection calls initiated.
    pub async_collection_calls: u64,
    /// Number of async assist steps executed while awaiting collection.
    pub async_assists: u64,
    /// Timing of caller-driven collection steps.
    pub caller_steps: TimingStatistics,
    /// Number of explicit full collections requested.
    pub full_collection_calls: u64,
    /// Total global root registrations.
    pub root_registrations: u64,
    /// Timing of write-barrier recording slow paths.
    pub barrier_record: TimingStatistics,
    /// Number of currently active mutator execution contexts.
    pub execution_contexts: usize,
    /// Number of pending write-barrier records in the current cycle.
    pub pending_barrier_records: usize,
}

#[derive(Debug, Default)]
pub(crate) struct Timing {
    count: AtomicU64,
    total: AtomicU64,
    max: AtomicU64,
}

impl Timing {
    pub(crate) fn record(&self, started: Option<Instant>) {
        self.record_duration(started.map(|time| time.elapsed()));
    }

    pub(crate) fn record_duration(&self, duration: Option<std::time::Duration>) {
        self.count.fetch_add(1, Ordering::Relaxed);
        if let Some(duration) = duration {
            let ns = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
            self.total.fetch_add(ns, Ordering::Relaxed);
            self.max.fetch_max(ns, Ordering::Relaxed);
        }
    }

    fn snapshot(&self) -> TimingStatistics {
        TimingStatistics {
            count: self.count.load(Ordering::Relaxed),
            total_ns: self.total.load(Ordering::Relaxed),
            max_ns: self.max.load(Ordering::Relaxed),
        }
    }

    pub(crate) fn measure(&self, enabled: bool) -> Measurement<'_> {
        self.measure_from(enabled, enabled.then(now).flatten())
    }

    /// Count a successful operation while retaining the time spent claiming its work.
    pub(crate) fn measure_from(&self, enabled: bool, started: Option<Instant>) -> Measurement<'_> {
        Measurement {
            timing: enabled.then_some(self),
            started,
        }
    }
}

pub(crate) struct Measurement<'a> {
    timing: Option<&'a Timing>,
    started: Option<Instant>,
}

impl Measurement<'_> {
    /// The diagnostic and collection step end at the same work boundary.
    /// Keep the normal drop measurement if the operation unwinds earlier.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "used in diagnostics unit tests")
    )]
    pub(crate) fn finish_with(mut self, duration: Option<std::time::Duration>) {
        if let Some(timing) = self.timing.take() {
            timing.record_duration(duration);
        }
    }
}

impl Drop for Measurement<'_> {
    fn drop(&mut self) {
        if let Some(timing) = self.timing {
            timing.record(self.started);
        }
    }
}

/// Bare wasm has no host clock. Do not invoke Instant there, even with diagnostics enabled.
#[cfg_attr(
    not(all(target_family = "wasm", target_os = "unknown")),
    expect(clippy::unnecessary_wraps)
)]
pub(crate) fn now() -> Option<Instant> {
    #[cfg(all(target_family = "wasm", target_os = "unknown"))]
    {
        None
    }
    #[cfg(not(all(target_family = "wasm", target_os = "unknown")))]
    {
        Some(Instant::now())
    }
}

#[derive(Debug, Default)]
pub(crate) struct Counters {
    pub allocation_recovery: Timing,
    pub async_allocation_recovery: Timing,
    pub async_collection_calls: AtomicU64,
    pub async_assists: AtomicU64,
    pub caller_steps: Timing,
    pub full_collection_calls: AtomicU64,
    pub root_registrations: AtomicU64,
    pub barrier_record: Timing,
    pub pending_barrier_records: AtomicUsize,
}

impl Counters {
    pub(crate) fn snapshot(&self, enabled: bool) -> Diagnostics {
        Diagnostics {
            enabled,
            clock_available: !cfg!(all(target_family = "wasm", target_os = "unknown")),
            allocation_recovery: self.allocation_recovery.snapshot(),
            async_allocation_recovery: self.async_allocation_recovery.snapshot(),
            async_collection_calls: self.async_collection_calls.load(Ordering::Relaxed),
            async_assists: self.async_assists.load(Ordering::Relaxed),
            caller_steps: self.caller_steps.snapshot(),
            full_collection_calls: self.full_collection_calls.load(Ordering::Relaxed),
            root_registrations: self.root_registrations.load(Ordering::Relaxed),
            barrier_record: self.barrier_record.snapshot(),
            execution_contexts: 0,
            pending_barrier_records: self.pending_barrier_records.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn shared_step_duration_preserves_counts_totals_and_maximum() {
        let timing = Timing::default();
        for (enabled, nanos) in [
            (true, Some(11)),
            (true, None),
            (false, Some(100)),
            (true, Some(5)),
        ] {
            timing
                .measure_from(enabled, None)
                .finish_with(nanos.map(Duration::from_nanos));
        }
        // An unfinished guard still records its count on drop, including on a clockless host.
        drop(timing.measure_from(true, None));
        assert_eq!(
            timing.snapshot(),
            TimingStatistics {
                count: 4,
                total_ns: 16,
                max_ns: 11
            }
        );
    }
}
