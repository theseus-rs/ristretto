//! Opt-in cross-platform mutator stall telemetry recorder.
//!
//! Ristretto's Generational Immix collector has no global stop-the-world (STW)
//! rendezvous by design: mutator threads never wait for all other mutators to
//! stop at once. Instead, individual mutators can still experience bounded
//! per-thread GC stalls from three concrete sources instrumented here:
//! - [`StallKind::HandshakeSelfScan`]: acknowledging a thread-local handshake
//!   and scanning the mutator's own stack/handle/SATB roots.
//! - [`StallKind::AllocationAssist`]: performing a cooperative `step()` during
//!   TLAB refill once heap occupancy exceeds 90%.
//! - [`StallKind::MakeRoomRecovery`]: synchronously driving collection to
//!   completion when the heap reaches 100% occupancy or exhausts free blocks.
//!
//! Recording uses fixed slots, atomic operations, and [`crate::clock::monotonic_time_ns`]
//! only. Allocation and JSON export belong outside the captured collector lifetime.
//! Closing requires the caller to stop/join every producer first. A snapshot with
//! unfinished or dropped events is incomplete; it never waits for a producer to finish.

use portable_atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};

/// Identity of this mutator-stall recorder protocol.
pub const RECORDER: &str = "ristretto-mutator-stall-v3";

/// Exact list of per-mutator stall sources instrumented by [`PauseRecorder`].
pub const COVERED_MUTATOR_STALL_SOURCES: [&str; 3] = [
    StallKind::HandshakeSelfScan.as_str(),
    StallKind::AllocationAssist.as_str(),
    StallKind::MakeRoomRecovery.as_str(),
];

/// Concrete source of an observed per-mutator GC stall.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
#[repr(u8)]
pub enum StallKind {
    /// Mutator time spent acknowledging a thread-local handshake and scanning its own roots.
    HandshakeSelfScan = 1,
    /// Mutator time spent in cooperative `step()` during TLAB refill above 90% heap occupancy.
    AllocationAssist = 2,
    /// Mutator time spent driving collection to completion at 100% occupancy or block exhaustion.
    MakeRoomRecovery = 3,
}

impl StallKind {
    /// All instrumented mutator stall kinds in canonical order.
    pub const ALL: [Self; 3] = [
        Self::HandshakeSelfScan,
        Self::AllocationAssist,
        Self::MakeRoomRecovery,
    ];

    /// Stable wire/JSON identifier for this stall kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HandshakeSelfScan => "handshake_self_scan",
            Self::AllocationAssist => "allocation_assist",
            Self::MakeRoomRecovery => "make_room_recovery",
        }
    }

    /// Zero-based index into fixed 3-element per-kind summary arrays.
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::HandshakeSelfScan => 0,
            Self::AllocationAssist => 1,
            Self::MakeRoomRecovery => 2,
        }
    }

    /// Reconstructs a [`StallKind`] from its stored atomic tag.
    #[must_use]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            1 => Some(Self::HandshakeSelfScan),
            2 => Some(Self::AllocationAssist),
            3 => Some(Self::MakeRoomRecovery),
            _ => None,
        }
    }
}

#[derive(Debug, Default)]
struct Slot {
    kind: AtomicU8,
    start_ns: AtomicU64,
    end_ns: AtomicU64,
    complete: AtomicBool,
}

#[derive(Debug, Default)]
struct KindCounters {
    started: AtomicUsize,
    completed: AtomicUsize,
    total_ns: AtomicU64,
    max_ns: AtomicU64,
    has_max: AtomicBool,
}

/// One retained per-mutator stall event captured in the fixed slot buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PauseEvent {
    /// Monotonic 0-based event sequence number.
    pub sequence: usize,
    /// Which mutator stall source produced this event.
    pub kind: StallKind,
    /// Monotonic timestamp (ns) when the mutator entered the stall.
    pub start_ns: u64,
    /// Monotonic timestamp (ns) when the mutator exited the stall, or `None` if unfinished.
    pub end_ns: Option<u64>,
}

