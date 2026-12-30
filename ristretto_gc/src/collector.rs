#![expect(
    clippy::cast_ptr_alignment,
    reason = "managed objects and blocks have guaranteed 16-byte / 64 KiB alignment"
)]

//! Generational Immix concurrent mark-region garbage collector core.
//!
//! Features:
//! - Zero global stop-the-world (STW) pauses via asynchronous thread-local handshakes.
//! - Thread-local bump-pointer allocation ([`crate::tlab::Tlab`]) into 64 KiB Immix blocks
//!   and 256-byte recycled line holes, plus coalescing block-span Large Object Space (LOS).
//! - Generational young/old collection with dense flat card table (Native Unix) / inline
//!   per-block cards (Wasm32 & Miri) and guarded SATB pre-write barriers.
//! - Exact 5-step Java reference processing (`Soft -> Weak -> Final -> Tentative Enqueue -> Phantom`).
//! - Adaptive EWMA pacing with bounded mutator assist on TLAB refills.
//! - Shared single-collector state machine: background workers on Native, cooperative `step()` on Wasm.

mod allocation;
mod barriers;
mod marking;
mod references;
mod sweep;
#[path = "trace_impls.rs"]
mod trace_impls;
mod types;
mod verify;
mod worklist;

#[cfg(test)]
#[path = "collector_tests.rs"]
mod tests;

pub use types::{
    ClassUnloadingHook, CollectionKind, HeapOwner, SchedulingStatistics, Trace, TraceProgress,
};
pub use verify::HeapVerificationReport;
use worklist::{ChunkWork, MarkWorkPool};

use crate::arena::{
    Arena, BLOCK_SIZE, BLOCK_STATE_ALLOCATING, BlockHeader, DropEntry, GEN_OLD, GEN_YOUNG,
};
use crate::config::{Configuration, Statistics};
use crate::diagnostics::{
    Counters, CycleSummary, CycleSummaryRing, CycleTriggerReason, Diagnostics,
};
use crate::error::Error;
use crate::error::Result;
#[cfg(test)]
use crate::gc::Gc;
use crate::handles::{GlobalRootSlot, GlobalRoots, RootStatistics};
use crate::handshake::{HandshakeCoordinator, MutatorSlot};
use crate::header::{ObjectHeader, TypeDescriptor, TypeTable};
use crate::identity::ObjectId;
use crate::pacing::{
    ALLOC_SAMPLE_STRIDE_BYTES, MAX_WORKERS_CAP, PacingController, PacingThresholds,
    auto_max_worker_count,
};
use crate::tlab::{ExecutionContext, Tlab, current_thread_slot};
#[cfg(test)]
use crate::weak::ReferenceKind;
use crate::weak::WeakSlot;
use portable_atomic::AtomicU64;
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, RwLock, Weak};
use std::task::{Context, Poll, Waker};
#[cfg(not(target_family = "wasm"))]
use std::thread;
#[cfg(all(not(target_family = "wasm"), not(miri)))]
use std::time::Duration;
use std::time::Instant;

#[inline]
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

// ---------------------------------------------------------------------------
// Incremental Generational Immix Cycle State
// ---------------------------------------------------------------------------

/// Number of Immix blocks prepared (bitmap-cleared) per parallel / incremental `Preparing` slice.
#[cfg(not(target_family = "wasm"))]
const PREP_BATCH_SIZE: usize = 128;
#[cfg(target_family = "wasm")]
const PREP_BATCH_SIZE: usize = 16;

/// Number of Immix blocks swept per parallel / incremental `Sweeping` slice.
#[cfg(not(target_family = "wasm"))]
const SWEEP_BATCH_SIZE: usize = 32;
#[cfg(target_family = "wasm")]
const SWEEP_BATCH_SIZE: usize = 4;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CycleStage {
    Idle,
    Preparing,
    RootScan,
    Marking,
    Remark,
    RefProcess,
    Sweeping,
    Finishing,
}

/// Active state of the currently executing (or idle) GC cycle.
struct CycleState {
    stage: CycleStage,
    kind: CollectionKind,
    cycle_id: u64,
    started_at: Option<Instant>,
    /// Blocks queued for parallel/bounded per-cycle bitmap clearing during `Preparing`.
    prep_blocks: Vec<*mut BlockHeader>,
    prep_cursor: usize,
    active_preppers: usize,
    prep_started_at: Option<Instant>,
    /// Blocks participating in sweep for this cycle.
    sweep_blocks: Vec<*mut BlockHeader>,
    sweep_cursor: usize,
    empty_blocks: Vec<*mut BlockHeader>,
    /// Active parallel workers currently tracing batches during `Marking`.
    active_markers: usize,
    /// Active parallel workers currently sweeping block slices during `Sweeping`.
    active_sweepers: usize,
    /// Pending requests when a cycle is already running.
    pending_young: bool,
    pending_full: bool,
    /// Trigger reason recorded for the next pending or currently executing cycle.
    pending_trigger: CycleTriggerReason,
    trigger: CycleTriggerReason,
    /// Young cycles completed since last full cycle.
    young_since_full: usize,
    /// Monotonic completed full-cycle counter (for callers awaiting a specific full GC).
    full_generation: u64,
    /// Monotonic completed cycle counter.
    total_generation: u64,
    /// Reclaimed bytes and objects in current cycle (for adaptive pacing & cycle telemetry).
    cycle_freed_bytes: usize,
    cycle_swept_objects: usize,
    cycle_promoted_bytes: usize,
    cycle_old_prev_bytes: usize,
    cycle_old_dead_bytes: usize,
    cycle_old_live_bytes: usize,
    cycle_marked_objects_start: usize,
    cycle_handshakes: u32,
    cycle_pages_scanned: usize,
    cycle_assist_steps: u64,
    cycle_alloc_bytes_start: u64,
    cycle_steps: u64,
    /// Per-phase durations (ns) accumulated for the current cycle's [`CycleSummary`].
    begin_cycle_ns: u64,
    root_scan_ns: u64,
    marking_ns: u64,
    remark_ns: u64,
    ref_process_ns: u64,
    sweeping_ns: u64,
    marking_started_at: Option<Instant>,
    sweeping_started_at: Option<Instant>,
    /// Heap live bytes snapshotted at cycle start.
    used_before: usize,
    /// Heap committed bytes snapshotted at cycle start.
    committed_before: usize,
}

// SAFETY: block pointers inside `CycleState` belong to `Arena` and are owned under `cycle_mutex`.
unsafe impl Send for CycleState {}

impl std::fmt::Debug for CycleState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CycleState")
            .field("stage", &self.stage)
            .field("kind", &self.kind)
            .field("cycle_id", &self.cycle_id)
            .field("full_generation", &self.full_generation)
            .finish_non_exhaustive()
    }
}

impl Default for CycleState {
    fn default() -> Self {
        Self {
            stage: CycleStage::Idle,
            kind: CollectionKind::Young,
            cycle_id: 0,
            started_at: None,
            prep_blocks: Vec::new(),
            prep_cursor: 0,
            active_preppers: 0,
            prep_started_at: None,
            sweep_blocks: Vec::new(),
            sweep_cursor: 0,
            empty_blocks: Vec::new(),
            active_markers: 0,
            active_sweepers: 0,
            pending_young: false,
            pending_full: false,
            pending_trigger: CycleTriggerReason::AllocationDebt,
            trigger: CycleTriggerReason::AllocationDebt,
            young_since_full: 0,
            full_generation: 0,
            total_generation: 0,
            cycle_freed_bytes: 0,
            cycle_swept_objects: 0,
            cycle_promoted_bytes: 0,
            cycle_old_prev_bytes: 0,
            cycle_old_dead_bytes: 0,
            cycle_old_live_bytes: 0,
            cycle_marked_objects_start: 0,
            cycle_handshakes: 0,
            cycle_pages_scanned: 0,
            cycle_assist_steps: 0,
            cycle_alloc_bytes_start: 0,
            cycle_steps: 0,
            begin_cycle_ns: 0,
            root_scan_ns: 0,
            marking_ns: 0,
            remark_ns: 0,
            ref_process_ns: 0,
            sweeping_ns: 0,
            marking_started_at: None,
            sweeping_started_at: None,
            used_before: 0,
            committed_before: 0,
        }
    }
}

/// Pending reference owner awaiting transfer via `take_pending_reference`.
struct PendingReference {
    owner: *mut ObjectHeader,
    root_slot: GlobalRootSlot,
}

// SAFETY: `owner` is strongly rooted by `root_slot` inside the collector heap.
unsafe impl Send for PendingReference {}

/// Remembered-set card origin for an old-generation object queued during a minor collection.
#[derive(Clone, Copy)]
enum OldCardSource {
    None,
    ImmixCard {
        block: *mut BlockHeader,
        card_idx: usize,
    },
    ExternalLos(*mut ObjectHeader),
}

/// Resumable mark worklist entry supporting incremental `Trace::trace_step` slices.
#[derive(Clone, Copy)]
struct MarkWork {
    header: *mut ObjectHeader,
    offset: usize,
    old_source: OldCardSource,
    saw_young: bool,
}

impl MarkWork {
    #[inline]
    const fn plain(header: *mut ObjectHeader) -> Self {
        Self {
            header,
            offset: 0,
            old_source: OldCardSource::None,
            saw_young: false,
        }
    }
}

// SAFETY: heap pointers live across the mark phase and are synchronized via atomic mark CAS.
unsafe impl Send for MarkWork {}

const MARK_BARRIERS_OPEN: usize = 1 << (usize::BITS - 1);
const MARK_BARRIERS_SWEEPING: usize = 1 << (usize::BITS - 2);
const MARK_BARRIERS_COUNT_MASK: usize = !(MARK_BARRIERS_OPEN | MARK_BARRIERS_SWEEPING);

/// Keeps an admitted mutator barrier inside the current marking phase until publication.
struct MarkBarrier<'a>(&'a AtomicUsize);

impl Drop for MarkBarrier<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

