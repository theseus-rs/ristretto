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

#[cfg(test)]
#[path = "collector_tests.rs"]
mod tests;

pub use types::{CollectionKind, HeapOwner, SchedulingStatistics, Trace, TraceProgress};

use crate::arena::{Arena, BLOCK_SIZE, BLOCK_STATE_ALLOCATING, BlockHeader, DropEntry, GEN_YOUNG};
use crate::config::{Configuration, Statistics};
use crate::diagnostics::{Counters, Diagnostics};
#[cfg(not(target_family = "wasm"))]
use crate::error::Error;
use crate::error::Result;
#[cfg(test)]
use crate::gc::Gc;
use crate::handles::{GlobalRootSlot, GlobalRoots, RootStatistics};
use crate::handshake::{HandshakeCoordinator, MutatorSlot};
use crate::header::{ObjectHeader, TypeDescriptor, TypeTable};
use crate::identity::ObjectId;
use crate::tlab::{ExecutionContext, Tlab, current_thread_slot};
#[cfg(test)]
use crate::weak::ReferenceKind;
use crate::weak::WeakSlot;
use portable_atomic::AtomicU64;
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock, Weak};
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CycleStage {
    Idle,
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
    cycle_id: u32,
    started_at: Option<Instant>,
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
    /// Young cycles completed since last full cycle.
    young_since_full: usize,
    /// Monotonic completed full-cycle counter (for callers awaiting a specific full GC).
    full_generation: u64,
    /// Monotonic completed cycle counter.
    total_generation: u64,
    /// Reclaimed bytes in current cycle (for adaptive pacing telemetry).
    cycle_freed_bytes: usize,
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
            sweep_blocks: Vec::new(),
            sweep_cursor: 0,
            empty_blocks: Vec::new(),
            active_markers: 0,
            active_sweepers: 0,
            pending_young: false,
            pending_full: false,
            young_since_full: 0,
            full_generation: 0,
            total_generation: 0,
            cycle_freed_bytes: 0,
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
    /// Mark barriers have closed and sweeping/finishing is in progress for the active cycle.
    Sweeping,
}

/// Header retained in the flat-reference registry until sweeping removes it.
#[derive(Clone, Copy)]
struct FlatReferencePtr(*mut ObjectHeader);

// SAFETY: the registry is mutex-protected and entries are removed before reclamation.
unsafe impl Send for FlatReferencePtr {}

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

/// Adaptive EWMA collection trigger and pacing state.
#[derive(Debug)]
struct PacingState {
    origin: Option<Instant>,
    last_time_ns: u64,
    last_alloc_total: u64,
    alloc_rate_bps: f64,
    reclaim_latency_ns: u64,
    samples: u64,
    requests: u64,
    trigger_bytes: usize,
}

impl PacingState {
    fn new(config: &Configuration) -> Self {
        let initial_trigger = if config.max_heap_bytes == usize::MAX {
            if config.initial_heap_bytes > 0
                && config.allocation_threshold == crate::config::DEFAULT_ALLOCATION_THRESHOLD_BYTES
            {
                config.initial_heap_bytes.max(256 * 1024)
            } else {
                config.allocation_threshold
            }
        } else if config.initial_heap_bytes > 0
            && config.allocation_threshold == crate::config::DEFAULT_ALLOCATION_THRESHOLD_BYTES
        {
            config
                .initial_heap_bytes
                .min((config.max_heap_bytes / 2).max(256 * 1024))
                .max(256 * 1024)
        } else {
            config
                .allocation_threshold
                .min((config.max_heap_bytes / 2).max(256 * 1024))
        };
        Self {
            origin: crate::diagnostics::now(),
            last_time_ns: 0,
            last_alloc_total: 0,
            alloc_rate_bps: 0.0,
            reclaim_latency_ns: 0,
            samples: 0,
            requests: 0,
            trigger_bytes: initial_trigger,
        }
    }
}