impl PauseEvent {
    /// Elapsed stall duration in nanoseconds, if the event completed.
    #[must_use]
    pub fn duration_ns(&self) -> Option<u64> {
        self.end_ns.map(|end| end.saturating_sub(self.start_ns))
    }
}

/// Aggregated statistics for one [`StallKind`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StallKindSummary {
    /// Stall source covered by this summary.
    pub kind: StallKind,
    /// Total started events of this kind (including any dropped from the bounded event ring).
    pub count: usize,
    /// Total completed events of this kind (including any dropped from the bounded event ring).
    pub completed: usize,
    /// Number of completed events of this kind retained in `events`.
    pub retained: usize,
    /// Number of unfinished (still open) events of this kind retained in `events`.
    pub open: usize,
    /// Cumulative elapsed nanoseconds across all completed events of this kind.
    pub total_ns: u64,
    /// Maximum elapsed nanoseconds across all completed events of this kind, if any completed.
    pub max_ns: Option<u64>,
    /// Ceiling-rank p99 duration (ns) across retained completed events of this kind, if any.
    pub p99_ns: Option<u64>,
}

/// Timestamp returned to Java plus the GC-counter observations bracketing it.
/// Collections racing the timestamp remain explicitly bounded, not guessed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MeasurementBoundary {
    /// Monotonic timestamp (ns) returned to the benchmark boundary.
    pub timestamp_ns: u64,
    /// Monotonic timestamp (ns) before sampling the boundary counters.
    pub observer_start_ns: u64,
    /// Monotonic timestamp (ns) after sampling the boundary counters.
    pub observer_end_ns: u64,
    /// Completed collection count observed before taking `timestamp_ns`.
    pub collections_before: u64,
    /// Completed collection count observed after taking `timestamp_ns`.
    pub collections_after: u64,
}

#[derive(Debug, Default)]
struct BoundarySlot {
    timestamp: AtomicU64,
    observer_start: AtomicU64,
    observer_end: AtomicU64,
    before: AtomicU64,
    after: AtomicU64,
}

impl BoundarySlot {
    fn snapshot(&self) -> MeasurementBoundary {
        MeasurementBoundary {
            timestamp_ns: self.timestamp.load(Ordering::Relaxed),
            observer_start_ns: self.observer_start.load(Ordering::Relaxed),
            observer_end_ns: self.observer_end.load(Ordering::Relaxed),
            collections_before: self.before.load(Ordering::Relaxed),
            collections_after: self.after.load(Ordering::Relaxed),
        }
    }
}

/// Closed capture of the instrumented collector lifetime.
///
/// Explicitly distinguishes the collector's lack of a global STW rendezvous
/// from observed per-mutator stalls (`handshake_self_scan`, `allocation_assist`,
/// `make_room_recovery`).
#[derive(Debug)]
pub struct PauseSnapshot {
    /// Monotonic timestamp (ns) when the recorder was constructed.
    pub capture_start_ns: u64,
    /// Monotonic timestamp (ns) when [`PauseRecorder::finish`] closed the capture.
    pub capture_end_ns: u64,
    /// Declared host monotonic clock resolution (ns) when available (`None` on non-Linux/Miri).
    pub clock_resolution_ns: Option<u64>,
    /// Total mutator stall events observed across all kinds (retained + dropped).
    pub total_stalls: usize,
    /// Events exceeding the preallocated ring capacity (summary counters still include them).
    pub dropped_events: usize,
    /// Retained events whose guard never dropped before [`PauseRecorder::finish`].
    pub open_events: usize,
    /// Monotonic clock query failures encountered during capture.
    pub clock_errors: usize,
    /// Explicit measurement boundary protocol state (`missing`, `open`, `closed`, etc.).
    pub measurement_state: &'static str,
    /// Number of invalid or overlapping measurement boundary calls.
    pub measurement_errors: usize,
    /// Recorded start boundary of the explicit Java measurement window, if established.
    pub measurement_begin: Option<MeasurementBoundary>,
    /// Recorded end boundary of the explicit Java measurement window, if closed.
    pub measurement_end: Option<MeasurementBoundary>,
    /// Lifetime per-kind summary (counts, totals, max, and p99 across all stall kinds).
    pub by_kind: [StallKindSummary; 3],
    /// Individual retained stall events up to the recorder's preallocated capacity.
    pub events: Vec<PauseEvent>,
}