/// Atomic snapshot of GC barrier admission / sweeping state for safe handle & raw-pointer rooting.
enum BarrierState<'a> {
    /// No collection cycle is sweeping and mark barriers are not active.
    Idle,
    /// Marking or reference processing is active; holding the guard prevents sweep from starting.
    Marking(MarkBarrier<'a>),
    /// Mark barriers have closed and sweeping/finishing is in progress for `cycle_id`.
    Sweeping { cycle_id: u64, kind: CollectionKind },
}

/// Header retained in the flat-reference registry until sweeping removes it.
#[derive(Clone, Copy)]
struct FlatReferencePtr(*mut ObjectHeader);

// SAFETY: the registry is mutex-protected and entries are removed before reclamation.
unsafe impl Send for FlatReferencePtr {}

/// Strict-provenance key for the cold `foreign_slots` side table.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct ForeignSlotOwner(*mut ObjectHeader);

// SAFETY: guarded by `Mutex` and pruned before sweep deallocates unreachable owners.
unsafe impl Send for ForeignSlotOwner {}

/// Callback invoked during GC sweep when a handle-registered object is reclaimed.
pub type HandleReclaimHook = Arc<dyn Fn(i64) + Send + Sync>;

/// Send-safe wrapper for the cold `handle_index` map.
#[derive(Clone, Copy)]
struct HandlePtr(*mut ObjectHeader);

// SAFETY: guarded by `RwLock` and removed before sweep deallocates the header.
unsafe impl Send for HandlePtr {}
// SAFETY: guarded by `RwLock`.
unsafe impl Sync for HandlePtr {}

/// Fallback TLAB used for unscoped Rust `Gc::new` calls when no `ExecutionContext` is attached.
struct FallbackAlloc {
    slot: Arc<MutatorSlot>,
    tlab: Tlab,
}

// SAFETY: guarded by `Mutex`.
unsafe impl Send for FallbackAlloc {}

/// Lightweight hole-carving bump cursor for pretenured reference-free leaf objects allocated
/// directly into `arena.old_recyclable_blocks` (`OLD_BIT` set, zero handshake slot overhead).
struct OldAlloc {
    block: *mut BlockHeader,
    cursor: *mut u8,
    limit: *mut u8,
    next_hole_line: usize,
}

// SAFETY: guarded exclusively by `GarbageCollector::old_tlab` mutex.
unsafe impl Send for OldAlloc {}

impl Default for OldAlloc {
    fn default() -> Self {
        Self {
            block: std::ptr::null_mut(),
            cursor: std::ptr::null_mut(),
            limit: std::ptr::null_mut(),
            next_hole_line: crate::arena::FIRST_USABLE_LINE,
        }
    }
}

impl OldAlloc {
    fn retire(&mut self) {
        if !self.block.is_null() {
            // SAFETY: `self.block` is exclusively held by `OldAlloc`.
            unsafe {
                (&*self.block)
                    .state
                    .store(crate::arena::BLOCK_STATE_FULL, Ordering::Release);
            }
            self.block = std::ptr::null_mut();
        }
        self.cursor = std::ptr::null_mut();
        self.limit = std::ptr::null_mut();
        self.next_hole_line = crate::arena::FIRST_USABLE_LINE;
    }
}

/// Generational Immix concurrent mark-region garbage collector.
pub struct GarbageCollector {
    self_weak: OnceLock<Weak<Self>>,
    config: Configuration,
    arena: Arena,
    types: TypeTable,
    global_roots: GlobalRoots,
    handshake: HandshakeCoordinator,
    /// `0` when idle/sweeping, `1` when concurrent marking is active (polled in JIT write barriers).
    satb_active: AtomicU8,
    /// Admission bit and count of mutator barriers that may still publish mark work.
    active_mark_barriers: AtomicUsize,
    /// Current `mark_word` base written to newly allocated objects (0; liveness lives in per-block mark bitmaps).
    alloc_mark_word: AtomicU64,
    /// Active collection kind (`0` = Young, `1` = Full).
    active_kind: AtomicU8,
    /// `true` while a collection cycle is currently in progress (lock-free pacing check).
    cycle_active: AtomicBool,
    /// Monotonic GC cycle ID (`0` initially, incremented at start of each cycle for per-block/LOS marking & G1-TAMS).
    active_cycle_id: AtomicU64,
    /// Post-`RootScan` G1-TAMS cycle ID (`0` during `Idle`/`RootScan`; set to `cycle_id` immediately
    /// after `RootScan` handshake completes so blocks/LOS allocated thereafter are implicitly black).
    tams_cycle_id: AtomicU64,
    /// Cumulative marked objects count (diagnostics/statistics).
    objects_marked_total: AtomicUsize,
    /// Current live managed byte charge (exact across allocation and sweep).
    managed_bytes: AtomicUsize,
    /// Cumulative allocation debt since last collection trigger.
    allocation_debt: AtomicUsize,
    /// Cumulative bytes allocated (for EWMA pacing).
    cumulative_allocated: AtomicU64,
    /// Current count of live managed objects.
    live_objects: AtomicUsize,
    /// High-water mark of live managed bytes (resettable via `reset_peak_heap_bytes`).
    peak_heap_bytes: AtomicUsize,
    /// Verbose GC logging toggle (`MemoryMXBean.setVerbose`).
    verbose: AtomicBool,
    /// Serializes phase transitions and step execution (never acquired on mutator fast paths).
    step_lock: Mutex<()>,
    /// Serializes rare biased-lock handshakes so concurrent revokers coordinate cleanly.
    bias_revoke_lock: Mutex<()>,
    /// Incremental cycle state machine.
    cycle: Mutex<CycleState>,
    /// Condition variable notifying workers and callers of cycle start/completion.
    cycle_cv: Condvar,
    /// Green Tea dual-lane mark work pool (per-worker 8 KiB page FIFO rings + Lane 2 object/chunk queue).
    work_pool: MarkWorkPool,
    /// Fallback TLAB for unscoped allocations outside an `ExecutionContext`.
    fallback: Mutex<Option<FallbackAlloc>>,
    /// Dedicated old-generation hole-carving cursor using `old_recyclable_blocks`
    /// for pretenured reference-free leaf types (Phase 2A hook).
    old_tlab: Mutex<OldAlloc>,
    /// Weak/Soft/Final/Phantom reference registry and lock synchronizing `upgrade()` vs clearing.
    reference_lock: Mutex<()>,
    weak_slots: Mutex<Vec<Weak<WeakSlot>>>,
    /// Live flat `java.lang.ref.Reference` subclass instances (zero overhead for non-Reference classes).
    flat_refs: Mutex<Vec<FlatReferencePtr>>,
    /// Cold flag indicating at least one flat slot currently holds a foreign-collector owner.
    has_foreign_slots: AtomicBool,
    /// Cold side table retaining foreign-collector owners stored in flat slots (`(owner, offset)`).
    foreign_slots: Mutex<HashMap<(ForeignSlotOwner, usize), Arc<dyn std::any::Any + Send + Sync>>>,
    /// Pending cleared/finalizable reference owners kept strongly rooted until popped.
    pending_refs: Mutex<VecDeque<PendingReference>>,
    /// Async wakers waiting in `wait_for_pending_references`.
    pending_wakers: Mutex<Vec<Waker>>,
    /// Cold `ObjectId -> *mut ObjectHeader` index for `Gc::as_handle_i64` / `from_handle_rooted`.
    handle_index: RwLock<HashMap<ObjectId, HandlePtr>>,
    /// Fast flag indicating at least one handle-reclamation hook is registered.
    has_handle_reclaim_hooks: AtomicBool,
    /// Callbacks invoked during sweep whenever a handle-registered object is reclaimed.
    handle_reclaim_hooks: RwLock<Vec<HandleReclaimHook>>,
    /// Fast flag indicating at least one class-unloading hook is registered.
    has_class_unloading_hooks: AtomicBool,
    /// VM hooks participating in conditional class/loader tracing and post-sweep unloading.
    class_unloading_hooks: RwLock<Vec<Arc<dyn ClassUnloadingHook>>>,
    /// Registered VM heap owners released on shutdown, deduplicated by pointer address.
    heap_owners: Mutex<HashMap<usize, Weak<dyn HeapOwner>>>,
    /// Aggregate statistics updated at cycle boundaries.
    stats: Mutex<Statistics>,
    /// Optional diagnostic counters and end-to-end latency histograms.
    pub(crate) diagnostics: Arc<Counters>,
    /// Fixed-capacity ring buffer of recent completed GC cycle summaries (JFR / telemetry).
    pub(crate) recent_cycles: Mutex<CycleSummaryRing>,
    /// Adaptive ZGC/Go pacing and DATAS heap/worker sizing controller.
    pacing: Mutex<PacingController>,
    /// Lock-free cached allocation-debt trigger (bytes) published by `PacingController`.
    pacing_debt_trigger: AtomicUsize,
    /// Lock-free cached heap-occupancy trigger (bytes) published by `PacingController`.
    pacing_occupancy_trigger: AtomicUsize,
    /// Lock-free cached DATAS soft heap target (bytes) published by `PacingController`.
    pacing_soft_heap_target: AtomicUsize,
    /// Dynamic effective tenuring age (`1..=6`) published by `PacingController`.
    effective_promotion_age: AtomicUsize,
    /// Tracked old-generation live bytes (reconciled on Full GC, updated on promotion/pretenuring).
    old_gen_bytes: AtomicUsize,
    /// Adaptive G1-style Initiating Heap Occupancy threshold (bytes) for old/full GC.
    ihop_bytes: AtomicUsize,
    /// Next cumulative allocation byte mark at which to sample allocation rate.
    pacing_next_sample_bytes: AtomicU64,
    /// DATAS dynamic active worker target (`1..=max_workers`). Workers with `worker_id >= target`
    /// stay parked on `cycle_cv` at zero CPU cost until heap load justifies scaling up.
    active_worker_target: AtomicUsize,
    /// Automatic maximum worker pool size (`clamp(available_parallelism / 2, 1, 8)`).
    max_auto_workers: usize,
    /// True after `start()` or `start_lazy()` has enabled background worker spawning (cleared by `stop()`).
    #[cfg(all(not(target_family = "wasm"), not(miri)))]
    workers_started: AtomicBool,
    /// True once at least one native background GC worker thread has actually been spawned.
    #[cfg(all(not(target_family = "wasm"), not(miri)))]
    workers_spawned: AtomicBool,
    /// Worker shutdown flag.
    shutdown: AtomicBool,
    /// Set if any background worker unwinds due to a panic so callers never spin forever.
    worker_panicked: AtomicBool,
    /// Native background collector worker join handles.
    #[cfg(not(target_family = "wasm"))]
    workers: Mutex<Vec<thread::JoinHandle<()>>>,
    /// Optional cross-platform mutator stall recorder (feature-gated).
    #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
    pause_recorder: Option<Arc<crate::pause_recorder::PauseRecorder>>,
}

