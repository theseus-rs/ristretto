//! Optional, allocation-free collector diagnostics and end-to-end latency instrumentation.
//!
//! Provides both coarse [`TimingStatistics`] counters and fixed-memory log-linear
//! [`LatencyHistogramSnapshot`] percentiles covering GC phases, asynchronous handshake
//! time-to-safepoint (TTSP), TLAB refills, mutator assist, and allocation stalls.

use crate::collector::CollectionKind;
use crate::histogram::{LatencyHistogram, LatencyHistogramSnapshot};
use portable_atomic::AtomicU64;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

/// Capacity of the fixed-size per-cycle summary ring buffer (zero steady-state allocation).
pub const CYCLE_SUMMARY_RING_CAPACITY: usize = 64;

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

/// Reason a garbage collection cycle was initiated.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CycleTriggerReason {
    /// Triggered by cumulative allocation debt crossing the threshold.
    #[default]
    AllocationDebt,
    /// Triggered proactively by the adaptive allocation-rate/headroom pacing controller.
    AdaptivePacing,
    /// Triggered by live or committed heap occupancy crossing high-water marks.
    HeapOccupancy,
    /// Triggered because `full_collection_interval` young collections elapsed.
    FullInterval,
    /// Triggered explicitly by caller (`collect`, `collect_young`, `collect_full`).
    Explicit,
    /// Triggered synchronously/asynchronously to recover headroom on allocation pressure.
    AllocationRecovery,
}

/// Structured per-cycle telemetry record stored in a fixed-capacity ring buffer.
///
/// Maps directly to JFR `jdk.GarbageCollection` / `jdk.GCPhaseConcurrent` events and
/// benchmark JSON dumps without allocating during GC execution.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CycleSummary {
    /// Monotonic 1-based GC cycle identifier.
    pub cycle_id: u64,
    /// Collection scope (`Young` or `Full`).
    pub kind: CollectionKind,
    /// What triggered this cycle.
    pub trigger: CycleTriggerReason,
    /// Duration of `begin_cycle_locked` setup (ns).
    pub begin_cycle_ns: u64,
    /// Duration of `RootScan` phase (ns).
    pub root_scan_ns: u64,
    /// Duration of `Marking` phase (ns).
    pub marking_ns: u64,
    /// Duration of `Remark` phase (ns).
    pub remark_ns: u64,
    /// Duration of `RefProcess` phase (ns).
    pub ref_process_ns: u64,
    /// Duration of `Sweeping` phase (ns).
    pub sweeping_ns: u64,
    /// Duration of `Finishing` phase (ns).
    pub finishing_ns: u64,
    /// End-to-end cycle wall-clock duration (ns).
    pub total_ns: u64,
    /// Number of thread-local handshakes executed during this cycle.
    pub handshake_count: u32,
    /// Longest observed per-mutator time-to-safepoint (TTSP) during this cycle (ns).
    pub max_ttsp_ns: u64,
    /// Total objects marked during this cycle.
    pub objects_marked: usize,
    /// Total objects swept during this cycle.
    pub objects_swept: usize,
    /// Total bytes freed during this cycle.
    pub bytes_freed: usize,
    /// Managed live bytes before cycle start.
    pub live_before: usize,
    /// Managed live bytes after cycle completion.
    pub live_after: usize,
    /// Committed heap bytes after cycle completion.
    pub committed_after: usize,
    /// Number of 8 KiB marking pages scanned (populated by Green Tea marking in P1A).
    pub pages_scanned: usize,
    /// Number of mutator assist steps executed during this cycle.
    pub assist_steps: u64,
    /// Number of active GC workers participating in this cycle.
    pub active_workers: usize,
}

impl Default for CycleSummary {
    fn default() -> Self {
        Self {
            cycle_id: 0,
            kind: CollectionKind::Young,
            trigger: CycleTriggerReason::AllocationDebt,
            begin_cycle_ns: 0,
            root_scan_ns: 0,
            marking_ns: 0,
            remark_ns: 0,
            ref_process_ns: 0,
            sweeping_ns: 0,
            finishing_ns: 0,
            total_ns: 0,
            handshake_count: 0,
            max_ttsp_ns: 0,
            objects_marked: 0,
            objects_swept: 0,
            bytes_freed: 0,
            live_before: 0,
            live_after: 0,
            committed_after: 0,
            pages_scanned: 0,
            assist_steps: 0,
            active_workers: 0,
        }
    }
}

/// Fixed-capacity ring buffer retaining recent [`CycleSummary`] records with zero steady-state allocation.
#[derive(Debug)]
pub(crate) struct CycleSummaryRing {
    entries: Box<[CycleSummary; CYCLE_SUMMARY_RING_CAPACITY]>,
    write_pos: usize,
    len: usize,
    drained_up_to_cycle: u64,
}

impl Default for CycleSummaryRing {
    fn default() -> Self {
        Self::new()
    }
}