impl PauseSnapshot {
    /// Returns the lifetime summary for `kind`.
    #[must_use]
    pub fn summary_for(&self, kind: StallKind) -> StallKindSummary {
        self.by_kind
            .get(kind.index())
            .copied()
            .unwrap_or(StallKindSummary {
                kind,
                count: 0,
                completed: 0,
                retained: 0,
                open: 0,
                total_ns: 0,
                max_ns: None,
                p99_ns: None,
            })
    }

    /// Maximum single-event stall duration (ns) observed across all stall kinds, if any.
    #[must_use]
    pub fn max_stall_ns(&self) -> Option<u64> {
        self.by_kind
            .iter()
            .filter_map(|summary| summary.max_ns)
            .max()
    }

    /// Computes per-kind summaries over retained events overlapping the closed
    /// `[measurement_begin, measurement_end]` window without clipping boundary-crossing stalls.
    ///
    /// Returns `None` if the explicit measurement window was not cleanly closed.
    #[must_use]
    pub fn measurement_by_kind(&self) -> Option<[StallKindSummary; 3]> {
        let begin = self.measurement_begin?.timestamp_ns;
        let end = self.measurement_end?.timestamp_ns;
        let mut durations: [Vec<u64>; 3] = [Vec::new(), Vec::new(), Vec::new()];
        let mut open_counts = [0usize; 3];
        for event in &self.events {
            let overlaps = match event.end_ns {
                Some(finish) => event.start_ns < end && finish >= begin,
                None => event.start_ns < end,
            };
            if !overlaps {
                continue;
            }
            let idx = event.kind.index();
            if let Some(duration) = event.duration_ns() {
                if let Some(bucket) = durations.get_mut(idx) {
                    bucket.push(duration);
                }
            } else if let Some(slot) = open_counts.get_mut(idx) {
                *slot += 1;
            }
        }
        let mut summaries = [
            empty_summary(StallKind::HandshakeSelfScan),
            empty_summary(StallKind::AllocationAssist),
            empty_summary(StallKind::MakeRoomRecovery),
        ];
        for (idx, kind) in StallKind::ALL.into_iter().enumerate() {
            if let Some(bucket) = durations.get_mut(idx) {
                bucket.sort_unstable();
                let completed = bucket.len();
                let open = open_counts.get(idx).copied().unwrap_or(0);
                let total_ns = bucket.iter().copied().fold(0u64, u64::saturating_add);
                let max_ns = bucket.last().copied();
                let p99_ns = ceiling_p99(bucket);
                if let Some(dest) = summaries.get_mut(idx) {
                    *dest = StallKindSummary {
                        kind,
                        count: completed.saturating_add(open),
                        completed,
                        retained: completed,
                        open,
                        total_ns,
                        max_ns,
                        p99_ns,
                    };
                }
            }
        }
        Some(summaries)
    }
}

const fn empty_summary(kind: StallKind) -> StallKindSummary {
    StallKindSummary {
        kind,
        count: 0,
        completed: 0,
        retained: 0,
        open: 0,
        total_ns: 0,
        max_ns: None,
        p99_ns: None,
    }
}

fn ceiling_p99(sorted: &[u64]) -> Option<u64> {
    if sorted.is_empty() {
        return None;
    }
    let rank = sorted.len().saturating_mul(99).div_ceil(100);
    let idx = rank.saturating_sub(1).min(sorted.len() - 1);
    sorted.get(idx).copied()
}

/// Fixed-capacity, append-only mutator stall recorder.
///
/// Overflow loses individual event detail, never blocks the collector, and prevents
/// treating the capture as complete (while retaining exact per-kind count/max/total
/// summary counters). No global singleton: configuration explicitly binds each
/// collector to its recorder.
#[derive(Debug)]
pub struct PauseRecorder {
    start: u64,
    resolution: Option<u64>,
    slots: Box<[Slot]>,
    next: AtomicUsize,
    by_kind: [KindCounters; 3],
    clock_errors: AtomicUsize,
    collections: AtomicU64,
    measurement_state: AtomicU8,
    measurement_errors: AtomicUsize,
    measurement_begin: BoundarySlot,
    measurement_end: BoundarySlot,
}