// SAFETY: `GarbageCollector` synchronizes all internal heap pointers and state atomically or via locks.
unsafe impl Send for GarbageCollector {}
// SAFETY: all methods on `&GarbageCollector` are thread-safe.
unsafe impl Sync for GarbageCollector {}

impl std::fmt::Debug for GarbageCollector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GarbageCollector")
            .field("managed_bytes", &self.managed_bytes())
            .field("live_objects", &self.live_objects.load(Ordering::Relaxed))
            .field("max_heap_bytes", &self.config.max_heap_bytes)
            .finish_non_exhaustive()
    }
}

impl GarbageCollector {
    /// Creates a new `GarbageCollector` with default configuration.
    #[must_use]
    pub fn new() -> Arc<Self> {
        Self::with_config(Configuration::default())
    }

    /// Creates a new `GarbageCollector` with the given `configuration`.
    ///
    /// # Panics
    /// Panics if OS virtual arena reservation fails.
    #[expect(clippy::expect_used, reason = "constructor API is infallible")]
    #[must_use]
    pub fn with_config(configuration: Configuration) -> Arc<Self> {
        let arena =
            Arena::new(configuration.max_heap_bytes).expect("failed to initialize Immix GC arena");
        Self::with_config_and_arena(configuration, arena)
    }

    #[cfg(all(test, unix, target_pointer_width = "64", not(miri)))]
    #[expect(clippy::expect_used, reason = "test helper constructor")]
    pub(crate) fn with_config_and_reserved_bytes(
        configuration: Configuration,
        reserved_bytes: usize,
    ) -> Arc<Self> {
        let arena = Arena::new_with_reserved_bytes(configuration.max_heap_bytes, reserved_bytes)
            .expect("failed to initialize test Immix GC arena");
        Self::with_config_and_arena(configuration, arena)
    }

    fn with_config_and_arena(configuration: Configuration, arena: Arena) -> Arc<Self> {
        #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
        let pause_recorder = configuration.pause_recorder.clone();
        let max_auto_workers = auto_max_worker_count();
        let pacing = PacingController::new(&configuration, max_auto_workers);
        let initial_thresholds = pacing.initial_thresholds();
        let initial_worker_target = pacing.active_worker_target();
        let initial_promotion_age = pacing.effective_promotion_age();
        let initial_ihop_bytes = pacing.ihop_bytes();
        let gc = Arc::new(Self {
            self_weak: OnceLock::new(),
            config: configuration,
            arena,
            types: TypeTable::new(),
            global_roots: GlobalRoots::new(),
            handshake: HandshakeCoordinator::new(),
            satb_active: AtomicU8::new(0),
            active_mark_barriers: AtomicUsize::new(0),
            alloc_mark_word: AtomicU64::new(0),
            active_kind: AtomicU8::new(0),
            cycle_active: AtomicBool::new(false),
            active_cycle_id: AtomicU64::new(0),
            tams_cycle_id: AtomicU64::new(0),
            objects_marked_total: AtomicUsize::new(0),
            managed_bytes: AtomicUsize::new(0),
            allocation_debt: AtomicUsize::new(0),
            cumulative_allocated: AtomicU64::new(0),
            live_objects: AtomicUsize::new(0),
            peak_heap_bytes: AtomicUsize::new(0),
            verbose: AtomicBool::new(false),
            step_lock: Mutex::new(()),
            bias_revoke_lock: Mutex::new(()),
            cycle: Mutex::new(CycleState::default()),
            cycle_cv: Condvar::new(),
            work_pool: MarkWorkPool::new(),
            fallback: Mutex::new(None),
            old_tlab: Mutex::new(OldAlloc::default()),
            reference_lock: Mutex::new(()),
            weak_slots: Mutex::new(Vec::new()),
            flat_refs: Mutex::new(Vec::new()),
            has_foreign_slots: AtomicBool::new(false),
            foreign_slots: Mutex::new(HashMap::new()),
            pending_refs: Mutex::new(VecDeque::new()),
            pending_wakers: Mutex::new(Vec::new()),
            handle_index: RwLock::new(HashMap::new()),
            has_handle_reclaim_hooks: AtomicBool::new(false),
            handle_reclaim_hooks: RwLock::new(Vec::new()),
            has_class_unloading_hooks: AtomicBool::new(false),
            class_unloading_hooks: RwLock::new(Vec::new()),
            heap_owners: Mutex::new(HashMap::new()),
            stats: Mutex::new(Statistics::default()),
            diagnostics: Arc::new(Counters::default()),
            recent_cycles: Mutex::new(CycleSummaryRing::new()),
            pacing: Mutex::new(pacing),
            pacing_debt_trigger: AtomicUsize::new(initial_thresholds.debt_trigger),
            pacing_occupancy_trigger: AtomicUsize::new(initial_thresholds.occupancy_trigger),
            pacing_soft_heap_target: AtomicUsize::new(initial_thresholds.soft_heap_target),
            effective_promotion_age: AtomicUsize::new(initial_promotion_age),
            old_gen_bytes: AtomicUsize::new(0),
            ihop_bytes: AtomicUsize::new(initial_ihop_bytes),
            pacing_next_sample_bytes: AtomicU64::new(ALLOC_SAMPLE_STRIDE_BYTES),
            active_worker_target: AtomicUsize::new(initial_worker_target),
            max_auto_workers,
            #[cfg(all(not(target_family = "wasm"), not(miri)))]
            workers_started: AtomicBool::new(false),
            #[cfg(all(not(target_family = "wasm"), not(miri)))]
            workers_spawned: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            worker_panicked: AtomicBool::new(false),
            #[cfg(not(target_family = "wasm"))]
            workers: Mutex::new(Vec::new()),
            #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
            pause_recorder,
        });
        let _ = gc.self_weak.set(Arc::downgrade(&gc));
        // Initialize fallback TLAB for unscoped allocations.
        let slot = gc.handshake.register();
        let tlab = Tlab::new(&gc, &slot);
        *lock(&gc.fallback) = Some(FallbackAlloc { slot, tlab });
        gc
    }

    fn weak_self(&self) -> Weak<Self> {
        self.self_weak.get().cloned().unwrap_or_default()
    }

    /// Returns a strong `Arc<Self>` handle to this collector.
    #[inline]
    #[must_use]
    pub fn self_arc(&self) -> Option<Arc<Self>> {
        self.self_weak.get()?.upgrade()
    }

    /// Returns the underlying Immix [`Arena`].
    #[inline]
    #[must_use]
    pub const fn arena(&self) -> &Arena {
        &self.arena
    }

    /// Returns the flat JVM [`TypeTable`] for this collector.
    #[inline]
    #[must_use]
    pub const fn types(&self) -> &TypeTable {
        &self.types
    }

    /// Registers a flat JVM class/array layout descriptor and returns its nonzero `u32` ID.
    pub fn register_type(&self, descriptor: TypeDescriptor) -> u32 {
        self.types.register(descriptor)
    }

    /// Associates unloadable class mirror headers with `type_id` so live instances/arrays
    /// keep their defining `Class` mirror reachable during Full GC marking.
    pub fn set_type_unloadable_mirrors(
        &self,
        type_id: u32,
        mirror: *mut ObjectHeader,
        base_mirror: *mut ObjectHeader,
    ) {
        self.types
            .set_unloadable_mirrors(type_id, mirror, base_mirror);
    }

    /// Unregisters and recycles a dynamic `TypeTable` slot after Full GC sweep guarantees no
    /// live heap object or inline cache still references `type_id`.
    pub fn unregister_type(&self, type_id: u32) -> bool {
        self.types.unregister(type_id)
    }

    /// Returns the zero-STW [`HandshakeCoordinator`].
    #[inline]
    #[must_use]
    pub const fn handshake(&self) -> &HandshakeCoordinator {
        &self.handshake
    }

    /// Raw pointer to `satb_active` for 1-instruction JIT write barrier polling.
    #[inline]
    #[must_use]
    pub const fn satb_active_ptr(&self) -> *const AtomicU8 {
        std::ptr::from_ref(&self.satb_active)
    }

    /// Current `mark_word` base written to newly allocated objects.
    #[inline]
    #[must_use]
    pub fn current_alloc_mark_word(&self) -> u64 {
        self.alloc_mark_word.load(Ordering::Acquire)
    }

    /// Current monotonic GC cycle ID for G1-TAMS birth stamping & LOS marking.
    #[inline]
    #[must_use]
    pub fn current_cycle_id(&self) -> u64 {
        self.active_cycle_id.load(Ordering::Acquire)
    }

    /// Post-`RootScan` G1-TAMS cycle ID (`0` during `Idle`/`RootScan`, `cycle_id` once `RootScan`
    /// handshake has completed).
    #[inline]
    #[must_use]
    pub fn current_tams_cycle_id(&self) -> u64 {
        self.tams_cycle_id.load(Ordering::Acquire)
    }

    /// Returns the optional cross-platform mutator stall recorder when the feature is enabled.
    #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
    #[must_use]
    pub fn pause_recorder(&self) -> Option<&crate::pause_recorder::PauseRecorder> {
        self.pause_recorder.as_deref()
    }