/// Generational Immix concurrent mark-region garbage collector.
pub struct GarbageCollector {
    self_weak: RwLock<Weak<Self>>,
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
    active_cycle_id: AtomicU32,
    /// Post-`RootScan` G1-TAMS cycle ID (`0` during `Idle`/`RootScan`; set to `cycle_id` immediately
    /// after `RootScan` handshake completes so blocks/LOS allocated thereafter are implicitly black).
    tams_cycle_id: AtomicU32,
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
    /// Incremental cycle state machine.
    cycle: Mutex<CycleState>,
    /// Condition variable notifying workers and callers of cycle start/completion.
    cycle_cv: Condvar,
    /// Concurrent mark worklist (shared across workers and SATB/root handshakes).
    mark_queue: Mutex<Vec<MarkWork>>,
    /// Fallback TLAB for unscoped allocations outside an `ExecutionContext`.
    fallback: Mutex<Option<FallbackAlloc>>,
    /// Weak/Soft/Final/Phantom reference registry and lock synchronizing `upgrade()` vs clearing.
    reference_lock: Mutex<()>,
    weak_slots: Mutex<Vec<Weak<WeakSlot>>>,
    /// Live flat `java.lang.ref.Reference` subclass instances (zero overhead for non-Reference classes).
    flat_refs: Mutex<Vec<FlatReferencePtr>>,
    /// Cold flag indicating at least one flat slot currently holds a foreign-collector owner.
    has_foreign_slots: AtomicBool,
    /// Cold side table retaining foreign-collector owners stored in flat slots (`(owner, offset)`).
    foreign_slots: Mutex<HashMap<(usize, usize), Arc<dyn std::any::Any + Send + Sync>>>,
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
    /// Registered VM heap owners released on shutdown, deduplicated by pointer address.
    heap_owners: Mutex<HashMap<usize, Weak<dyn HeapOwner>>>,
    /// Aggregate statistics updated at cycle boundaries.
    stats: Mutex<Statistics>,
    /// Optional diagnostic counters.
    pub(crate) diagnostics: Arc<Counters>,
    /// Adaptive EWMA pacing state.
    pacing: Mutex<PacingState>,
    /// Worker shutdown flag.
    shutdown: AtomicBool,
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
        let pacing = PacingState::new(&configuration);
        let gc = Arc::new(Self {
            self_weak: RwLock::new(Weak::new()),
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
            active_cycle_id: AtomicU32::new(0),
            tams_cycle_id: AtomicU32::new(0),
            objects_marked_total: AtomicUsize::new(0),
            managed_bytes: AtomicUsize::new(0),
            allocation_debt: AtomicUsize::new(0),
            cumulative_allocated: AtomicU64::new(0),
            live_objects: AtomicUsize::new(0),
            peak_heap_bytes: AtomicUsize::new(0),
            verbose: AtomicBool::new(false),
            step_lock: Mutex::new(()),
            cycle: Mutex::new(CycleState::default()),
            cycle_cv: Condvar::new(),
            mark_queue: Mutex::new(Vec::with_capacity(1024)),
            fallback: Mutex::new(None),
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
            heap_owners: Mutex::new(HashMap::new()),
            stats: Mutex::new(Statistics::default()),
            diagnostics: Arc::new(Counters::default()),
            pacing: Mutex::new(pacing),
            shutdown: AtomicBool::new(false),
            #[cfg(not(target_family = "wasm"))]
            workers: Mutex::new(Vec::new()),
            #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
            pause_recorder,
        });
        *gc.self_weak
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::downgrade(&gc);
        // Initialize fallback TLAB for unscoped allocations.
        let slot = gc.handshake.register();
        let tlab = Tlab::new(&gc, &slot);
        *lock(&gc.fallback) = Some(FallbackAlloc { slot, tlab });
        gc
    }

    fn weak_self(&self) -> Weak<Self> {
        self.self_weak
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Returns a strong `Arc<Self>` handle to this collector.
    #[inline]
    #[must_use]
    pub fn self_arc(&self) -> Option<Arc<Self>> {
        self.self_weak
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .upgrade()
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
    pub fn current_cycle_id(&self) -> u32 {
        self.active_cycle_id.load(Ordering::Acquire)
    }

    /// Post-`RootScan` G1-TAMS cycle ID (`0` during `Idle`/`RootScan`, `cycle_id` once `RootScan`
    /// handshake has completed).
    #[inline]
    #[must_use]
    pub fn current_tams_cycle_id(&self) -> u32 {
        self.tams_cycle_id.load(Ordering::Acquire)
    }

    /// Returns the optional cross-platform mutator stall recorder when the feature is enabled.
    #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
    #[must_use]
    pub fn pause_recorder(&self) -> Option<&crate::pause_recorder::PauseRecorder> {
        self.pause_recorder.as_deref()
    }

    /// Returns a point-in-time diagnostics snapshot.
    #[must_use]
    pub fn diagnostics(&self) -> Diagnostics {
        let mut snap = self.diagnostics.snapshot(self.config.diagnostics);
        snap.execution_contexts = self.handshake.active_mutators();
        snap.root_registrations = self.global_roots.total_registrations();
        snap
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
            let count = if self.config.threads == 0 {
                1
            } else {
                self.config.threads.min(8)
            };
            for idx in 0..count {
                let worker_gc = Arc::downgrade(&gc);
                let builder = thread::Builder::new().name(format!("ristretto-gc-{idx}"));
                if let Ok(handle) = builder.spawn(move || worker_loop(&worker_gc)) {
                    workers.push(handle);
                }
            }
        }
    }

    /// Stops all native background collector workers cleanly after draining unreachable objects.
    ///
    /// # Errors
    /// Returns [`crate::Error::SyncError`] if a worker thread panicked.
    pub fn stop(&self) -> Result<()> {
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
        // Reset shutdown flag and run a final full collection to finalize/sweep unreachable objects
        // (running an extra pass if we interrupted an active SATB mark cycle with floating garbage).
        self.shutdown.store(false, Ordering::Release);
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
        self.request_collection(CollectionKind::Full);
    }

    /// Requests a minor/young collection cycle (non-blocking).
    pub fn collect_young(&self) {
        self.request_collection(CollectionKind::Young);
    }

    /// Requests an old/full collection cycle (non-blocking).
    pub fn collect_old(&self) {
        self.request_collection(CollectionKind::Full);
    }

    fn request_collection(&self, kind: CollectionKind) {
        let mut cycle = lock(&self.cycle);
        match kind {
            CollectionKind::Young => cycle.pending_young = true,
            CollectionKind::Full => cycle.pending_full = true,
        }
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
            let target_epoch = self.handshake.current_epoch();
            #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
            slot.acknowledge_self_recorded(target_epoch, self.pause_recorder(), |hdr| {
                self.enqueue_mark_root(hdr);
            });
            #[cfg(not(all(feature = "pause-recorder", target_has_atomic = "64")))]
            slot.acknowledge_self(target_epoch, |hdr| {
                self.enqueue_mark_root(hdr);
            });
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
    #[expect(
        clippy::too_many_lines,
        reason = "parallel mark/sweep dispatch alongside serialized phase transitions"
    )]
    pub fn step(&self) -> bool {
        enum ParallelWork {
            Mark(CollectionKind, u32, Vec<MarkWork>),
            Sweep(CollectionKind, u32, Vec<*mut BlockHeader>),
            FinishSweep(CollectionKind, u32),
            WaitPeers,
            Serialized,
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

        // Fast parallel path for `Marking` and `Sweeping` (zero `step_lock` serialization!).

        let work = {
            let mut cycle = lock(&self.cycle);
            match cycle.stage {
                CycleStage::Marking => {
                    let mut queue = lock(&self.mark_queue);
                    if !queue.is_empty() {
                        let take = queue.len().min(256);
                        let split = queue.len() - take;
                        let batch: Vec<MarkWork> = queue.drain(split..).collect();
                        drop(queue);
                        cycle.active_markers += 1;
                        ParallelWork::Mark(cycle.kind, cycle.cycle_id, batch)
                    } else if cycle.active_markers == 0 {
                        drop(queue);
                        cycle.stage = CycleStage::Remark;
                        self.cycle_cv.notify_all();
                        ParallelWork::Serialized
                    } else {
                        ParallelWork::WaitPeers
                    }
                }
                CycleStage::Sweeping => {
                    let total = cycle.sweep_blocks.len();
                    let start = cycle.sweep_cursor;
                    let end = start.saturating_add(32).min(total);
                    if start < end {
                        cycle.sweep_cursor = end;
                        cycle.active_sweepers += 1;
                        let batch = cycle
                            .sweep_blocks
                            .get(start..end)
                            .map_or_else(Vec::new, <[_]>::to_vec);
                        ParallelWork::Sweep(cycle.kind, cycle.cycle_id, batch)
                    } else if cycle.active_sweepers == 0 {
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
            ParallelWork::Mark(kind, cycle_id, batch) => {
                self.execute_mark_batch_parallel(batch, kind, cycle_id);
            }
            ParallelWork::Sweep(kind, cycle_id, batch) => {
                self.execute_sweep_batch_parallel(batch, kind, cycle_id);
            }
            ParallelWork::FinishSweep(kind, cycle_id) => {
                self.finish_sweep_and_close_cycle(kind, cycle_id);
            }
            ParallelWork::WaitPeers => {
                self.poll_current_thread_safepoint();
                #[cfg(not(target_family = "wasm"))]
                thread::yield_now();
                return false;
            }
            ParallelWork::Serialized => {
                let _step_guard = self.acquire_step_lock();
                let action = {
                    let mut cycle = lock(&self.cycle);
                    match cycle.stage {
                        CycleStage::Idle => {
                            let next_kind = if cycle.pending_full {
                                cycle.pending_full = false;
                                cycle.pending_young = false;
                                Some(CollectionKind::Full)
                            } else if cycle.pending_young {
                                cycle.pending_young = false;
                                if self.config.full_collection_interval > 0
                                    && cycle.young_since_full
                                        >= self.config.full_collection_interval
                                {
                                    Some(CollectionKind::Full)
                                } else {
                                    Some(CollectionKind::Young)
                                }
                            } else {
                                None
                            };
                            let Some(kind) = next_kind else {
                                return true;
                            };
                            drop(cycle);
                            self.retire_idle_and_self_tlabs();
                            let mut cycle = lock(&self.cycle);
                            if cycle.stage != CycleStage::Idle {
                                return false;
                            }
                            self.begin_cycle_locked(&mut cycle, kind);
                            StepAction::RootScan(kind, cycle.cycle_id)
                        }
                        CycleStage::RootScan => StepAction::RootScan(cycle.kind, cycle.cycle_id),
                        CycleStage::Remark => StepAction::Remark(cycle.kind, cycle.cycle_id),
                        CycleStage::RefProcess => {
                            StepAction::RefProcess(cycle.kind, cycle.cycle_id)
                        }
                        CycleStage::Marking | CycleStage::Sweeping | CycleStage::Finishing => {
                            return false;
                        }
                    }
                };

                match action {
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

        let cycle = lock(&self.cycle);
        cycle.stage == CycleStage::Idle && !cycle.pending_full && !cycle.pending_young
    }

    /// Retires fallback, detached, and caller-local TLAB blocks before snapshotting `sweep_blocks`.
    fn retire_idle_and_self_tlabs(&self) {
        if let Ok(mut fb_guard) = self.fallback.try_lock()
            && let Some(fb) = fb_guard.as_mut()
        {
            fb.tlab.retire_block(self, &fb.slot);
        }
        let self_slot = crate::handshake::current_attached_slot()
            .or_else(current_thread_slot)
            .map(|ptr| {
                // SAFETY: current thread's attach guard keeps slot alive.
                unsafe { &*ptr }
            });
        self.handshake.retire_detached_tlabs(self, self_slot);
    }

    fn begin_cycle_locked(&self, cycle: &mut CycleState, kind: CollectionKind) {
        cycle.kind = kind;
        cycle.cycle_id = cycle.cycle_id.wrapping_add(1).max(1);
        cycle.started_at = crate::diagnostics::now();
        cycle.used_before = self.managed_bytes.load(Ordering::Relaxed);
        cycle.committed_before = self.committed_heap_bytes();
        cycle.sweep_blocks.clear();
        cycle.sweep_cursor = 0;
        cycle.empty_blocks.clear();
        cycle.active_markers = 0;
        cycle.active_sweepers = 0;
        cycle.cycle_freed_bytes = 0;
        cycle.stage = CycleStage::RootScan;

        self.cycle_active.store(true, Ordering::Release);
        self.active_kind
            .store(u8::from(kind == CollectionKind::Full), Ordering::Release);
        self.active_cycle_id
            .store(cycle.cycle_id, Ordering::Release);
        // Keep post-RootScan TAMS disabled until RootScan handshake finishes.
        self.tams_cycle_id.store(0, Ordering::Release);
        lock(&self.mark_queue).clear();
        self.allocation_debt.store(0, Ordering::Relaxed);

        // Drain recyclable pools participating in this cycle before snapshotting sweepable
        // blocks so no TLAB can claim a block concurrently with its sweep! Pure `GEN_OLD`
        // recyclable blocks are untouched by Young GC and stay available across minor cycles.
        if kind == CollectionKind::Full {
            self.arena.clear_all_recyclable_pools();
        } else {
            self.arena.clear_recyclable_pool();
        }

        // Prepare per-block mark bitmaps BEFORE activating SATB (`satb_active = 1`) so ZERO
        // mutator or marker can observe stale bits or race with `clear_mark_bitmap()`.
        // G1-TAMS: snapshot ONLY non-ALLOCATING blocks into `sweep_blocks`.
        let blocks = self.arena.snapshot_active_blocks();
        let mut sweepable = Vec::with_capacity(blocks.len());
        let mut allocating = Vec::new();
        for blk in blocks {
            // SAFETY: `blk` is a live block in the arena.
            let hdr = unsafe { &*blk };
            // Load `has_young_allocs` BEFORE `state`: `pop_recyclable_matching` writes
            // `state = BLOCK_STATE_ALLOCATING` before `has_young_allocs = true`, so observing
            // `has_young == true` guarantees observing `BLOCK_STATE_ALLOCATING` unless the
            // mutator has already retired the block to `BLOCK_STATE_FULL`.
            let has_young = hdr.has_young_allocs.load(Ordering::Acquire);
            if hdr.state.load(Ordering::Acquire) == BLOCK_STATE_ALLOCATING {
                hdr.clear_mark_bitmap();
                hdr.sweep_cycle_id.store(0, Ordering::Release);
                allocating.push(blk);
                continue;
            }
            if kind == CollectionKind::Full
                || hdr.generation.load(Ordering::Acquire) == GEN_YOUNG
                || has_young
            {
                hdr.prepare_for_cycle(cycle.cycle_id);
                sweepable.push(blk);
            } else {
                // Pure GEN_OLD blocks are never marked during Young GC; skip 64-word bitmap clear!
                hdr.sweep_cycle_id.store(0, Ordering::Release);
            }
        }
        cycle.sweep_blocks = sweepable;

        // Activate SATB pre-write barrier AFTER all mark bitmaps are zeroed!
        self.active_mark_barriers
            .store(MARK_BARRIERS_OPEN, Ordering::Release);
        self.satb_active.store(1, Ordering::Release);

        // Allocation blocks are implicitly live for reference processing. A weak
        // target in one can still be upgraded, so retain its transitive children
        // even when they reside in blocks participating in this cycle's sweep.
        for blk in allocating {
            // SAFETY: these blocks were active at the cycle snapshot and cannot be swept.
            let hdr = unsafe { &*blk };
            for (word_idx, word) in hdr.obj_start_bitmap.iter().enumerate() {
                let mut starts = word.load(Ordering::Acquire);
                while starts != 0 {
                    let bit = starts.trailing_zeros() as usize;
                    starts &= starts - 1;
                    let offset = (word_idx * 64 + bit) << crate::header::GRANULE_SHIFT;
                    // SAFETY: published object-start bits identify initialized headers.
                    let header = unsafe { blk.cast::<u8>().add(offset).cast::<ObjectHeader>() };
                    self.mark_header(header, kind, cycle.cycle_id);
                }
            }
        }

        let mut stats = lock(&self.stats);
        stats.collections_started = stats.collections_started.saturating_add(1);
        stats.last_collection_start = cycle.started_at;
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
        let limit = self.config.max_heap_bytes;
        let enabled = self.config.predictive_collection && limit > 0 && limit < usize::MAX;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "alloc_rate_bps is strictly positive when converted"
        )]
        let allocation_bytes_per_second =
            (pacing.alloc_rate_bps > 0.0).then_some(pacing.alloc_rate_bps as u64);
        SchedulingStatistics {
            enabled,
            clock_available: pacing.origin.is_some(),
            samples: pacing.samples,
            requests: pacing.requests,
            allocation_bytes_per_second,
            reclamation_latency_ns: (pacing.reclaim_latency_ns > 0)
                .then_some(pacing.reclaim_latency_ns),
            headroom_bytes: limit.saturating_sub(live),
            trigger_bytes: pacing.trigger_bytes,
            survival_ppm: 0,
            live_bytes: live,
            fragmented_free_bytes: 0,
        }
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
        let _ = self.stop();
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

#[derive(Clone, Copy)]
enum StepAction {
    RootScan(CollectionKind, u32),
    Remark(CollectionKind, u32),
    RefProcess(CollectionKind, u32),
}

#[cfg(all(not(target_family = "wasm"), not(miri)))]
fn worker_loop(weak_gc: &Weak<GarbageCollector>) {
    loop {
        let Some(gc) = weak_gc.upgrade() else {
            return;
        };
        if gc.shutdown.load(Ordering::Acquire) {
            return;
        }
        let idle = gc.step();
        if idle {
            let guard = lock(&gc.cycle);
            if gc.shutdown.load(Ordering::Acquire) {
                return;
            }
            if guard.stage == CycleStage::Idle && !guard.pending_full && !guard.pending_young {
                // Sleep long when genuinely idle; `request_collection` and `stop` notify_all immediately!
                let _ = gc.cycle_cv.wait_timeout(guard, Duration::from_millis(50));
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