impl PauseRecorder {
    /// Preallocate before creating collectors or starting measured work.
    ///
    /// # Errors
    /// Returns an error for empty/excessive capacity or an unavailable monotonic clock.
    pub fn new(capacity: usize) -> std::io::Result<Self> {
        if capacity == 0 || capacity > u32::MAX as usize {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid pause capacity",
            ));
        }
        let start = crate::clock::monotonic_time_ns()
            .ok_or_else(|| std::io::Error::other("monotonic clock unavailable"))?;
        let resolution = crate::clock::monotonic_resolution_ns();
        let slots = std::iter::repeat_with(Slot::default)
            .take(capacity)
            .collect();
        Ok(Self {
            start,
            resolution,
            slots,
            next: AtomicUsize::new(0),
            by_kind: [
                KindCounters::default(),
                KindCounters::default(),
                KindCounters::default(),
            ],
            clock_errors: AtomicUsize::new(0),
            collections: AtomicU64::new(0),
            measurement_state: AtomicU8::new(0),
            measurement_errors: AtomicUsize::new(0),
            measurement_begin: BoundarySlot::default(),
            measurement_end: BoundarySlot::default(),
        })
    }

    /// Establish the measurement start exactly at the returned monotonic stamp.
    /// May be called once. A duplicate or overlapping boundary returns `None`,
    /// records a protocol error, and never waits for the earlier caller.
    #[must_use]
    pub fn begin_measurement(&self) -> Option<u64> {
        self.boundary(0, &self.measurement_begin)
    }

    /// Establish the end exactly at the returned stamp, after one successful
    /// begin. Counter samples and observer costs remain visible in the snapshot.
    #[must_use]
    pub fn end_measurement(&self) -> Option<u64> {
        self.boundary(2, &self.measurement_end)
    }

    fn boundary(&self, expected: u8, slot: &BoundarySlot) -> Option<u64> {
        if self
            .measurement_state
            .compare_exchange(expected, expected + 1, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            self.measurement_errors.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        let observer_start = self.timestamp();
        let before = self.collections.load(Ordering::Acquire);
        let timestamp = self.timestamp();
        let after = self.collections.load(Ordering::Acquire);
        slot.observer_start.store(observer_start, Ordering::Relaxed);
        slot.before.store(before, Ordering::Relaxed);
        slot.timestamp.store(timestamp, Ordering::Relaxed);
        slot.after.store(after, Ordering::Relaxed);
        slot.observer_end.store(self.timestamp(), Ordering::Relaxed);
        self.measurement_state
            .store(expected + 2, Ordering::Release);
        Some(timestamp)
    }

    pub(crate) fn collection_completed(&self) {
        self.collections.fetch_add(1, Ordering::Release);
    }

    pub(crate) fn timestamp(&self) -> u64 {
        if let Some(value) = crate::clock::monotonic_time_ns() {
            value
        } else {
            self.clock_errors.fetch_add(1, Ordering::Relaxed);
            0
        }
    }

    /// Begins recording a mutator stall of `kind`. The stall ends when the
    /// returned [`StallGuard`] is dropped.
    #[must_use]
    pub(crate) fn record_stall(&self, kind: StallKind) -> StallGuard<'_> {
        let start_ns = self.timestamp();
        if let Some(counters) = self.by_kind.get(kind.index()) {
            counters.started.fetch_add(1, Ordering::Relaxed);
        }
        let sequence = self.next.fetch_add(1, Ordering::Relaxed);
        let slot = self.slots.get(sequence);
        if let Some(slot) = slot {
            slot.kind.store(kind as u8, Ordering::Relaxed);
            slot.start_ns.store(start_ns, Ordering::Release);
        }
        StallGuard {
            recorder: self,
            slot,
            kind,
            start_ns,
        }
    }

    /// Export after stopping/joining producers. This never waits on open events.
    /// A live-producer snapshot must not be called a complete capture. Consuming
    /// the recorder prevents reuse after exporting; sharing owners must first
    /// be released (for example by `Arc::try_unwrap` after collector shutdown).
    #[must_use]
    pub fn finish(self) -> PauseSnapshot {
        let end = self.timestamp();
        let total_stalls = self.next.load(Ordering::Acquire);
        let retained_count = total_stalls.min(self.slots.len());
        let mut events = Vec::with_capacity(retained_count);
        let mut durations_by_kind: [Vec<u64>; 3] = [Vec::new(), Vec::new(), Vec::new()];
        let mut open_by_kind = [0usize; 3];

        for (sequence, slot) in self.slots.iter().take(retained_count).enumerate() {
            let start_ns = slot.start_ns.load(Ordering::Acquire);
            let Some(kind) = StallKind::from_u8(slot.kind.load(Ordering::Relaxed)) else {
                continue;
            };
            let complete = slot.complete.load(Ordering::Acquire);
            let end_ns = complete.then(|| slot.end_ns.load(Ordering::Relaxed));
            let event = PauseEvent {
                sequence,
                kind,
                start_ns,
                end_ns,
            };
            let idx = kind.index();
            if let Some(duration) = event.duration_ns() {
                if let Some(bucket) = durations_by_kind.get_mut(idx) {
                    bucket.push(duration);
                }
            } else if let Some(open_slot) = open_by_kind.get_mut(idx) {
                *open_slot += 1;
            }
            events.push(event);
        }

        let mut by_kind = [
            empty_summary(StallKind::HandshakeSelfScan),
            empty_summary(StallKind::AllocationAssist),
            empty_summary(StallKind::MakeRoomRecovery),
        ];
        for (idx, kind) in StallKind::ALL.into_iter().enumerate() {
            if let Some(bucket) = durations_by_kind.get_mut(idx) {
                bucket.sort_unstable();
                let retained = bucket.len();
                let p99_ns = ceiling_p99(bucket);
                let open = open_by_kind.get(idx).copied().unwrap_or(0);
                if let Some(counters) = self.by_kind.get(idx)
                    && let Some(dest) = by_kind.get_mut(idx)
                {
                    let has_max = counters.has_max.load(Ordering::Acquire);
                    *dest = StallKindSummary {
                        kind,
                        count: counters.started.load(Ordering::Relaxed),
                        completed: counters.completed.load(Ordering::Relaxed),
                        retained,
                        open,
                        total_ns: counters.total_ns.load(Ordering::Relaxed),
                        max_ns: has_max.then(|| counters.max_ns.load(Ordering::Relaxed)),
                        p99_ns,
                    };
                }
            }
        }

        let open_events = events.iter().filter(|event| event.end_ns.is_none()).count();
        let measurement_state = self.measurement_state.load(Ordering::Acquire);
        PauseSnapshot {
            measurement_state: match measurement_state {
                0 => "missing",
                1 => "begin_incomplete",
                2 => "open",
                3 => "end_incomplete",
                4 => "closed",
                _ => "invalid",
            },
            measurement_errors: self.measurement_errors.load(Ordering::Relaxed),
            measurement_begin: (measurement_state >= 2).then(|| self.measurement_begin.snapshot()),
            measurement_end: (measurement_state == 4).then(|| self.measurement_end.snapshot()),
            capture_start_ns: self.start,
            capture_end_ns: end,
            clock_resolution_ns: self.resolution,
            total_stalls,
            dropped_events: total_stalls.saturating_sub(self.slots.len()),
            open_events,
            clock_errors: self.clock_errors.load(Ordering::Relaxed),
            by_kind,
            events,
        }
    }
}