    /// Returns a point-in-time diagnostics and latency histogram snapshot.
    #[must_use]
    pub fn diagnostics(&self) -> Diagnostics {
        let mut snap = self.diagnostics.snapshot(self.config.diagnostics);
        snap.execution_contexts = self.handshake.active_mutators();
        snap.root_registrations = self.global_roots.total_registrations();
        let (round_hist, ttsp_hist) = self.handshake.histogram_snapshots();
        snap.handshake_round = round_hist;
        snap.handshake_ttsp = ttsp_hist;
        snap
    }

    /// Returns the monotonically increasing count of GC cycles started by this collector.
    #[inline]
    #[must_use]
    pub fn cycle_count(&self) -> u64 {
        self.active_cycle_id.load(Ordering::Relaxed)
    }

    /// Returns a snapshot of the most recent completed GC cycle summaries (oldest to newest,
    /// capped at [`crate::CYCLE_SUMMARY_RING_CAPACITY`]).
    #[must_use]
    pub fn recent_cycles(&self) -> Vec<CycleSummary> {
        lock(&self.recent_cycles).snapshot()
    }

    /// Drains all newly completed [`CycleSummary`] records since the previous drain call
    /// (intended for streaming JFR `jdk.GarbageCollection` / `jdk.GCPhaseConcurrent` emitters).
    #[must_use]
    pub fn drain_completed_cycles(&self) -> Vec<CycleSummary> {
        lock(&self.recent_cycles).drain_new()
    }

    /// Returns a monotonic timestamp only when `config.diagnostics` is enabled (zero cost when off).
    #[inline]
    pub(crate) fn diagnostics_timestamp(&self) -> Option<Instant> {
        self.config
            .diagnostics
            .then(crate::diagnostics::now)
            .flatten()
    }

    /// Records a completed TLAB slow-path refill latency sample when diagnostics are enabled.
    #[inline]
    pub(crate) fn record_tlab_refill_latency(&self, started: Option<Instant>) {
        if self.config.diagnostics {
            self.diagnostics
                .tlab_refill
                .record_duration(started.map(|t| t.elapsed()));
        }
    }

    /// Records a bounded mutator assist duration sample when diagnostics are enabled.
    #[inline]
    pub(crate) fn record_mutator_assist_latency(&self, started: Option<Instant>) {
        if self.config.diagnostics {
            self.diagnostics
                .mutator_assist
                .record_duration(started.map(|t| t.elapsed()));
        }
        if self.cycle_active.load(Ordering::Relaxed)
            && let Ok(mut cycle) = self.cycle.try_lock()
        {
            cycle.cycle_assist_steps = cycle.cycle_assist_steps.saturating_add(1);
        }
    }

    /// Records an allocation-stall recovery duration into the end-to-end histogram.
    #[inline]
    pub(crate) fn record_allocation_stall_latency(&self, started: Option<Instant>) {
        if self.config.diagnostics {
            self.diagnostics
                .allocation_stall
                .record_duration(started.map(|t| t.elapsed()));
        }
    }

    /// Returns `true` while a collection cycle is currently in progress.
    #[inline]
    #[must_use]
    pub fn is_cycle_active(&self) -> bool {
        self.cycle_active.load(Ordering::Acquire)
    }

    /// Returns the current live managed heap bytes (lock-free atomic read).
    #[inline]
    #[must_use]
    pub fn live_bytes(&self) -> usize {
        self.managed_bytes.load(Ordering::Relaxed)
    }

    /// Returns true if execution contexts are supported (always true on Immix).
    #[must_use]
    pub const fn execution_contexts_enabled(&self) -> bool {
        true
    }