impl CycleSummaryRing {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            entries: Box::new([CycleSummary::default(); CYCLE_SUMMARY_RING_CAPACITY]),
            write_pos: 0,
            len: 0,
            drained_up_to_cycle: 0,
        }
    }

    pub(crate) fn push(&mut self, summary: CycleSummary) {
        if let Some(slot) = self.entries.get_mut(self.write_pos) {
            *slot = summary;
        }
        self.write_pos = (self.write_pos + 1) % CYCLE_SUMMARY_RING_CAPACITY;
        if self.len < CYCLE_SUMMARY_RING_CAPACITY {
            self.len += 1;
        }
    }

    #[must_use]
    pub(crate) fn snapshot(&self) -> Vec<CycleSummary> {
        let mut out = Vec::with_capacity(self.len);
        let start = if self.len == CYCLE_SUMMARY_RING_CAPACITY {
            self.write_pos
        } else {
            0
        };
        for i in 0..self.len {
            let idx = (start + i) % CYCLE_SUMMARY_RING_CAPACITY;
            if let Some(&item) = self.entries.get(idx) {
                out.push(item);
            }
        }
        out
    }

    pub(crate) fn drain_new(&mut self) -> Vec<CycleSummary> {
        let all = self.snapshot();
        let cutoff = self.drained_up_to_cycle;
        let fresh: Vec<CycleSummary> = all.into_iter().filter(|s| s.cycle_id > cutoff).collect();
        if let Some(last) = fresh.last() {
            self.drained_up_to_cycle = last.cycle_id;
        }
        fresh
    }
}

/// Point-in-time diagnostic counters and latency histograms. Concurrent fields are sampled independently.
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

    // --- End-to-end latency histograms (ZGC / C4 style) ---
    /// Latency histogram for `begin_cycle_locked` preparation.
    pub phase_begin_cycle: LatencyHistogramSnapshot,
    /// Latency histogram for `RootScan` phase.
    pub phase_root_scan: LatencyHistogramSnapshot,
    /// Latency histogram for `Marking` phase.
    pub phase_marking: LatencyHistogramSnapshot,
    /// Latency histogram for `Remark` phase.
    pub phase_remark: LatencyHistogramSnapshot,
    /// Latency histogram for `RefProcess` phase.
    pub phase_ref_process: LatencyHistogramSnapshot,
    /// Latency histogram for `Sweeping` phase.
    pub phase_sweeping: LatencyHistogramSnapshot,
    /// Latency histogram for `Finishing` phase.
    pub phase_finishing: LatencyHistogramSnapshot,
    /// End-to-end latency histogram for Young collection cycles.
    pub young_cycle_total: LatencyHistogramSnapshot,
    /// End-to-end latency histogram for Full collection cycles.
    pub full_cycle_total: LatencyHistogramSnapshot,
    /// Latency histogram for complete asynchronous handshake rounds.
    pub handshake_round: LatencyHistogramSnapshot,
    /// Per-mutator time-to-safepoint (TTSP) latency histogram.
    pub handshake_ttsp: LatencyHistogramSnapshot,
    /// Latency histogram for TLAB slow-path refills.
    pub tlab_refill: LatencyHistogramSnapshot,
    /// Latency histogram for bounded mutator GC assist steps.
    pub mutator_assist: LatencyHistogramSnapshot,
    /// Latency histogram for synchronous/async allocation stalls (`make_room`).
    pub allocation_stall: LatencyHistogramSnapshot,
    /// Latency histogram for SATB/owner write-barrier slow paths.
    pub barrier_slow_path: LatencyHistogramSnapshot,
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

    // Per-phase & end-to-end latency histograms:
    pub phase_begin_cycle: LatencyHistogram,
    pub phase_root_scan: LatencyHistogram,
    pub phase_marking: LatencyHistogram,
    pub phase_remark: LatencyHistogram,
    pub phase_ref_process: LatencyHistogram,
    pub phase_sweeping: LatencyHistogram,
    pub phase_finishing: LatencyHistogram,
    pub young_cycle_total: LatencyHistogram,
    pub full_cycle_total: LatencyHistogram,
    pub tlab_refill: LatencyHistogram,
    pub mutator_assist: LatencyHistogram,
    pub allocation_stall: LatencyHistogram,
    pub barrier_slow_path: LatencyHistogram,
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
            phase_begin_cycle: self.phase_begin_cycle.snapshot(),
            phase_root_scan: self.phase_root_scan.snapshot(),
            phase_marking: self.phase_marking.snapshot(),
            phase_remark: self.phase_remark.snapshot(),
            phase_ref_process: self.phase_ref_process.snapshot(),
            phase_sweeping: self.phase_sweeping.snapshot(),
            phase_finishing: self.phase_finishing.snapshot(),
            young_cycle_total: self.young_cycle_total.snapshot(),
            full_cycle_total: self.full_cycle_total.snapshot(),
            handshake_round: LatencyHistogramSnapshot::default(),
            handshake_ttsp: LatencyHistogramSnapshot::default(),
            tlab_refill: self.tlab_refill.snapshot(),
            mutator_assist: self.mutator_assist.snapshot(),
            allocation_stall: self.allocation_stall.snapshot(),
            barrier_slow_path: self.barrier_slow_path.snapshot(),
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

    #[test]
    fn cycle_summary_ring_wraps_and_drains_monotonically() {
        let mut ring = CycleSummaryRing::new();
        for id in 1..=70u64 {
            ring.push(CycleSummary {
                cycle_id: id,
                ..CycleSummary::default()
            });
        }
        let snap = ring.snapshot();
        assert_eq!(snap.len(), CYCLE_SUMMARY_RING_CAPACITY);
        assert_eq!(snap.first().map(|s| s.cycle_id), Some(7));
        assert_eq!(snap.last().map(|s| s.cycle_id), Some(70));

        let drained = ring.drain_new();
        assert_eq!(drained.len(), CYCLE_SUMMARY_RING_CAPACITY);
        assert_eq!(ring.drain_new().len(), 0);

        ring.push(CycleSummary {
            cycle_id: 71,
            ..CycleSummary::default()
        });
        let next = ring.drain_new();
        assert_eq!(next.len(), 1);
        assert_eq!(next.first().map(|s| s.cycle_id), Some(71));

        let default_ring = CycleSummaryRing::default();
        assert_eq!(default_ring.snapshot().len(), 0);
    }
}