pub(crate) struct StallGuard<'a> {
    recorder: &'a PauseRecorder,
    slot: Option<&'a Slot>,
    kind: StallKind,
    start_ns: u64,
}

impl Drop for StallGuard<'_> {
    fn drop(&mut self) {
        let end_ns = self.recorder.timestamp();
        let duration = end_ns.saturating_sub(self.start_ns);
        if let Some(counters) = self.recorder.by_kind.get(self.kind.index()) {
            counters.completed.fetch_add(1, Ordering::Relaxed);
            counters.total_ns.fetch_add(duration, Ordering::Relaxed);
            counters.max_ns.fetch_max(duration, Ordering::Relaxed);
            counters.has_max.store(true, Ordering::Release);
        }
        if let Some(slot) = self.slot {
            slot.end_ns.store(end_ns, Ordering::Relaxed);
            slot.complete.store(true, Ordering::Release);
        }
    }
}

#[cfg(test)]
#[expect(
    clippy::panic_in_result_fn,
    reason = "correctness assertions with fallible clock setup"
)]
mod tests {
    use super::*;

    #[test]
    fn completed_stalls_record_per_kind_summaries_and_timestamps() -> std::io::Result<()> {
        let recorder = PauseRecorder::new(8)?;
        drop(recorder.record_stall(StallKind::HandshakeSelfScan));
        drop(recorder.record_stall(StallKind::AllocationAssist));
        drop(recorder.record_stall(StallKind::MakeRoomRecovery));
        drop(recorder.record_stall(StallKind::HandshakeSelfScan));

        let snapshot = recorder.finish();
        assert_eq!(snapshot.total_stalls, 4);
        assert_eq!(snapshot.events.len(), 4);
        assert_eq!(snapshot.dropped_events, 0);
        assert_eq!(snapshot.open_events, 0);
        assert_eq!(snapshot.clock_errors, 0);
        for event in &snapshot.events {
            assert!(snapshot.capture_start_ns <= event.start_ns);
            assert!(Some(event.start_ns) <= event.end_ns);
            assert!(event.end_ns <= Some(snapshot.capture_end_ns));
            assert!(event.duration_ns().is_some());
        }
        let hs = snapshot.summary_for(StallKind::HandshakeSelfScan);
        assert_eq!((hs.count, hs.completed, hs.retained, hs.open), (2, 2, 2, 0));
        assert!(hs.max_ns.is_some());
        assert!(hs.p99_ns.is_some());
        assert_eq!(snapshot.summary_for(StallKind::AllocationAssist).count, 1);
        assert_eq!(snapshot.summary_for(StallKind::MakeRoomRecovery).count, 1);
        Ok(())
    }