    /// Registers a new thread/task [`ExecutionContext`] with its own TLAB, `HandleScope` storage,
    /// SATB buffer, and zero-STW handshake slot.
    ///
    /// # Panics
    /// Panics if called after the collector's owning `Arc` has been dropped.
    #[expect(
        clippy::expect_used,
        reason = "collector always holds weak self while alive"
    )]
    #[must_use]
    pub fn register_context(&self) -> ExecutionContext {
        let arc = self
            .weak_self()
            .upgrade()
            .expect("GarbageCollector self Arc missing");
        ExecutionContext::new(arc)
    }

    // -----------------------------------------------------------------------
    // Background Worker Lifecycle (Native) & Cooperative Control (Wasm)
    // -----------------------------------------------------------------------

    /// Number of currently spawned native background collector workers.
    #[must_use]
    pub fn registered_workers(&self) -> usize {
        #[cfg(not(target_family = "wasm"))]
        {
            lock(&self.workers).len()
        }
        #[cfg(target_family = "wasm")]
        {
            0
        }
    }

    /// Current DATAS active worker target governing how many background workers participate
    /// in concurrent marking and sweeping (`1..=max_workers`).
    #[must_use]
    pub fn active_worker_target(&self) -> usize {
        self.active_worker_target.load(Ordering::Acquire)
    }

    /// Current DATAS dynamic soft heap target in bytes.
    #[must_use]
    pub fn soft_heap_target_bytes(&self) -> usize {
        self.pacing_soft_heap_target.load(Ordering::Relaxed)
    }

    /// Current effective tenuring age governing young->old promotion (`1..=6` when
    /// `adaptive_tenuring` is enabled, or pinned `config.promotion_age`).
    #[must_use]
    pub fn effective_promotion_age(&self) -> usize {
        self.effective_promotion_age.load(Ordering::Relaxed).max(1)
    }

    /// Tracked old-generation live bytes (used by G1-style IHOP old-gen triggering).
    #[must_use]
    pub fn old_gen_bytes(&self) -> usize {
        self.old_gen_bytes.load(Ordering::Relaxed)
    }

    /// Current G1-style Initiating Heap Occupancy threshold (bytes) for concurrent old/full GC.
    #[must_use]
    pub fn ihop_threshold_bytes(&self) -> usize {
        self.ihop_bytes.load(Ordering::Relaxed)
    }

    #[inline]
    pub(super) fn publish_pacing_thresholds(&self, thresholds: PacingThresholds) {
        self.pacing_debt_trigger
            .store(thresholds.debt_trigger, Ordering::Relaxed);
        self.pacing_occupancy_trigger
            .store(thresholds.occupancy_trigger, Ordering::Relaxed);
        self.pacing_soft_heap_target
            .store(thresholds.soft_heap_target, Ordering::Relaxed);
    }

    /// Lazily spawns additional background workers up to `target` when `start()` is active and
    /// `config.threads == 0` (DATAS dynamic pool scaling without wasting threads on small heaps).
    #[cfg_attr(
        any(target_family = "wasm", miri),
        expect(
            clippy::unused_self,
            reason = "native targets spawn background GC workers while Wasm/Miri run cooperatively"
        )
    )]
    pub(super) fn ensure_workers_for_target(&self, target: usize) {
        #[cfg(all(not(target_family = "wasm"), not(miri)))]
        {
            if !self.workers_started.load(Ordering::Acquire)
                || self.shutdown.load(Ordering::Acquire)
            {
                return;
            }
            let cap = if self.config.threads == 0 {
                self.max_auto_workers
            } else {
                self.config.threads.clamp(1, MAX_WORKERS_CAP)
            };
            let desired = target.clamp(1, cap);
            let mut workers = lock(&self.workers);
            if !self.workers_started.load(Ordering::Acquire)
                || self.shutdown.load(Ordering::Acquire)
                || workers.len() >= desired
            {
                return;
            }
            let Some(gc) = self.weak_self().upgrade() else {
                return;
            };
            while workers.len() < desired {
                let idx = workers.len();
                let worker_gc = Arc::downgrade(&gc);
                let builder = thread::Builder::new().name(format!("ristretto-gc-{idx}"));
                if let Ok(handle) = builder.spawn(move || worker_loop(&worker_gc, idx)) {
                    workers.push(handle);
                    self.workers_spawned.store(true, Ordering::Release);
                } else {
                    break;
                }
            }
        }
        #[cfg(any(target_family = "wasm", miri))]
        {
            let _ = target;
        }
    }

    /// Spawns the initial background worker thread(s) on first GC demand when [`Self::start_lazy`]
    /// enabled workers without eagerly creating OS threads at VM startup.
    #[inline]
    #[cfg_attr(
        any(target_family = "wasm", miri),
        expect(
            clippy::unused_self,
            reason = "Background worker threads are only spawned on native non-Miri targets"
        )
    )]
    fn ensure_initial_workers(&self) {
        #[cfg(all(not(target_family = "wasm"), not(miri)))]
        if !self.workers_spawned.load(Ordering::Relaxed) {
            self.ensure_initial_workers_cold();
        }
    }

    #[cfg(all(not(target_family = "wasm"), not(miri)))]
    #[cold]
    #[inline(never)]
    fn ensure_initial_workers_cold(&self) {
        if self.workers_started.load(Ordering::Acquire)
            && !self.workers_spawned.load(Ordering::Acquire)
            && !self.shutdown.load(Ordering::Acquire)
        {
            let count = if self.config.threads == 0 {
                self.active_worker_target
                    .load(Ordering::Acquire)
                    .clamp(1, self.max_auto_workers)
            } else {
                self.config.threads.min(MAX_WORKERS_CAP)
            };
            self.ensure_workers_for_target(count);
        }
    }

    /// Enables native background collector workers lazily, deferring OS thread creation until
    /// the first GC cycle is actually requested. Short-lived programs that never trigger a
    /// collection pay zero thread-spawn and thread-join overhead.
    pub fn start_lazy(&self) {
        #[cfg(all(not(target_family = "wasm"), not(miri)))]
        {
            if !self.shutdown.load(Ordering::Acquire) {
                self.workers_started.store(true, Ordering::Release);
            }
        }
    }

    /// Starts native background collector worker thread(s). No-op on Wasm or Miri.
    pub fn start(&self) {
        #[cfg(all(not(target_family = "wasm"), not(miri)))]
        {
            let mut workers = lock(&self.workers);
            if !workers.is_empty() || self.shutdown.load(Ordering::Acquire) {
                return;
            }
            let Some(gc) = self.weak_self().upgrade() else {
                return;
            };
            self.workers_started.store(true, Ordering::Release);
            let count = if self.config.threads == 0 {
                self.active_worker_target
                    .load(Ordering::Acquire)
                    .clamp(1, self.max_auto_workers)
            } else {
                self.config.threads.min(MAX_WORKERS_CAP)
            };
            for idx in 0..count {
                let worker_gc = Arc::downgrade(&gc);
                let builder = thread::Builder::new().name(format!("ristretto-gc-{idx}"));
                if let Ok(handle) = builder.spawn(move || worker_loop(&worker_gc, idx)) {
                    workers.push(handle);
                    self.workers_spawned.store(true, Ordering::Release);
                }
            }
        }
    }

    /// Stops all native background collector worker threads without running final teardown
    /// collections (intended for VM / collector drop where the arena is about to be reclaimed).
    ///
    /// # Errors
    /// Returns [`crate::Error::SyncError`] if a worker thread panicked.
    pub fn stop_workers(&self) -> Result<()> {
        #[cfg(all(not(target_family = "wasm"), not(miri)))]
        {
            self.workers_started.store(false, Ordering::Release);
            self.workers_spawned.store(false, Ordering::Release);
        }
        self.shutdown.store(true, Ordering::Release);
        {
            let _guard = lock(&self.cycle);
            self.cycle_cv.notify_all();
        }
        #[cfg(not(target_family = "wasm"))]
        {
            let current_tid = thread::current().id();
            let handles: Vec<thread::JoinHandle<()>> = lock(&self.workers).drain(..).collect();
            for handle in handles {
                if handle.thread().id() == current_tid {
                    continue;
                }
                handle
                    .join()
                    .map_err(|_| Error::SyncError("GC worker thread panicked".to_owned()))?;
            }
        }
        let reset_target = if self.config.threads == 0 {
            1
        } else {
            self.config.threads.clamp(1, MAX_WORKERS_CAP)
        };
        self.active_worker_target
            .store(reset_target, Ordering::Release);
        self.shutdown.store(false, Ordering::Release);
        Ok(())
    }

    /// Stops all native background collector workers cleanly after draining unreachable objects.
    ///
    /// # Errors
    /// Returns [`crate::Error::SyncError`] if a worker thread panicked.
    pub fn stop(&self) -> Result<()> {
        self.stop_workers()?;
        let was_mid_cycle = lock(&self.cycle).stage != CycleStage::Idle;
        if was_mid_cycle {
            let _ = self.collect_full();
        }
        // Run full collections until live objects reach zero or stop decreasing (handles
        // multi-cycle reference/finalizer teardown such as `Final`/`PhantomRetained` owners).
        for _ in 0..8 {
            let before = self.live_objects.load(Ordering::Relaxed);
            if before == 0 {
                break;
            }
            let _ = self.collect_full();
            if self.live_objects.load(Ordering::Relaxed) >= before {
                break;
            }
        }
        Ok(())
    }

    /// Registers a callback invoked during sweep whenever a handle-registered object is reclaimed.
    pub fn register_handle_reclaim_hook(&self, hook: HandleReclaimHook) {
        self.handle_reclaim_hooks
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(hook);
        self.has_handle_reclaim_hooks.store(true, Ordering::Release);
    }

    /// Registers a VM class-unloading hook participating in Young root scanning, Full GC
    /// conditional reachability fixpoint marking, and post-sweep reclamation.
    pub fn register_class_unloading_hook(&self, hook: Arc<dyn ClassUnloadingHook>) {
        self.class_unloading_hooks
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(hook);
        self.has_class_unloading_hooks
            .store(true, Ordering::Release);
    }

    /// Registers a VM metadata owner whose roots will be released during shutdown.
    pub fn register_heap_owner<T: HeapOwner + 'static>(&self, owner: &Arc<T>) {
        let key = Arc::as_ptr(owner).cast::<()>() as usize;
        let mut owners = lock(&self.heap_owners);
        if owners
            .get(&key)
            .is_some_and(|existing| existing.strong_count() > 0)
        {
            return;
        }
        let weak: Weak<dyn HeapOwner> = Arc::downgrade(owner) as Weak<dyn HeapOwner>;
        owners.insert(key, weak);
    }

    /// Releases all registered VM heap-owner roots (called during VM shutdown).
    pub fn release_vm_roots(&self) {
        let owners: Vec<Arc<dyn HeapOwner>> = {
            let mut guard = lock(&self.heap_owners);
            guard
                .drain()
                .filter_map(|(_, weak)| weak.upgrade())
                .collect()
        };
        for owner in owners {
            owner.release_heap_roots();
        }
    }

    // -----------------------------------------------------------------------
    // Collection Triggers & Incremental State Machine
    // -----------------------------------------------------------------------

    /// Requests a background concurrent collection cycle (non-blocking).
    pub fn collect(&self) {
        self.request_collection_with_reason(CollectionKind::Full, CycleTriggerReason::Explicit);
    }

    /// Requests a minor/young collection cycle (non-blocking).
    pub fn collect_young(&self) {
        self.request_collection_with_reason(CollectionKind::Young, CycleTriggerReason::Explicit);
    }

    /// Requests an old/full collection cycle (non-blocking).
    pub fn collect_old(&self) {
        self.request_collection_with_reason(CollectionKind::Full, CycleTriggerReason::Explicit);
    }

    pub(super) fn request_collection(&self, kind: CollectionKind) {
        self.request_collection_with_reason(kind, CycleTriggerReason::AllocationDebt);
    }

    pub(super) fn request_collection_with_reason(
        &self,
        kind: CollectionKind,
        reason: CycleTriggerReason,
    ) {
        self.ensure_initial_workers();
        let mut cycle = lock(&self.cycle);
        match kind {
            CollectionKind::Young => cycle.pending_young = true,
            CollectionKind::Full => cycle.pending_full = true,
        }
        cycle.pending_trigger = reason;
        self.cycle_cv.notify_all();
    }

    /// Runs a complete full collection cycle synchronously to completion (including sweeps and drops).
    ///
    /// # Errors
    /// Returns an error if synchronization fails.
    pub fn collect_full(&self) -> Result<()> {
        self.diagnostics
            .full_collection_calls
            .fetch_add(1, Ordering::Relaxed);
        self.run_collection_to_completion(CollectionKind::Full)
    }

    /// Runs a complete full collection cycle cooperatively, yielding between bounded steps.
    ///
    /// # Errors
    /// Returns an error if synchronization fails.
    pub async fn collect_full_async(&self) -> Result<()> {
        self.ensure_initial_workers();
        self.diagnostics
            .async_collection_calls
            .fetch_add(1, Ordering::Relaxed);
        let target_gen = {
            let mut cycle = lock(&self.cycle);
            cycle.pending_full = true;
            self.cycle_cv.notify_all();
            cycle.full_generation + 1
        };
        YieldOnce::default().await;
        loop {
            if self.worker_panicked.load(Ordering::Acquire) {
                return Err(Error::SyncError("GC worker thread panicked".to_owned()));
            }
            let done = lock(&self.cycle).full_generation >= target_gen;
            if done {
                return Ok(());
            }
            let _ = self.step();
            self.diagnostics
                .async_assists
                .fetch_add(1, Ordering::Relaxed);
            if lock(&self.cycle).full_generation >= target_gen {
                return Ok(());
            }
            YieldOnce::default().await;
        }
    }

    fn run_collection_to_completion(&self, kind: CollectionKind) -> Result<()> {
        self.ensure_initial_workers();
        let (target_full, target_total) = {
            let mut cycle = lock(&self.cycle);
            match kind {
                CollectionKind::Full => {
                    cycle.pending_full = true;
                    (Some(cycle.full_generation + 1), cycle.total_generation + 1)
                }
                CollectionKind::Young => {
                    cycle.pending_young = true;
                    (None, cycle.total_generation + 1)
                }
            }
        };
        self.cycle_cv.notify_all();
        loop {
            if self.worker_panicked.load(Ordering::Acquire) {
                return Err(Error::SyncError("GC worker thread panicked".to_owned()));
            }
            {
                let cycle = lock(&self.cycle);
                let satisfied = match target_full {
                    Some(fg) => cycle.full_generation >= fg,
                    None => cycle.total_generation >= target_total,
                };
                if satisfied && cycle.stage == CycleStage::Idle {
                    return Ok(());
                }
            }
            let _ = self.step();
        }
    }

    /// Services any pending handshake safepoint on this thread's attached slot so waiting on
    /// collector locks can never deadlock against a concurrent handshake.
    #[inline]
    fn poll_current_thread_safepoint(&self) {
        let self_slot = crate::handshake::current_attached_slot()
            .or_else(current_thread_slot)
            .map(|ptr| {
                // SAFETY: active thread's attach guard keeps slot alive.
                unsafe { &*ptr }
            });
        if let Some(slot) = self_slot
            && slot.safepoint_flag.load(Ordering::Acquire) != 0
        {
            #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
            slot.acknowledge_self_with_epoch_recorded(
                self.handshake.epoch_atomic(),
                self.pause_recorder(),
                |hdr| {
                    self.enqueue_mark_root(hdr);
                },
            );
            #[cfg(not(all(feature = "pause-recorder", target_has_atomic = "64")))]
            slot.acknowledge_self_with_epoch(self.handshake.epoch_atomic(), |hdr| {
                self.enqueue_mark_root(hdr);
            });
            self.handshake.record_mutator_ttsp();
        }
    }

    /// Acquires `self.step_lock` without deadlocking if this thread is an attached mutator.
    /// Detached threads (including background GC workers) block directly on the mutex.
    fn acquire_step_lock(&self) -> MutexGuard<'_, ()> {
        if crate::handshake::current_attached_slot().is_none() && current_thread_slot().is_none() {
            return lock(&self.step_lock);
        }
        loop {
            match self.step_lock.try_lock() {
                Ok(guard) => return guard,
                Err(std::sync::TryLockError::Poisoned(err)) => return err.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => {
                    self.poll_current_thread_safepoint();
                    #[cfg(not(target_family = "wasm"))]
                    thread::yield_now();
                }
            }
        }
    }

    /// Executes one bounded incremental collection step (used by Wasm cooperative callers,
    /// native background workers, and mutator assist).
    ///
    /// Marking and sweeping execute concurrently across all background workers without holding
    /// `step_lock`; phase transitions (`Idle -> RootScan`, `RootScan`, `Remark`, `RefProcess`)
    /// serialize under `step_lock`.
    ///
    /// Returns `true` when no cycle is currently active (`CycleStage::Idle`) and no pending
    /// request remains.
    pub fn step(&self) -> bool {
        match self.step_inner() {
            StepOutcome::Idle => true,
            StepOutcome::Progressed => false,
            StepOutcome::WaitPeers => {
                #[cfg(not(target_family = "wasm"))]
                thread::yield_now();
                false
            }
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "parallel mark/sweep dispatch alongside serialized phase transitions"
    )]
    fn step_inner(&self) -> StepOutcome {
        enum ParallelWork {
            Prepare(CollectionKind, u64, Vec<*mut BlockHeader>),
            Mark(CollectionKind, u64),
            Sweep(CollectionKind, u64, Vec<*mut BlockHeader>),
            FinishSweep(CollectionKind, u64),
            WaitPeers,
            Serialized,
        }

        if self.worker_panicked.load(Ordering::Acquire) {
            return StepOutcome::Idle;
        }

        let _measure = self
            .diagnostics
            .caller_steps
            .measure(self.config.diagnostics);
        #[cfg(not(target_family = "wasm"))]
        let step_start = crate::diagnostics::now();
        #[cfg(target_family = "wasm")]
        let step_start = self
            .config
            .diagnostics
            .then(crate::diagnostics::now)
            .flatten();

        // Fast parallel path for `Preparing`, `Marking`, and `Sweeping` (zero `step_lock`!).

        let work = {
            let mut cycle = lock(&self.cycle);
            match cycle.stage {
                CycleStage::Preparing => {
                    let total = cycle.prep_blocks.len();
                    let start = cycle.prep_cursor;
                    let end = start.saturating_add(PREP_BATCH_SIZE).min(total);
                    if start < end {
                        cycle.prep_cursor = end;
                        cycle.active_preppers += 1;
                        let batch = cycle
                            .prep_blocks
                            .get(start..end)
                            .map_or_else(Vec::new, <[_]>::to_vec);
                        ParallelWork::Prepare(cycle.kind, cycle.cycle_id, batch)
                    } else if cycle.active_preppers == 0 {
                        self.finish_preparing_locked(&mut cycle);
                        ParallelWork::Serialized
                    } else {
                        ParallelWork::WaitPeers
                    }
                }
                CycleStage::Marking => {
                    if self.work_pool.has_work() {
                        cycle.active_markers += 1;
                        ParallelWork::Mark(cycle.kind, cycle.cycle_id)
                    } else if cycle.active_markers == 0 && self.work_pool.is_all_empty() {
                        if let Some(started) = cycle.marking_started_at.take() {
                            let elapsed = started.elapsed();
                            let ns = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
                            cycle.marking_ns = cycle.marking_ns.saturating_add(ns);
                            if self.config.diagnostics {
                                self.diagnostics.phase_marking.record_ns(ns);
                            }
                        } else if self.config.diagnostics {
                            self.diagnostics.phase_marking.record_duration(None);
                        }
                        cycle.stage = CycleStage::Remark;
                        self.cycle_cv.notify_all();
                        ParallelWork::Serialized
                    } else if cycle.active_markers == 0 {
                        cycle.active_markers += 1;
                        ParallelWork::Mark(cycle.kind, cycle.cycle_id)
                    } else {
                        ParallelWork::WaitPeers
                    }
                }
                CycleStage::Sweeping => {
                    let total = cycle.sweep_blocks.len();
                    let start = cycle.sweep_cursor;
                    let end = start.saturating_add(SWEEP_BATCH_SIZE).min(total);
                    if start < end {
                        cycle.sweep_cursor = end;
                        cycle.active_sweepers += 1;
                        let batch = cycle
                            .sweep_blocks
                            .get(start..end)
                            .map_or_else(Vec::new, <[_]>::to_vec);
                        ParallelWork::Sweep(cycle.kind, cycle.cycle_id, batch)
                    } else if cycle.active_sweepers == 0 {
                        if let Some(started) = cycle.sweeping_started_at.take() {
                            let elapsed = started.elapsed();
                            let ns = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
                            cycle.sweeping_ns = cycle.sweeping_ns.saturating_add(ns);
                            if self.config.diagnostics {
                                self.diagnostics.phase_sweeping.record_ns(ns);
                            }
                        } else if self.config.diagnostics {
                            self.diagnostics.phase_sweeping.record_duration(None);
                        }
                        cycle.stage = CycleStage::Finishing;
                        ParallelWork::FinishSweep(cycle.kind, cycle.cycle_id)
                    } else {
                        ParallelWork::WaitPeers
                    }
                }
                CycleStage::Finishing => ParallelWork::WaitPeers,
                CycleStage::Idle
                | CycleStage::RootScan
                | CycleStage::Remark
                | CycleStage::RefProcess => ParallelWork::Serialized,
            }
        };

        match work {
            ParallelWork::Prepare(kind, cycle_id, batch) => {
                self.execute_prepare_batch_parallel(&batch, kind, cycle_id);
            }
            ParallelWork::Mark(kind, cycle_id) => {
                self.execute_mark_step_parallel(kind, cycle_id);
            }
            ParallelWork::Sweep(kind, cycle_id, batch) => {
                self.execute_sweep_batch_parallel(batch, kind, cycle_id);
            }
            ParallelWork::FinishSweep(kind, cycle_id) => {
                self.finish_sweep_and_close_cycle(kind, cycle_id);
            }
            ParallelWork::WaitPeers => {
                self.poll_current_thread_safepoint();
                return StepOutcome::WaitPeers;
            }
            ParallelWork::Serialized => {
                let step_guard = self.acquire_step_lock();
                let action = {
                    let mut cycle = lock(&self.cycle);
                    match cycle.stage {
                        CycleStage::Idle => {
                            let (next_kind, trigger) = if cycle.pending_full {
                                cycle.pending_full = false;
                                cycle.pending_young = false;
                                (Some(CollectionKind::Full), cycle.pending_trigger)
                            } else if cycle.pending_young {
                                cycle.pending_young = false;
                                let is_default_interval = self.config.full_collection_interval
                                    == crate::config::DEFAULT_FULL_COLLECTION_INTERVAL;
                                let interval_due = self.config.full_collection_interval > 0
                                    && if is_default_interval {
                                        cycle.young_since_full
                                            >= self
                                                .config
                                                .full_collection_interval
                                                .saturating_mul(2)
                                    } else {
                                        cycle.young_since_full
                                            >= self.config.full_collection_interval
                                    };
                                if interval_due {
                                    (Some(CollectionKind::Full), CycleTriggerReason::FullInterval)
                                } else {
                                    (Some(CollectionKind::Young), cycle.pending_trigger)
                                }
                            } else {
                                (None, cycle.pending_trigger)
                            };
                            let Some(kind) = next_kind else {
                                return StepOutcome::Idle;
                            };
                            drop(cycle);
                            self.retire_idle_and_self_tlabs();
                            let mut cycle = lock(&self.cycle);
                            if cycle.stage != CycleStage::Idle {
                                return StepOutcome::Progressed;
                            }
                            if let Some(batch) = self.begin_cycle_locked(&mut cycle, kind, trigger)
                            {
                                StepAction::PrepareBatch(kind, cycle.cycle_id, batch)
                            } else {
                                StepAction::RootScan(kind, cycle.cycle_id)
                            }
                        }
                        CycleStage::RootScan => StepAction::RootScan(cycle.kind, cycle.cycle_id),
                        CycleStage::Remark => StepAction::Remark(cycle.kind, cycle.cycle_id),
                        CycleStage::RefProcess => {
                            StepAction::RefProcess(cycle.kind, cycle.cycle_id)
                        }
                        CycleStage::Preparing
                        | CycleStage::Marking
                        | CycleStage::Sweeping
                        | CycleStage::Finishing => {
                            return StepOutcome::Progressed;
                        }
                    }
                };

                match action {
                    StepAction::PrepareBatch(kind, cycle_id, batch) => {
                        // Release `step_lock` before running parallel bitmap clearing so peer
                        // workers can help prepare and immediately enter `RootScan` when done.
                        drop(step_guard);
                        self.execute_prepare_batch_parallel(&batch, kind, cycle_id);
                    }
                    StepAction::RootScan(kind, cycle_id) => self.execute_root_scan(kind, cycle_id),
                    StepAction::Remark(kind, cycle_id) => self.execute_remark(kind, cycle_id),
                    StepAction::RefProcess(kind, cycle_id) => {
                        self.execute_ref_process(kind, cycle_id);
                    }
                }
            }
        }

        {
            let mut stats = lock(&self.stats);
            stats.collection_steps = stats.collection_steps.saturating_add(1);
            if let Some(started) = step_start {
                let elapsed = started.elapsed();
                stats.max_step_duration = Some(
                    stats
                        .max_step_duration
                        .map_or(elapsed, |prev| prev.max(elapsed)),
                );
            }
        }

        let mut cycle = lock(&self.cycle);
        if cycle.stage != CycleStage::Idle {
            cycle.cycle_steps = cycle.cycle_steps.saturating_add(1);
        }
        if cycle.stage == CycleStage::Idle && !cycle.pending_full && !cycle.pending_young {
            StepOutcome::Idle
        } else {
            StepOutcome::Progressed
        }
    }

    /// Retires fallback, old-space, detached, and caller-local TLAB blocks before snapshotting `sweep_blocks`.
    fn retire_idle_and_self_tlabs(&self) {
        if let Ok(mut fb_guard) = self.fallback.try_lock()
            && let Some(fb) = fb_guard.as_mut()
        {
            fb.tlab.retire_block_and_cache(self, &fb.slot);
        }
        if let Ok(mut old_guard) = self.old_tlab.try_lock() {
            old_guard.retire();
        }
        let self_slot = crate::handshake::current_attached_slot()
            .or_else(current_thread_slot)
            .map(|ptr| {
                // SAFETY: current thread's attach guard keeps slot alive.
                unsafe { &*ptr }
            });
        self.handshake.retire_detached_tlabs(self, self_slot);
    }

    fn prepare_block_slice(
        blocks: &[*mut BlockHeader],
        kind: CollectionKind,
        cycle_id: u64,
        sweepable_out: &mut Vec<*mut BlockHeader>,
    ) {
        for &blk in blocks {
            // SAFETY: `blk` is a live block snapshotted from the arena and cannot be freed before Sweep.
            let hdr = unsafe { &*blk };
            if hdr.state.load(Ordering::Acquire) == BLOCK_STATE_ALLOCATING {
                hdr.clear_mark_bitmap();
                hdr.sweep_cycle_id.store(0, Ordering::Release);
                continue;
            }
            let generation = hdr.generation.load(Ordering::Acquire);
            if kind == CollectionKind::Full || generation != GEN_OLD {
                // Sweep both `GEN_YOUNG` and `GEN_MIXED` blocks during Young GC (preserving
                // `old_line_bitmap` on `GEN_MIXED` blocks); sweep all non-allocating blocks on Full.
                let reset_ref_flag = kind == CollectionKind::Full || generation == GEN_YOUNG;
                hdr.prepare_for_cycle(cycle_id, reset_ref_flag);
                sweepable_out.push(blk);
            } else {
                // Pure `GEN_OLD` blocks are never marked during Young GC; skip 64-word bitmap clear!
                hdr.sweep_cycle_id.store(0, Ordering::Release);
            }
        }
    }

    fn finish_preparing_locked(&self, cycle: &mut CycleState) {
        cycle.prep_blocks.clear();
        cycle.prep_cursor = 0;
        // Activate SATB pre-write barrier AFTER all per-block mark bitmaps are zeroed across
        // all workers so zero mutator or marker can observe stale bits or race `clear_mark_bitmap`.
        // Use `SeqCst` on `satb_active` so lock-free static-reference updates (`raw.store(SeqCst)`
        // before unrooting old `GcObject` -> `satb_active.load(Acquire)`) cannot reorder past GC
        // cycle startup.
        self.active_mark_barriers
            .store(MARK_BARRIERS_OPEN, Ordering::Release);
        // Encode `1` for Full GC and `2` for Young GC so JIT SATB write barriers can inline-skip
        // `OLD_BIT` objects during Young collections without crossing FFI (`!= 0` stays true for
        // both, and `1` preserves Full-GC / existing test expectations).
        let satb_mode: u8 = if cycle.kind == CollectionKind::Full {
            1
        } else {
            2
        };
        self.satb_active.store(satb_mode, Ordering::SeqCst);

        if let Some(started) = cycle.prep_started_at.take() {
            let elapsed = started.elapsed();
            let ns = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
            cycle.begin_cycle_ns = cycle.begin_cycle_ns.saturating_add(ns);
            if self.config.diagnostics {
                self.diagnostics.phase_begin_cycle.record_ns(ns);
            }
        } else if self.config.diagnostics {
            self.diagnostics.phase_begin_cycle.record_duration(None);
        }

        cycle.stage = CycleStage::RootScan;
        self.cycle_cv.notify_all();
    }

    fn execute_prepare_batch_parallel(
        &self,
        batch: &[*mut BlockHeader],
        kind: CollectionKind,
        cycle_id: u64,
    ) {
        let mut local_sweepable = Vec::with_capacity(batch.len());
        Self::prepare_block_slice(batch, kind, cycle_id, &mut local_sweepable);

        let mut cycle = lock(&self.cycle);
        cycle.sweep_blocks.extend(local_sweepable);
        cycle.active_preppers = cycle.active_preppers.saturating_sub(1);
        if cycle.stage == CycleStage::Preparing
            && cycle.prep_cursor >= cycle.prep_blocks.len()
            && cycle.active_preppers == 0
        {
            self.finish_preparing_locked(&mut cycle);
        }
    }

    fn begin_cycle_locked(
        &self,
        cycle: &mut CycleState,
        kind: CollectionKind,
        trigger: CycleTriggerReason,
    ) -> Option<Vec<*mut BlockHeader>> {
        let phase_start = crate::diagnostics::now();
        cycle.kind = kind;
        cycle.trigger = trigger;
        cycle.cycle_id = cycle.cycle_id.wrapping_add(1).max(1);
        cycle.started_at = phase_start;
        cycle.used_before = self.managed_bytes.load(Ordering::Relaxed);
        cycle.committed_before = self.committed_heap_bytes();
        cycle.prep_blocks.clear();
        cycle.prep_cursor = 0;
        cycle.active_preppers = 0;
        cycle.prep_started_at = phase_start;
        cycle.sweep_blocks.clear();
        cycle.sweep_cursor = 0;
        cycle.empty_blocks.clear();
        cycle.active_markers = 0;
        cycle.active_sweepers = 0;
        cycle.cycle_freed_bytes = 0;
        cycle.cycle_swept_objects = 0;
        cycle.cycle_promoted_bytes = 0;
        cycle.cycle_old_prev_bytes = 0;
        cycle.cycle_old_dead_bytes = 0;
        cycle.cycle_old_live_bytes = 0;
        cycle.cycle_marked_objects_start = self.objects_marked_total.load(Ordering::Relaxed);
        cycle.cycle_handshakes = 0;
        cycle.cycle_pages_scanned = 0;
        cycle.cycle_assist_steps = 0;
        cycle.cycle_alloc_bytes_start = self.cumulative_allocated.load(Ordering::Relaxed);
        cycle.cycle_steps = 0;
        cycle.begin_cycle_ns = 0;
        cycle.root_scan_ns = 0;
        cycle.marking_ns = 0;
        cycle.remark_ns = 0;
        cycle.ref_process_ns = 0;
        cycle.sweeping_ns = 0;
        cycle.marking_started_at = None;
        cycle.sweeping_started_at = None;
        let _ = self.handshake.take_cycle_max_ttsp_ns();

        self.cycle_active.store(true, Ordering::Release);
        self.active_kind
            .store(u8::from(kind == CollectionKind::Full), Ordering::Release);
        self.active_cycle_id.store(cycle.cycle_id, Ordering::SeqCst);
        // Keep post-RootScan TAMS disabled until RootScan handshake finishes.
        self.tams_cycle_id.store(0, Ordering::Release);
        self.work_pool.clear();
        self.allocation_debt.store(0, Ordering::Relaxed);

        // Drain recyclable pools participating in this cycle before snapshotting sweepable
        // blocks so no TLAB can claim a block concurrently with its sweep! Pure `GEN_OLD`
        // recyclable blocks are untouched by Young GC and stay available across minor cycles.
        if kind == CollectionKind::Full {
            self.arena.clear_all_recyclable_pools();
        } else {
            self.arena.clear_recyclable_pool();
        }

        {
            let mut stats = lock(&self.stats);
            stats.collections_started = stats.collections_started.saturating_add(1);
            stats.last_collection_start = cycle.started_at;
        }

        // G1-TAMS: snapshot ONLY active arena blocks into preparation.
        // Small heaps (`<= PREP_BATCH_SIZE` blocks) prepare inline with zero extra stage transition;
        // larger heaps fan out 32-block slices across `CycleStage::Preparing` for parallel workers
        // and O(1)-bounded cooperative Wasm `step()` slices!
        let blocks = self.arena.snapshot_active_blocks();
        if blocks.len() <= PREP_BATCH_SIZE {
            let mut sweepable = Vec::with_capacity(blocks.len());
            Self::prepare_block_slice(&blocks, kind, cycle.cycle_id, &mut sweepable);
            cycle.sweep_blocks = sweepable;
            self.finish_preparing_locked(cycle);
            None
        } else {
            let first_end = PREP_BATCH_SIZE.min(blocks.len());
            let first_batch = blocks.get(..first_end).map_or_else(Vec::new, <[_]>::to_vec);
            cycle.sweep_blocks.reserve(blocks.len());
            cycle.prep_blocks = blocks;
            cycle.prep_cursor = first_end;
            cycle.active_preppers = 1;
            cycle.stage = CycleStage::Preparing;
            self.cycle_cv.notify_all();
            Some(first_batch)
        }
    }

    // -----------------------------------------------------------------------
    // Statistics & Raw Context Pointer Compatibility
    // -----------------------------------------------------------------------

    /// Returns a snapshot of collector performance and memory statistics.
    ///
    /// # Errors
    /// Never fails on the Immix collector.
    pub fn statistics(&self) -> Result<Statistics> {
        let mut snap = lock(&self.stats).clone();
        snap.objects_marked = self.objects_marked_total.load(Ordering::Relaxed);
        snap.live_objects = self.live_objects.load(Ordering::Relaxed);
        snap.bytes_managed = self.managed_bytes.load(Ordering::Relaxed);
        snap.bytes_live = snap.bytes_managed;
        snap.allocation_debt = self.allocation_debt.load(Ordering::Relaxed);
        snap.bytes_allocated = snap.allocation_debt;
        snap.max_heap_bytes = self.config.max_heap_bytes;
        snap.committed_heap_bytes = self.committed_heap_bytes();
        snap.peak_heap_bytes = self
            .peak_heap_bytes
            .load(Ordering::Relaxed)
            .max(snap.bytes_live);
        snap.total_allocated_bytes = self.cumulative_allocated.load(Ordering::Relaxed);
        let (sp_count, sp_sync, sp_total) = self.handshake.safepoint_stats();
        snap.safepoint_count = sp_count;
        snap.safepoint_sync_time_ns = sp_sync;
        snap.total_safepoint_time_ns = sp_total;
        Ok(snap)
    }

    /// Returns the configured maximum heap size in bytes (`usize::MAX` if unbounded).
    #[must_use]
    pub fn max_heap_bytes(&self) -> usize {
        self.config.max_heap_bytes
    }

    /// Returns the configured initial heap size hint in bytes (`0` if unspecified).
    #[must_use]
    pub fn initial_heap_bytes(&self) -> usize {
        self.config.initial_heap_bytes
    }

    /// Returns the currently committed arena bytes (clamped to at least live bytes, and at most
    /// `max_heap_bytes` when finite).
    #[must_use]
    pub fn committed_heap_bytes(&self) -> usize {
        let live = self.managed_bytes.load(Ordering::Relaxed);
        let committed = self
            .arena
            .committed_blocks()
            .saturating_mul(BLOCK_SIZE)
            .max(live);
        let limit = self.config.max_heap_bytes;
        if limit == usize::MAX {
            committed
        } else {
            committed.min(limit).max(live)
        }
    }

    /// Returns the high-water mark of live managed heap bytes since VM start or last reset.
    #[must_use]
    pub fn peak_heap_bytes(&self) -> usize {
        self.peak_heap_bytes
            .load(Ordering::Relaxed)
            .max(self.managed_bytes.load(Ordering::Relaxed))
    }

    /// Resets the recorded peak heap usage to the current live heap size.
    pub fn reset_peak_heap_bytes(&self) {
        let current = self.managed_bytes.load(Ordering::Relaxed);
        self.peak_heap_bytes.store(current, Ordering::Relaxed);
    }

    /// Returns cumulative bytes allocated across all threads over the collector lifetime.
    #[must_use]
    pub fn total_allocated_bytes(&self) -> u64 {
        self.cumulative_allocated.load(Ordering::Relaxed)
    }

    /// Returns the most recently completed GC cycle record, if any.
    #[must_use]
    pub fn last_gc_record(&self) -> Option<crate::config::GcRecord> {
        lock(&self.stats).last_gc_info
    }

    /// Returns milliseconds elapsed since the most recent full GC finished (or since `vm_start`
    /// if no full GC has completed yet). Returns `0` on clock-free hosts.
    #[must_use]
    pub fn millis_since_last_full_collection(&self, vm_start: Option<Instant>) -> u64 {
        let reference = lock(&self.stats).last_full_collection_end.or(vm_start);
        reference.map_or(0, |t| {
            u64::try_from(t.elapsed().as_millis()).unwrap_or(u64::MAX)
        })
    }

    /// Returns whether verbose GC output is enabled.
    #[must_use]
    pub fn verbose(&self) -> bool {
        self.verbose.load(Ordering::Relaxed)
    }

    /// Sets whether verbose GC output is enabled.
    pub fn set_verbose(&self, enabled: bool) {
        self.verbose.store(enabled, Ordering::Relaxed);
    }

    /// Returns root registry occupancy statistics.
    #[must_use]
    pub fn root_statistics(&self) -> RootStatistics {
        self.global_roots.statistics()
    }

    /// Returns advisory scheduling/pacing statistics.
    #[must_use]
    pub fn scheduling_statistics(&self) -> SchedulingStatistics {
        let pacing = lock(&self.pacing);
        let live = self.managed_bytes.load(Ordering::Relaxed);
        pacing.scheduling_statistics(&self.config, live, 0)
    }

    /// Raw context pointer for JIT/FFI helper bridges.
    #[must_use]
    pub const fn as_context_ptr(&self) -> *const u8 {
        std::ptr::from_ref(self).cast::<u8>()
    }

    /// Reconstructs a shared reference from [`Self::as_context_ptr`].
    ///
    /// # Safety
    /// `ptr` must have been produced by [`Self::as_context_ptr`] on a live collector.
    #[must_use]
    pub unsafe fn from_raw_ptr<'a>(ptr: *const u8) -> &'a Self {
        // SAFETY: caller upholds pointer validity and lifetime.
        unsafe { &*ptr.cast::<Self>() }
    }

    /// Reconstructs a shared reference from a context struct whose first field is `*const GarbageCollector`.
    ///
    /// # Safety
    /// `ptr` must point to a valid struct beginning with a live `*const GarbageCollector`.
    #[must_use]
    pub unsafe fn from_context_struct_ptr<'a>(ptr: *const u8) -> &'a Self {
        // SAFETY: caller guarantees struct begins with a valid `*const Self`.
        let gc_ptr = unsafe { *ptr.cast::<*const Self>() };
        // SAFETY: `gc_ptr` points to a live `GarbageCollector`.
        unsafe { &*gc_ptr }
    }
}