    #[test]
    fn overflow_is_counted_while_retaining_per_kind_totals() -> std::io::Result<()> {
        let recorder = PauseRecorder::new(1)?;
        drop(recorder.record_stall(StallKind::AllocationAssist));
        drop(recorder.record_stall(StallKind::MakeRoomRecovery));
        let snapshot = recorder.finish();
        assert_eq!(snapshot.total_stalls, 2);
        assert_eq!(snapshot.events.len(), 1);
        assert_eq!(snapshot.dropped_events, 1);
        assert_eq!(snapshot.summary_for(StallKind::AllocationAssist).count, 1);
        assert_eq!(
            snapshot.summary_for(StallKind::AllocationAssist).retained,
            1
        );
        assert_eq!(snapshot.summary_for(StallKind::MakeRoomRecovery).count, 1);
        assert_eq!(
            snapshot.summary_for(StallKind::MakeRoomRecovery).completed,
            1
        );
        assert_eq!(
            snapshot.summary_for(StallKind::MakeRoomRecovery).retained,
            0
        );
        assert!(
            snapshot
                .summary_for(StallKind::MakeRoomRecovery)
                .max_ns
                .is_some()
        );
        Ok(())
    }

    #[test]
    fn forgotten_guard_is_reported_as_open() -> std::io::Result<()> {
        let recorder = PauseRecorder::new(1)?;
        #[expect(
            clippy::mem_forget,
            reason = "test intentionally forgets StallGuard to verify unfinished events are reported as open"
        )]
        std::mem::forget(recorder.record_stall(StallKind::HandshakeSelfScan));
        let snapshot = recorder.finish();
        assert_eq!(snapshot.open_events, 1);
        assert_eq!(snapshot.summary_for(StallKind::HandshakeSelfScan).open, 1);
        assert_eq!(
            snapshot.summary_for(StallKind::HandshakeSelfScan).completed,
            0
        );
        assert!(
            snapshot
                .events
                .first()
                .is_some_and(|e| e.end_ns.is_none() && e.kind == StallKind::HandshakeSelfScan)
        );
        Ok(())
    }

    #[test]
    fn measurement_counts_and_window_summaries_exclude_startup() -> std::io::Result<()> {
        let recorder = PauseRecorder::new(8)?;
        recorder.collection_completed();
        drop(recorder.record_stall(StallKind::AllocationAssist));
        let begin = recorder.begin_measurement();
        recorder.collection_completed();
        drop(recorder.record_stall(StallKind::HandshakeSelfScan));
        recorder.collection_completed();
        let end = recorder.end_measurement();
        recorder.collection_completed();
        let snapshot = recorder.finish();
        assert_eq!(snapshot.measurement_state, "closed");
        assert_eq!(snapshot.measurement_errors, 0);
        let first = snapshot
            .measurement_begin
            .ok_or_else(|| std::io::Error::other("begin absent"))?;
        let last = snapshot
            .measurement_end
            .ok_or_else(|| std::io::Error::other("end absent"))?;
        assert_eq!(Some(first.timestamp_ns), begin);
        assert_eq!(Some(last.timestamp_ns), end);
        assert_eq!((first.collections_before, first.collections_after), (1, 1));
        assert_eq!((last.collections_before, last.collections_after), (3, 3));
        assert!(first.observer_start_ns <= first.timestamp_ns);
        assert!(first.timestamp_ns <= first.observer_end_ns);
        assert!(first.observer_end_ns <= last.observer_start_ns);
        let window_summary = snapshot
            .measurement_by_kind()
            .ok_or_else(|| std::io::Error::other("window summary absent"))?;
        assert!(
            window_summary
                .get(StallKind::HandshakeSelfScan.index())
                .is_some_and(|summary| summary.count >= 1)
        );
        Ok(())
    }

    #[test]
    fn invalid_boundary_protocol_stays_visible() -> std::io::Result<()> {
        let recorder = PauseRecorder::new(1)?;
        assert!(recorder.end_measurement().is_none());
        assert!(recorder.begin_measurement().is_some());
        assert!(recorder.begin_measurement().is_none());
        assert!(recorder.end_measurement().is_some());
        assert!(recorder.end_measurement().is_none());
        let snapshot = recorder.finish();
        assert_eq!(snapshot.measurement_errors, 3);
        assert_eq!(snapshot.measurement_state, "closed");
        Ok(())
    }

    #[test]
    fn open_measurement_cannot_fabricate_an_end() -> std::io::Result<()> {
        let recorder = PauseRecorder::new(1)?;
        assert!(recorder.begin_measurement().is_some());
        let snapshot = recorder.finish();
        assert_eq!(snapshot.measurement_state, "open");
        assert!(snapshot.measurement_begin.is_some());
        assert!(snapshot.measurement_end.is_none());
        assert!(snapshot.measurement_by_kind().is_none());
        Ok(())
    }

    #[test]
    fn simultaneous_measurement_starts_never_wait_or_overwrite() -> std::io::Result<()> {
        let recorder = PauseRecorder::new(1)?;
        let successes = std::thread::scope(|scope| {
            let other = scope.spawn(|| recorder.begin_measurement().is_some());
            let current = recorder.begin_measurement().is_some();
            other
                .join()
                .map(|other| usize::from(other) + usize::from(current))
                .map_err(|_| std::io::Error::other("boundary thread panicked"))
        })?;
        assert_eq!(successes, 1);
        assert!(recorder.end_measurement().is_some());
        assert_eq!(recorder.finish().measurement_errors, 1);
        Ok(())
    }

    #[test]
    fn zero_capacity_is_rejected() {
        assert!(PauseRecorder::new(0).is_err());
    }

    #[test]
    fn ceiling_p99_matches_expected_ranks() {
        assert_eq!(ceiling_p99(&[]), None);
        assert_eq!(ceiling_p99(&[42]), Some(42));
        let hundred: Vec<u64> = (1..=100).collect();
        assert_eq!(ceiling_p99(&hundred), Some(99));
        let hundred_one: Vec<u64> = (1..=101).collect();
        assert_eq!(ceiling_p99(&hundred_one), Some(100));
    }
}