impl Drop for GarbageCollector {
    fn drop(&mut self) {
        let _ = self.stop_workers();
        self.release_vm_roots();

        // Drain any pending reference roots and foreign-collector slot owners before final teardown.
        let pending: Vec<PendingReference> = lock(&self.pending_refs).drain(..).collect();
        for item in pending {
            let _ = self.global_roots.remove(item.root_slot);
        }
        let foreign: Vec<_> = lock(&self.foreign_slots).drain().collect();
        self.has_foreign_slots.store(false, Ordering::Release);
        drop(foreign);

        // Destroy every remaining Rust object with `HAS_DROP_BIT` across all active Immix blocks,
        // arena LOS spans, and external LOS entries so Miri/ASan see zero leaks on drop!
        let blocks = self.arena.snapshot_active_blocks();
        for blk in blocks {
            // SAFETY: collector has exclusive `&mut self` during drop.
            let hdr = unsafe { &*blk };
            let drop_ptr = hdr.drop_list.load(Ordering::Acquire);
            if !drop_ptr.is_null() {
                // SAFETY: `drop_ptr` is valid until `Arena::drop`.
                let list = unsafe { &*drop_ptr };
                let entries: Vec<DropEntry> = lock(&list.entries).drain(..).collect();
                for entry in entries {
                    self.destroy_dead_header(entry.header);
                }
            }
        }
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        {
            let spans = self.arena.snapshot_arena_los_spans();
            for (_, obj_hdr) in spans {
                self.destroy_dead_header(obj_hdr);
            }
        }
        let ext_headers: Vec<*mut ObjectHeader> = lock(&self.arena.external_los)
            .iter()
            .map(|e| e.header)
            .collect();
        for obj_hdr in ext_headers {
            self.destroy_dead_header(obj_hdr);
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum StepOutcome {
    Idle,
    Progressed,
    WaitPeers,
}

enum StepAction {
    PrepareBatch(CollectionKind, u64, Vec<*mut BlockHeader>),
    RootScan(CollectionKind, u64),
    Remark(CollectionKind, u64),
    RefProcess(CollectionKind, u64),
}

#[cfg(all(not(target_family = "wasm"), not(miri)))]
struct WorkerPanicGuard<'a>(&'a Weak<GarbageCollector>);

#[cfg(all(not(target_family = "wasm"), not(miri)))]
impl Drop for WorkerPanicGuard<'_> {
    fn drop(&mut self) {
        if thread::panicking()
            && let Some(gc) = self.0.upgrade()
        {
            gc.worker_panicked.store(true, Ordering::Release);
            let _guard = lock(&gc.cycle);
            gc.cycle_cv.notify_all();
        }
    }
}

#[cfg(all(not(target_family = "wasm"), not(miri)))]
fn worker_loop(weak_gc: &Weak<GarbageCollector>, worker_id: usize) {
    let _panic_guard = WorkerPanicGuard(weak_gc);
    loop {
        let Some(gc) = weak_gc.upgrade() else {
            return;
        };
        if gc.shutdown.load(Ordering::Acquire) || gc.worker_panicked.load(Ordering::Acquire) {
            return;
        }
        // DATAS dynamic worker gating: extra workers stay parked at zero CPU cost while
        // `worker_id >= active_worker_target` (until live heap / pacing pressure scales up).
        if worker_id >= gc.active_worker_target.load(Ordering::Acquire) {
            let guard = lock(&gc.cycle);
            if gc.shutdown.load(Ordering::Acquire) {
                return;
            }
            if worker_id >= gc.active_worker_target.load(Ordering::Acquire) {
                let _ = gc.cycle_cv.wait_timeout(guard, Duration::from_millis(100));
            }
            continue;
        }
        match gc.step_inner() {
            StepOutcome::Progressed => {}
            StepOutcome::Idle => {
                let guard = lock(&gc.cycle);
                if gc.shutdown.load(Ordering::Acquire) {
                    return;
                }
                if guard.stage == CycleStage::Idle && !guard.pending_full && !guard.pending_young {
                    // Sleep long when genuinely idle; `request_collection` and `stop` notify_all immediately!
                    let _ = gc.cycle_cv.wait_timeout(guard, Duration::from_millis(50));
                }
            }
            StepOutcome::WaitPeers => {
                let guard = lock(&gc.cycle);
                if gc.shutdown.load(Ordering::Acquire) {
                    return;
                }
                let still_waiting = match guard.stage {
                    CycleStage::Finishing => true,
                    CycleStage::Preparing => {
                        guard.prep_cursor >= guard.prep_blocks.len() && guard.active_preppers > 0
                    }
                    CycleStage::Marking => !gc.work_pool.has_work() && guard.active_markers > 0,
                    CycleStage::Sweeping => {
                        guard.sweep_cursor >= guard.sweep_blocks.len() && guard.active_sweepers > 0
                    }
                    _ => false,
                };
                if still_waiting {
                    let _ = gc.cycle_cv.wait_timeout(guard, Duration::from_micros(500));
                }
            }
        }
    }
}

/// Simple runtime-agnostic one-shot async yield future.
#[derive(Default)]
struct YieldOnce(bool);

impl Future for YieldOnce {
    type Output = ();
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.0 {
            Poll::Ready(())
        } else {
            self.0 = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }
}
