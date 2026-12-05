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

#[path = "trace_impls.rs"]
mod trace_impls;

#[cfg(test)]
#[path = "collector_tests.rs"]
mod tests;

#[cfg(all(unix, target_pointer_width = "64", not(miri)))]
use crate::arena::CARD_SIZE;
use crate::arena::{
    Arena, BLOCK_HEADER_SIZE, BLOCK_MASK, BLOCK_SIZE, BLOCK_STATE_ALLOCATING, BLOCK_STATE_FULL,
    BlockHeader, DropEntry, GEN_OLD, GEN_YOUNG, MAX_IMMIX_OBJECT_SIZE, RECYCLE_LINE_LIMIT,
};
use crate::config::{Configuration, Statistics};
use crate::diagnostics::{Counters, Diagnostics};
use crate::error::{Error, Result};
use crate::finalizer::FinalizerFn;
use crate::gc::Gc;
use crate::handles::{GlobalRootSlot, GlobalRoots, RootStatistics};
use crate::handshake::{HandshakeCoordinator, MutatorSlot};
use crate::header::{
    EXTERNAL_LOS_BIT, FlatObjectKind, HAS_DROP_BIT, HASH_BIT, HEADER_SIZE, HeapRef, ID_HASH_SHIFT,
    IS_REFERENCE_BIT, LOS_BIT, ObjectHeader, RUST_KIND_BIT, TypeDescriptor, TypeTable,
    align_granule, rust_type_descriptor, rust_type_id, rust_type_matches,
};
use crate::identity::ObjectId;
use crate::root_guard::GcRootGuard;
use crate::tlab::{
    ExecutionContext, Tlab, current_thread_slot, try_with_current_tlab, with_current_tlab,
};
use crate::weak::{ReferenceKind, WeakSlot};
use portable_atomic::AtomicU64;
use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock, Weak};
use std::task::{Context, Poll, Waker};
#[cfg(not(target_family = "wasm"))]
use std::thread;
#[cfg(all(not(target_family = "wasm"), not(miri)))]
use std::time::Duration;
use std::time::Instant;

thread_local! {
    /// Tracks whether scanning a dirty old-generation card or LOS entry observed any
    /// reference to a still-young object during a minor collection so the card remains
    /// dirty until all referenced young targets are promoted or overwritten.
    static CARD_SCAN_SAW_YOUNG: Cell<bool> = const { Cell::new(false) };
}

#[inline]
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Progress of one resumable object scan.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TraceProgress {
    /// All outgoing references have been visited.
    Complete,
    /// Continue scanning at this offset on a subsequent step.
    Continue(usize),
    /// A mutator owns the object; retry without blocking the collector.
    Busy,
}

/// Scope of a garbage collection cycle.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CollectionKind {
    /// Scans roots and dirty old-generation cards to reclaim dead young objects.
    Young,
    /// Scans all roots and live graphs across young and old generations.
    Full,
}

/// Advisory collection-pacing statistics (preserved for public API compatibility).
#[derive(Clone, Copy, Debug, Default)]
pub struct SchedulingStatistics {
    pub enabled: bool,
    pub clock_available: bool,
    pub samples: u64,
    pub requests: u64,
    pub allocation_bytes_per_second: Option<u64>,
    pub reclamation_latency_ns: Option<u64>,
    pub headroom_bytes: usize,
    pub trigger_bytes: usize,
    pub survival_ppm: u64,
    pub live_bytes: usize,
    pub fragmented_free_bytes: usize,
}

/// Metadata that owns VM roots outside the traced object graph.
pub trait HeapOwner: Send + Sync {
    /// Releases VM-owned roots during shutdown. Escaped owning handles remain valid.
    fn release_heap_roots(&self);
}

/// Visit outgoing managed references. Implementations must not allocate Java objects.
///
/// # Safety
/// Implementations must report every managed edge that is not independently rooted.
///
/// ```compile_fail,E0200
/// use ristretto_gc::{GarbageCollector, Trace};
/// struct Unchecked;
/// impl Trace for Unchecked {
///     fn trace(&self, _: &GarbageCollector) {}
/// }
/// ```
pub unsafe trait Trace {
    /// Whether values of this type can contain managed or conditional edges.
    #[must_use]
    fn may_contain_gc_references() -> bool
    where
        Self: Sized,
    {
        true
    }

    /// Whether the current value requires a write barrier after managed mutation.
    fn needs_write_barrier(&self) -> bool {
        true
    }

    /// Whether releasing a managed write guard can omit unroot and owner notification.
    fn can_skip_unroot_after_write(&self) -> bool {
        false
    }

    /// Whether all outgoing edges currently carry owning strong registrations.
    fn edges_rooted_before_unroot(&self) -> bool {
        false
    }

    /// Whether only changed slots carry owning roots while remaining slots are traced edges.
    fn changed_edges_rooted_before_unroot(&self, _owner: crate::TraceOwner<'_>) -> bool {
        false
    }

    /// Advisory maximum work units per scan step.
    fn trace_work(&self) -> usize {
        32
    }

    /// Visit outgoing references using `Gc::trace`.
    fn trace(&self, collector: &GarbageCollector);

    /// Visits consecutive elements in order.
    fn trace_slice(items: &[Self], collector: &GarbageCollector)
    where
        Self: Sized,
    {
        for item in items {
            item.trace(collector);
        }
    }

    /// Visits a bounded portion of an object.
    fn trace_step(
        &self,
        collector: &GarbageCollector,
        _offset: usize,
        _budget: usize,
    ) -> TraceProgress {
        self.trace(collector);
        TraceProgress::Complete
    }

    /// Whether retirement invokes `clear_step`.
    #[must_use]
    fn needs_clear() -> bool
    where
        Self: Sized,
    {
        true
    }

    /// Advisory bounded-cleanup hint.
    #[must_use]
    fn has_bounded_cleanup() -> bool
    where
        Self: Sized,
    {
        false
    }

    /// Advisory bounded-drop hint.
    #[must_use]
    fn has_bounded_drop() -> bool
    where
        Self: Sized,
    {
        !std::mem::needs_drop::<Self>()
    }

    /// Releases outgoing edges before destruction.
    fn clear_step(&mut self, _offset: usize, _budget: usize) -> TraceProgress {
        TraceProgress::Complete
    }

    /// Bytes of separately allocated storage owned exclusively by this value.
    fn external_size(&self) -> usize {
        0
    }

    /// Total external storage for a slice of initialized elements.
    #[must_use]
    fn slice_external_size(items: &[Self]) -> usize
    where
        Self: Sized,
    {
        items
            .iter()
            .map(Self::external_size)
            .fold(0, usize::saturating_add)
    }

    /// Returns metadata holding VM-lifetime roots.
    fn heap_owner(&self) -> Option<Arc<dyn HeapOwner>> {
        None
    }

    /// Demotes same-heap strong handles to traced edges inside `owner`.
    ///
    /// # Safety
    /// `owner` must describe this value's live traced parent.
    ///
    /// ```compile_fail,E0133
    /// use ristretto_gc::{Gc, Trace, TraceOwner};
    /// fn demote(value: &mut Option<Gc<u64>>, owner: TraceOwner<'_>) {
    ///     value.unroot(owner);
    /// }
    /// ```
    unsafe fn unroot(&mut self, _owner: crate::TraceOwner<'_>) {}

    /// Restores owning strong handles before unrestricted mutable exposure.
    fn root(&mut self) {}

    /// Binds embedded cells and demotes strong handles to `owner`.
    ///
    /// # Safety
    /// Same invariants as [`Self::unroot`].
    ///
    /// ```compile_fail,E0133
    /// use ristretto_gc::{Gc, Trace, TraceOwner};
    /// fn attach(value: &mut Option<Gc<u64>>, owner: TraceOwner<'_>) {
    ///     value.attach(owner);
    /// }
    /// ```
    unsafe fn attach(&mut self, owner: crate::TraceOwner<'_>) {
        // SAFETY: forwarded to `unroot`.
        unsafe {
            self.unroot(owner);
        }
    }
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

/// Keeps an admitted mutator barrier inside the current marking phase until publication.
struct MarkBarrier<'a>(&'a AtomicUsize);

impl Drop for MarkBarrier<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

/// Header retained in the flat-reference registry until sweeping removes it.
#[derive(Clone, Copy)]
struct FlatReferencePtr(*mut ObjectHeader);

// SAFETY: the registry is mutex-protected and entries are removed before reclamation.
unsafe impl Send for FlatReferencePtr {}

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
            config.allocation_threshold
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
    /// Optional Linux pause recorder (feature-gated).
    #[cfg(all(
        feature = "pause-recorder",
        target_os = "linux",
        target_has_atomic = "64"
    ))]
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
        #[cfg(all(
            feature = "pause-recorder",
            target_os = "linux",
            target_has_atomic = "64"
        ))]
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
            heap_owners: Mutex::new(HashMap::new()),
            stats: Mutex::new(Statistics::default()),
            diagnostics: Arc::new(Counters::default()),
            pacing: Mutex::new(pacing),
            shutdown: AtomicBool::new(false),
            #[cfg(not(target_family = "wasm"))]
            workers: Mutex::new(Vec::new()),
            #[cfg(all(
                feature = "pause-recorder",
                target_os = "linux",
                target_has_atomic = "64"
            ))]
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

    /// Returns the optional Linux pause recorder when the feature is enabled.
    #[cfg(all(
        feature = "pause-recorder",
        target_os = "linux",
        target_has_atomic = "64"
    ))]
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
    /// Returns [`Error::SyncError`] if a worker thread panicked.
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
    // Flat JVM Object Allocation & Barriers (Milestone 1/2/3 Fast Path)
    // -----------------------------------------------------------------------

    /// Allocates a flat zeroed JVM object or array using the current thread's attached TLAB
    /// (falling back to the collector's fallback TLAB if no context is attached).
    ///
    /// # Errors
    /// Returns [`Error::OutOfMemory`] if the heap budget or arena cannot satisfy the allocation.
    #[inline]
    pub fn alloc_flat_zeroed(
        &self,
        total_size: usize,
        type_id: u32,
        aux: u32,
        extra_flags: u64,
    ) -> Result<HeapRef> {
        if let Some(result) = with_current_tlab(self, |tlab, slot| {
            tlab.alloc_flat_zeroed(self, slot, total_size, type_id, aux, extra_flags)
        }) {
            return result;
        }
        let mut fallback = lock(&self.fallback);
        let fb = fallback.as_mut().ok_or(Error::OutOfMemory)?;
        fb.tlab
            .alloc_flat_zeroed(self, &fb.slot, total_size, type_id, aux, extra_flags)
    }

    /// Combined generational card-mark + SATB pre-write barrier for flat JVM reference stores.
    ///
    /// Call right before or alongside overwriting a reference slot at `slot_addr` inside `owner`
    /// whose previous value was `old_ref`.
    #[inline]
    pub fn write_barrier_ref(&self, owner: HeapRef, slot_addr: usize, old_ref: HeapRef) {
        if !owner.is_null() {
            // SAFETY: `owner` is a live managed object reference.
            unsafe {
                self.arena.mark_card_for_addr(owner.0, slot_addr);
            }
        }
        self.satb_record_if_active(old_ref.0);
    }

    /// Marks the generational card range covering `[owner + start_offset .. owner + end_offset)`.
    ///
    /// # Safety
    /// `owner` must point to a valid live object in this collector.
    #[inline]
    pub unsafe fn write_barrier_range(
        &self,
        owner: *mut ObjectHeader,
        start_offset: usize,
        end_offset: usize,
    ) {
        // SAFETY: caller guarantees `owner` is a live object in this arena.
        unsafe {
            self.arena
                .mark_card_range_for_addr(owner, start_offset, end_offset);
        }
    }

    /// Returns true if SATB concurrent marking is currently active.
    #[inline]
    #[must_use]
    pub fn satb_is_active(&self) -> bool {
        self.satb_active.load(Ordering::Acquire) != 0
    }

    /// Allocates a flat zero-initialized JVM object or array and returns its header pointer
    /// together with an owning [`GlobalRootSlot`].
    ///
    /// # Errors
    /// Returns [`Error::OutOfMemory`] if heap budget or arena storage is exhausted.
    pub fn alloc_flat_zeroed_rooted(
        &self,
        total_size: usize,
        type_id: u32,
        aux: u32,
        extra_flags: u64,
    ) -> Result<(*mut ObjectHeader, GlobalRootSlot)> {
        self.alloc_flat_raw(total_size, type_id, aux, extra_flags, true, true)
    }

    /// Asynchronously allocates a flat zero-initialized JVM object or array, awaiting
    /// collection recovery instead of running synchronous recovery cycles inline.
    ///
    /// # Errors
    /// Returns [`Error::OutOfMemory`] if heap budget or arena storage remains exhausted.
    pub async fn alloc_flat_zeroed_rooted_async(
        &self,
        total_size: usize,
        type_id: u32,
        aux: u32,
        extra_flags: u64,
    ) -> Result<(*mut ObjectHeader, GlobalRootSlot)> {
        let aligned = align_granule(total_size.max(HEADER_SIZE));
        match self.alloc_flat_raw(aligned, type_id, aux, extra_flags, false, true) {
            Ok(pair) => return Ok(pair),
            Err(Error::OutOfMemory) => {}
            Err(err) => return Err(err),
        }
        self.make_room_async(aligned).await?;
        self.alloc_flat_raw(aligned, type_id, aux, extra_flags, false, true)
    }

    /// Ultra-fast synchronous TLAB bump allocation for the interpreter/JIT hot path.
    /// Never triggers TLAB refill, safepoints, or blocking recovery; returns `None` on
    /// slow path (TLAB full, budget hit, or LOS > 16 KiB).
    #[inline]
    pub fn try_alloc_flat_fast_unrooted(
        &self,
        total_size: usize,
        type_id: u32,
        aux: u32,
        extra_flags: u64,
    ) -> Option<HeapRef> {
        if (extra_flags & IS_REFERENCE_BIT) != 0 {
            return None;
        }
        let aligned = align_granule(total_size.max(HEADER_SIZE));
        if aligned > MAX_IMMIX_OBJECT_SIZE {
            return None;
        }
        if self.try_reserve_managed_bytes_once(aligned).is_err() {
            return None;
        }
        let alloc = try_with_current_tlab(self, |tlab, slot| {
            if slot.safepoint_flag.load(Ordering::Relaxed) != 0 {
                return None;
            }
            let raw = tlab.alloc_fast_uncounted(aligned)?;
            // SAFETY: `raw` is a fresh 16-byte-aligned region of `aligned` bytes inside `tlab.block`.
            unsafe {
                if aligned > HEADER_SIZE {
                    std::ptr::write_bytes(raw.add(HEADER_SIZE), 0, aligned - HEADER_SIZE);
                }
                let header = raw.cast::<ObjectHeader>();
                (*header).init(tlab.alloc_mark_word | extra_flags, type_id, aux);
                if !tlab.block.is_null() {
                    let blk = &*tlab.block;
                    let offset = (raw as usize) & BLOCK_MASK;
                    blk.set_object_start(offset);
                    blk.charged_bytes.fetch_add(aligned, Ordering::Relaxed);
                    blk.object_count.fetch_add(1, Ordering::Relaxed);
                }
                self.live_objects.fetch_add(1, Ordering::Relaxed);
                Some(HeapRef(header))
            }
        })
        .flatten();
        if alloc.is_none() {
            self.release_managed_bytes(aligned);
        }
        alloc
    }

    /// Asynchronously clones a flat JVM object or array directly into Immix storage,
    /// preserving exact payload contents while issuing a fresh unlocked header.
    ///
    /// # Errors
    /// Returns [`Error::OutOfMemory`] if heap budget or arena storage is exhausted.
    ///
    /// # Safety
    /// `src` must point to a valid, rooted flat JVM `ObjectHeader` belonging to this collector.
    pub async unsafe fn alloc_flat_clone_rooted_async(
        &self,
        src: HeapRef,
    ) -> Result<(*mut ObjectHeader, GlobalRootSlot)> {
        // SAFETY: caller guarantees `src` is a live rooted flat JVM header.
        let (type_id, aux, is_ref, total_size, has_refs) = unsafe {
            let hdr = &*src.0;
            let desc = self.types.get(hdr.type_id).ok_or(Error::OutOfMemory)?;
            let total = desc.total_alloc_size(hdr.aux);
            let refs = match desc.kind {
                FlatObjectKind::Instance => !desc.ref_offsets.is_empty(),
                FlatObjectKind::ReferenceArray => hdr.aux > 0,
                FlatObjectKind::PrimitiveArray { .. } => false,
            };
            (hdr.type_id, hdr.aux, hdr.is_reference_object(), total, refs)
        };
        let extra_flags = if is_ref { IS_REFERENCE_BIT } else { 0 };
        let (dst, slot) = self
            .alloc_flat_zeroed_rooted_async(total_size, type_id, aux, extra_flags)
            .await?;
        let payload_len = total_size.saturating_sub(HEADER_SIZE);
        if payload_len > 0 {
            // SAFETY: both `src` and `dst` are rooted live flat allocations of `total_size` bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    ObjectHeader::payload_ptr(src.0),
                    ObjectHeader::payload_ptr(dst),
                    payload_len,
                );
            }
        }
        if has_refs && payload_len > 0 {
            // SAFETY: `dst` is a rooted live flat allocation of `total_size` bytes.
            unsafe {
                self.arena
                    .mark_card_range_for_addr(dst, HEADER_SIZE, total_size);
            }
        }
        if has_refs && self.satb_active.load(Ordering::Acquire) != 0 {
            self.enqueue_mark_root(dst);
        }
        Ok((dst, slot))
    }

    #[expect(
        clippy::too_many_lines,
        reason = "atomic flat JVM allocation and publication across TLAB and LOS paths"
    )]
    fn alloc_flat_raw(
        &self,
        total_size: usize,
        type_id: u32,
        aux: u32,
        extra_flags: u64,
        allow_recovery: bool,
        register_root: bool,
    ) -> Result<(*mut ObjectHeader, GlobalRootSlot)> {
        let aligned = align_granule(total_size.max(HEADER_SIZE));
        if allow_recovery {
            self.reserve_managed_bytes(aligned)?;
        } else {
            self.try_reserve_managed_bytes_once(aligned)?;
        }

        let publish_flat =
            |header: *mut ObjectHeader, is_los: bool, is_ext: bool, already_zeroed: bool| {
                let los_flag = if is_los { LOS_BIT } else { 0 };
                let ext_flag = if is_ext { EXTERNAL_LOS_BIT } else { 0 };
                let mark_word = self.current_alloc_mark_word() | extra_flags | los_flag | ext_flag;
                // SAFETY: `header` is a freshly allocated `aligned`-byte region.
                unsafe {
                    if !already_zeroed && aligned > HEADER_SIZE {
                        std::ptr::write_bytes(
                            header.cast::<u8>().add(HEADER_SIZE),
                            0,
                            aligned - HEADER_SIZE,
                        );
                    }
                    (*header).init(mark_word, type_id, aux);
                }
                if !is_los {
                    // SAFETY: non-LOS object sits inside a 64 KiB-aligned Immix block.
                    let blk = unsafe { &*BlockHeader::from_interior_ptr(header.cast::<u8>()) };
                    let offset = (header as usize) & BLOCK_MASK;
                    blk.set_object_start(offset);
                    blk.charged_bytes.fetch_add(aligned, Ordering::Relaxed);
                    blk.object_count.fetch_add(1, Ordering::Relaxed);
                }
                if (extra_flags & IS_REFERENCE_BIT) != 0 {
                    self.register_flat_reference(header);
                }
                let root_slot = if register_root {
                    self.insert_global_root(header)
                } else {
                    GlobalRootSlot::from_usize(0)
                };
                self.live_objects.fetch_add(1, Ordering::Relaxed);
                (header, root_slot)
            };

        if aligned <= MAX_IMMIX_OBJECT_SIZE {
            let run_tlab = |tlab: &mut Tlab,
                            slot: &MutatorSlot,
                            attach_for_publish: bool|
             -> Result<(*mut ObjectHeader, GlobalRootSlot)> {
                if tlab.remaining_bytes() < aligned {
                    if allow_recovery {
                        tlab.refill(self, slot, aligned, false)?;
                    } else {
                        tlab.retire_block(self, slot);
                        let blk = self
                            .arena
                            .acquire_empty_block(self.current_tams_cycle_id())?;
                        tlab.block = blk;
                        tlab.recycling = false;
                        tlab.cursor = BlockHeader::payload_start(blk);
                        tlab.limit = BlockHeader::payload_end(blk);
                        slot.active_tlab_block.store(blk, Ordering::Release);
                    }
                }
                let _publish_attach = attach_for_publish.then(|| {
                    let prev = slot.attach();
                    DetachSlot(slot, prev)
                });
                let raw = tlab
                    .alloc_fast_uncounted(aligned)
                    .ok_or(Error::OutOfMemory)?;
                Ok(publish_flat(
                    raw.cast::<ObjectHeader>(),
                    false,
                    false,
                    false,
                ))
            };

            let res = if let Some(res) =
                with_current_tlab(self, |tlab, slot| run_tlab(tlab, slot, false))
            {
                res
            } else {
                let mut fallback = lock(&self.fallback);
                match fallback.as_mut() {
                    Some(fb) => run_tlab(&mut fb.tlab, &fb.slot, true),
                    None => Err(Error::OutOfMemory),
                }
            };
            match res {
                Ok(pair) => Ok(pair),
                Err(err) => {
                    self.release_managed_bytes(aligned);
                    Err(err)
                }
            }
        } else {
            let fallback_attach = if current_thread_slot().is_none() {
                let slot = lock(&self.fallback).as_ref().map(|fb| fb.slot.clone());
                slot.map(|s| {
                    let prev = s.attach();
                    (s, prev)
                })
            } else {
                None
            };
            let _detach_guard = DetachFallback(fallback_attach);
            let born_cycle = self.current_cycle_id();
            let tams_cycle = self.current_tams_cycle_id();
            let (header, is_ext, already_zeroed) = match self.arena.allocate_large(
                aligned,
                HEADER_SIZE,
                aligned,
                born_cycle,
                tams_cycle,
            ) {
                Ok(triple) => triple,
                Err(err) => {
                    self.release_managed_bytes(aligned);
                    return Err(err);
                }
            };
            Ok(publish_flat(header, true, is_ext, already_zeroed))
        }
    }

    /// Registers a newly allocated flat `java.lang.ref.Reference` subclass instance.
    #[inline]
    pub fn register_flat_reference(&self, header: *mut ObjectHeader) {
        if !header.is_null() {
            lock(&self.flat_refs).push(FlatReferencePtr(header));
        }
    }

    /// Reads `Reference.referent` at `referent_offset` with SATB resurrection barrier and
    /// synchronization against concurrent reference clearing (`execute_ref_process`).
    ///
    /// # Safety
    /// `ref_obj` must point to a live flat `java.lang.ref.Reference` object in this collector.
    #[inline]
    pub unsafe fn read_referent_barrier(
        &self,
        ref_obj: *mut ObjectHeader,
        referent_offset: usize,
    ) -> *mut ObjectHeader {
        // SAFETY: caller guarantees `ref_obj + referent_offset` is a valid aligned pointer field.
        let slot = unsafe {
            &*ref_obj
                .cast::<u8>()
                .add(referent_offset)
                .cast::<AtomicPtr<ObjectHeader>>()
        };
        if self.satb_active.load(Ordering::Acquire) == 0 {
            return slot.load(Ordering::Acquire);
        }
        let _guard = lock(&self.reference_lock);
        let referent = slot.load(Ordering::Acquire);
        if !referent.is_null() {
            self.shade_for_resurrection(referent);
        }
        referent
    }

    /// Tests `Reference.refersTo(candidate)` without resurrecting the referent.
    ///
    /// # Safety
    /// `ref_obj` must point to a live flat `java.lang.ref.Reference` object in this collector.
    #[inline]
    pub unsafe fn refers_to_barrier(
        &self,
        ref_obj: *mut ObjectHeader,
        referent_offset: usize,
        candidate: *mut ObjectHeader,
    ) -> bool {
        // SAFETY: caller guarantees `ref_obj + referent_offset` is a valid aligned pointer field.
        let slot = unsafe {
            &*ref_obj
                .cast::<u8>()
                .add(referent_offset)
                .cast::<AtomicPtr<ObjectHeader>>()
        };
        if self.satb_active.load(Ordering::Acquire) == 0 {
            return slot.load(Ordering::Acquire) == candidate;
        }
        let _guard = lock(&self.reference_lock);
        slot.load(Ordering::Acquire) == candidate
    }

    /// Writes `Reference.referent` at `referent_offset` (constructor init or `clear0`),
    /// synchronizing with `execute_ref_process` when concurrent GC is active.
    ///
    /// # Safety
    /// `ref_obj` must point to a live flat `java.lang.ref.Reference` object in this collector.
    #[inline]
    pub unsafe fn write_referent_barrier(
        &self,
        ref_obj: *mut ObjectHeader,
        referent_offset: usize,
        new_val: *mut ObjectHeader,
    ) {
        // SAFETY: caller guarantees `ref_obj + referent_offset` is a valid aligned pointer field.
        let slot = unsafe {
            &*ref_obj
                .cast::<u8>()
                .add(referent_offset)
                .cast::<AtomicPtr<ObjectHeader>>()
        };
        if self.satb_active.load(Ordering::Acquire) != 0 {
            let _guard = lock(&self.reference_lock);
            slot.store(new_val, Ordering::Release);
            if !new_val.is_null() {
                let slot_addr = (ref_obj as usize).saturating_add(referent_offset);
                // SAFETY: `ref_obj` is a live managed object in this arena.
                unsafe {
                    self.arena.mark_card_for_addr(ref_obj, slot_addr);
                }
            }
        } else {
            slot.store(new_val, Ordering::Release);
            if !new_val.is_null() {
                let slot_addr = (ref_obj as usize).saturating_add(referent_offset);
                // SAFETY: `ref_obj` is a live managed object in this arena.
                unsafe {
                    self.arena.mark_card_for_addr(ref_obj, slot_addr);
                }
            }
        }
    }

    /// Inserts a global root for a live flat JVM object header.
    #[inline]
    #[must_use]
    pub fn root_flat_header(&self, header: *mut ObjectHeader) -> GlobalRootSlot {
        self.insert_global_root(header)
    }

    /// Removes a global root for a flat JVM object header (with SATB barrier if marking).
    #[inline]
    pub fn unroot_flat_header(&self, slot: GlobalRootSlot, header: *mut ObjectHeader) {
        self.remove_global_root_with_satb(slot, header);
    }

    /// Returns or lazily assigns the stable 48-bit [`ObjectId`] stored inside `header`'s mark word.
    ///
    /// # Safety
    /// `header` must point to a valid live object allocated in this collector.
    #[inline]
    #[must_use]
    pub unsafe fn flat_object_identity(&self, header: *mut ObjectHeader) -> ObjectId {
        // SAFETY: caller guarantees `header` is live.
        let hdr = unsafe { &*header };
        let raw =
            hdr.get_or_init_id(|| ObjectId::allocate().map_or(1, |id| id.to_i64().cast_unsigned()));
        ObjectId::from_i64(raw.cast_signed())
    }

    /// Registers `header` in the cold numeric handle index and returns its stable `i64` handle.
    ///
    /// # Safety
    /// `header` must point to a valid live object allocated in this collector.
    pub unsafe fn register_flat_handle(&self, header: *mut ObjectHeader) -> i64 {
        // SAFETY: caller guarantees `header` is live.
        let id = unsafe { self.flat_object_identity(header) };
        self.register_handle(id, header);
        id.to_i64()
    }

    /// Resolves a numeric handle previously created by [`Self::register_flat_handle`],
    /// returning a newly rooted `(*mut ObjectHeader, GlobalRootSlot)` if still live.
    #[must_use]
    pub fn lookup_flat_handle(&self, handle: i64) -> Option<(*mut ObjectHeader, GlobalRootSlot)> {
        let id = ObjectId::from_i64(handle);
        let header = self.lookup_handle(id)?;
        if !self.is_live_header_with_id(header, id) {
            return None;
        }
        // Reject Rust `Gc<T>` allocations (`RUST_KIND_BIT` set) so they can never be
        // type-confused with flat JVM objects or arrays sharing `handle_index`.
        // SAFETY: `is_live_header_with_id` verified `header` belongs to an active block/LOS.
        if unsafe { (&*header).is_rust_gc() } {
            return None;
        }
        self.shade_for_resurrection(header);
        let slot = self.insert_global_root(header);
        Some((header, slot))
    }

    /// Validates a raw heap `ObjectHeader` address and roots it as a live flat JVM object or array.
    ///
    /// Returns `None` if `address` is zero, unaligned, does not refer to an active allocation
    /// header in this collector, refers to a Rust `Gc<T>` allocation rather than a flat JVM
    /// object, or has an unrecognized `TypeTable` ID.
    #[must_use]
    pub fn try_root_live_flat_header(
        &self,
        address: usize,
    ) -> Option<(*mut ObjectHeader, GlobalRootSlot)> {
        if address == 0 || !address.is_multiple_of(align_of::<ObjectHeader>()) {
            return None;
        }
        let header = std::ptr::with_exposed_provenance_mut::<ObjectHeader>(address);
        if !self.arena.is_active_header(header) {
            return None;
        }
        // Shade before rooting so a concurrent SATB mark cannot miss the newly rooted object,
        // then re-verify the header is still active to close any race with concurrent sweeping.
        self.shade_for_resurrection(header);
        let slot = self.insert_global_root(header);
        if !self.arena.is_active_header(header) {
            self.remove_global_root_with_satb(slot, header);
            return None;
        }
        // SAFETY: `header` is rooted and verified to belong to an active block or LOS span.
        let (is_rust_gc, type_id) = unsafe {
            let hdr = &*header;
            (hdr.is_rust_gc(), hdr.type_id)
        };
        if is_rust_gc || type_id == 0 || self.types().get(type_id).is_none() {
            self.remove_global_root_with_satb(slot, header);
            return None;
        }
        Some((header, slot))
    }

    // -----------------------------------------------------------------------
    // Rust `Gc<T>` Allocation Facade (Backed Directly by Immix TLAB / LOS)
    // -----------------------------------------------------------------------

    pub(crate) fn allocate_rust_guard<T: Trace + 'static>(
        self: &Arc<Self>,
        data: T,
        finalize_fn: Option<FinalizerFn>,
        allow_recovery: bool,
    ) -> Result<GcRootGuard<T>> {
        let (header, slot) = self
            .allocate_rust_raw(data, finalize_fn, allow_recovery, true)
            .map_err(|(err, _)| err)?;
        let edge = Gc::from_header_edge(Arc::downgrade(self), header);
        Ok(GcRootGuard::new(self.clone(), slot, edge))
    }

    pub(crate) fn allocate_rust_guard_once<T: Trace + 'static>(
        self: &Arc<Self>,
        data: T,
        finalize_fn: Option<FinalizerFn>,
    ) -> std::result::Result<GcRootGuard<T>, (Error, T)> {
        let (header, slot) = self.allocate_rust_raw(data, finalize_fn, false, true)?;
        let edge = Gc::from_header_edge(Arc::downgrade(self), header);
        Ok(GcRootGuard::new(self.clone(), slot, edge))
    }

    pub(crate) fn allocate_rust_unrooted<T: Trace + 'static>(
        &self,
        data: T,
        finalize_fn: Option<FinalizerFn>,
        allow_recovery: bool,
    ) -> Result<Gc<T>> {
        let (header, _) = self
            .allocate_rust_raw(data, finalize_fn, allow_recovery, false)
            .map_err(|(err, _)| err)?;
        Ok(Gc::from_header_edge(self.weak_self(), header))
    }

    #[expect(
        clippy::too_many_lines,
        reason = "atomic publication of Immix/LOS header, payload, drop list, and root slot"
    )]
    fn allocate_rust_raw<T: Trace + 'static>(
        &self,
        data: T,
        finalize_fn: Option<FinalizerFn>,
        allow_recovery: bool,
        register_root: bool,
    ) -> std::result::Result<(*mut ObjectHeader, GlobalRootSlot), (Error, T)> {
        let type_id = rust_type_id::<T>(finalize_fn);
        let payload_size = size_of::<T>().max(1);
        let align = align_of::<T>().max(HEADER_SIZE);
        let total_size = align_granule(HEADER_SIZE.saturating_add(payload_size));
        let external = data.external_size();
        let Some(charged) = size_of::<T>().checked_add(external) else {
            return Err((Error::OutOfMemory, data));
        };

        let reserve_res = if allow_recovery {
            self.reserve_managed_bytes(charged)
        } else {
            self.try_reserve_managed_bytes_once(charged)
        };
        if let Err(err) = reserve_res {
            return Err((err, data));
        }

        let has_heap_owner = data.heap_owner().is_some();
        let needs_drop = std::mem::needs_drop::<T>() || finalize_fn.is_some() || has_heap_owner;
        let drop_flag = if needs_drop { HAS_DROP_BIT } else { 0 };
        let aux = u32::try_from(charged).unwrap_or(0);

        // Assign a unique 48-bit ObjectId eagerly on Rust Gc<T> allocations (1 thread-local add)
        // so stale-edge checks and post-reclamation `Gc::identity()` never dereference dead memory.
        let raw_id =
            ObjectId::allocate().map_or(1, |id| id.to_i64().cast_unsigned()) & ((1u64 << 48) - 1);
        let raw_id = if raw_id == 0 { 1 } else { raw_id };
        let base_flags = RUST_KIND_BIT | drop_flag | HASH_BIT | (raw_id << ID_HASH_SHIFT);

        let publish_in_place = |header: *mut ObjectHeader,
                                is_los: bool,
                                is_ext: bool,
                                mut value: T|
         -> (*mut ObjectHeader, GlobalRootSlot) {
            let los_flag = if is_los { LOS_BIT } else { 0 };
            let ext_flag = if is_ext { EXTERNAL_LOS_BIT } else { 0 };
            let mark_word = self.current_alloc_mark_word() | base_flags | los_flag | ext_flag;
            // SAFETY: `header` is a freshly allocated, properly aligned region of `total_size`.
            unsafe {
                (*header).init(mark_word, type_id, aux);
            }

            let payload_ptr = ObjectHeader::payload_ptr(header);
            let weak_gc = self.weak_self();
            // SAFETY: `value` is exclusively owned right here before publication into `header`.
            let owner_ctx =
                unsafe { crate::TraceOwner::new_unchecked(&weak_gc, payload_ptr as usize) };
            // SAFETY: `header` is freshly allocated and `value` is being attached to it.
            unsafe {
                value.attach(owner_ctx);
            }

            // Write `T` directly into the inline payload immediately after the 16-byte header.
            // SAFETY: `payload_ptr` is aligned to `align` and has room for `size_of::<T>()`.
            unsafe {
                std::ptr::write(payload_ptr.cast::<T>(), value);
            }

            // Register `obj_start_bitmap` bit & drop entry BEFORE releasing TLAB lock!
            if !is_los {
                // SAFETY: non-LOS object sits inside a 64 KiB-aligned Immix block.
                let block = unsafe { BlockHeader::from_interior_ptr(header.cast::<u8>()) };
                let offset = (header as usize) & BLOCK_MASK;
                // SAFETY: `block` is exclusively held in `BLOCK_STATE_ALLOCATING` by TLAB lock.
                let blk = unsafe { &*block };
                blk.set_object_start(offset);
                if needs_drop {
                    blk.register_drop_entry(DropEntry {
                        header,
                        charged_bytes: charged,
                    });
                }
            }

            let root_slot = if register_root {
                self.insert_global_root(header)
            } else {
                GlobalRootSlot::from_usize(0)
            };
            // Objects allocated during active marking live in G1-TAMS-protected blocks/LOS;
            // if they carry Rust GC children, enqueue them so children in sweep_blocks are traced!
            if T::may_contain_gc_references()
                && let Some(_barrier) = self.begin_mark_barrier()
            {
                self.enqueue_mark_root(header);
            }
            self.live_objects.fetch_add(1, Ordering::Relaxed);
            (header, root_slot)
        };

        if total_size <= MAX_IMMIX_OBJECT_SIZE && align <= HEADER_SIZE {
            // Hold the TLAB lock across allocation AND full publication (header, payload,
            // obj_start_bitmap, DropEntry, GlobalRoot) so neither another thread nor
            // `retire_idle_and_self_tlabs()` can retire/sweep this block mid-construction!
            let mut value_opt = Some(data);
            let mut run_tlab = |tlab: &mut Tlab,
                                slot: &MutatorSlot,
                                attach_for_publish: bool|
             -> Result<(*mut ObjectHeader, GlobalRootSlot)> {
                // Refill BEFORE attaching fallback slot so refill's recovery/assist never
                // holds `fallback.slot` attached while competing for `step_lock`.
                if tlab.remaining_bytes() < total_size {
                    if allow_recovery {
                        tlab.refill(self, slot, total_size, false)?;
                    } else {
                        tlab.retire_block(self, slot);
                        let blk = self
                            .arena
                            .acquire_empty_block(self.current_tams_cycle_id())?;
                        tlab.block = blk;
                        tlab.recycling = false;
                        tlab.cursor = BlockHeader::payload_start(blk);
                        tlab.limit = BlockHeader::payload_end(blk);
                        slot.active_tlab_block.store(blk, Ordering::Release);
                    }
                }
                let _publish_attach = attach_for_publish.then(|| {
                    let prev = slot.attach();
                    DetachSlot(slot, prev)
                });
                let raw = tlab
                    .alloc_fast_uncounted(total_size)
                    .ok_or(Error::OutOfMemory)?;
                let header = raw.cast::<ObjectHeader>();
                let Some(val) = value_opt.take() else {
                    return Err(Error::OutOfMemory);
                };
                let result = publish_in_place(header, false, false, val);
                if !tlab.block.is_null() {
                    // SAFETY: `tlab.block` is exclusively held by this TLAB lock.
                    let blk = unsafe { &*tlab.block };
                    blk.charged_bytes.fetch_add(charged, Ordering::Relaxed);
                    blk.object_count.fetch_add(1, Ordering::Relaxed);
                }
                Ok(result)
            };

            let alloc_res = if let Some(res) =
                with_current_tlab(self, |tlab, slot| run_tlab(tlab, slot, false))
            {
                res
            } else {
                let mut fallback = lock(&self.fallback);
                match fallback.as_mut() {
                    Some(fb) => run_tlab(&mut fb.tlab, &fb.slot, true),
                    None => Err(Error::OutOfMemory),
                }
            };

            match alloc_res {
                Ok(pair) => Ok(pair),
                Err(err) => {
                    self.release_managed_bytes(charged);
                    if let Some(val) = value_opt {
                        Err((err, val))
                    } else {
                        // `value_opt` is only taken after allocation succeeds above.
                        Ok((std::ptr::null_mut(), GlobalRootSlot::from_usize(0)))
                    }
                }
            }
        } else {
            // Attach while allocating & publishing LOS so no concurrent RootScan/Remark
            // handshake can complete between `allocate_large` and `insert_global_root`!
            let fallback_attach = if current_thread_slot().is_none() {
                let slot = lock(&self.fallback).as_ref().map(|fb| fb.slot.clone());
                slot.map(|s| {
                    let prev = s.attach();
                    (s, prev)
                })
            } else {
                None
            };
            let _detach_guard = DetachFallback(fallback_attach);
            // Large Object Space path (`born_cycle_id` read while attached so G1-TAMS protects it).
            let born_cycle = self.current_cycle_id();
            let tams_cycle = self.current_tams_cycle_id();
            let (header, is_ext, _) = match self
                .arena
                .allocate_large(total_size, align, charged, born_cycle, tams_cycle)
            {
                Ok(triple) => triple,
                Err(err) => {
                    self.release_managed_bytes(charged);
                    return Err((err, data));
                }
            };
            Ok(publish_in_place(header, true, is_ext, data))
        }
    }

    // -----------------------------------------------------------------------
    // Managed Byte Budget, Pacing & Bounded Mutator Assist
    // -----------------------------------------------------------------------

    /// Current live managed byte charge.
    #[inline]
    #[must_use]
    pub fn managed_bytes(&self) -> usize {
        self.managed_bytes.load(Ordering::Relaxed)
    }

    pub(crate) fn record_object_allocated(&self, count: usize) {
        self.live_objects.fetch_add(count, Ordering::Relaxed);
    }

    pub(crate) fn record_tlab_managed_bytes(&self, bytes: usize) {
        let new_live = self
            .managed_bytes
            .fetch_add(bytes, Ordering::Relaxed)
            .saturating_add(bytes);
        self.peak_heap_bytes.fetch_max(new_live, Ordering::Relaxed);
        self.account_tlab_bytes(bytes);
    }

    pub(crate) fn account_tlab_bytes(&self, bytes: usize) {
        let debt = self
            .allocation_debt
            .fetch_add(bytes, Ordering::Relaxed)
            .saturating_add(bytes);
        self.cumulative_allocated
            .fetch_add(bytes as u64, Ordering::Relaxed);
        self.check_pacing_trigger(debt);
    }

    pub(crate) fn try_reserve_managed_bytes_once(&self, size: usize) -> Result<()> {
        let limit = self.config.max_heap_bytes;
        if limit == usize::MAX {
            let new_live = self
                .managed_bytes
                .fetch_add(size, Ordering::Relaxed)
                .saturating_add(size);
            self.peak_heap_bytes.fetch_max(new_live, Ordering::Relaxed);
            self.account_tlab_bytes(size);
            return Ok(());
        }
        let mut cur = self.managed_bytes.load(Ordering::Relaxed);
        loop {
            let Some(next) = cur.checked_add(size) else {
                return Err(Error::OutOfMemory);
            };
            if next > limit {
                return Err(Error::OutOfMemory);
            }
            match self.managed_bytes.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    self.peak_heap_bytes.fetch_max(next, Ordering::Relaxed);
                    self.account_tlab_bytes(size);
                    return Ok(());
                }
                Err(observed) => cur = observed,
            }
        }
    }

    pub(crate) fn reserve_managed_bytes(&self, size: usize) -> Result<()> {
        if self.try_reserve_managed_bytes_once(size).is_ok() {
            return Ok(());
        }
        // Budget reached: perform recovery collection (bounded young then full) and retry.
        self.make_room(size)?;
        self.try_reserve_managed_bytes_once(size)
    }

    pub(crate) fn release_managed_bytes(&self, size: usize) {
        let _ = self
            .managed_bytes
            .try_update(Ordering::AcqRel, Ordering::Relaxed, |cur| {
                Some(cur.saturating_sub(size))
            });
    }

    /// Prepares headroom before a TLAB refill, triggering concurrent GC, performing
    /// bounded mutator assist, or recovering headroom when heap occupancy approaches `max_heap_bytes`.
    ///
    /// # Errors
    /// Returns [`Error::OutOfMemory`] if `min_bytes` exceeds `max_heap_bytes` even after collection.
    pub(crate) fn prepare_tlab_refill(&self, min_bytes: usize, check_budget: bool) -> Result<()> {
        let limit = self.config.max_heap_bytes;
        if limit == usize::MAX {
            return Ok(());
        }
        let has_cell_guards = crate::cell::has_guards();
        let live = self.managed_bytes.load(Ordering::Relaxed);
        if check_budget && !has_cell_guards && live.saturating_add(min_bytes) > limit {
            self.make_room(min_bytes)?;
            return Ok(());
        }
        // Trigger background cycle proactively at 55% occupancy (only locking if idle).
        let trigger = (limit * 55) / 100;
        if live.saturating_add(min_bytes) > trigger {
            if !self.cycle_active.load(Ordering::Relaxed) {
                self.request_collection(CollectionKind::Young);
            }
            // If headroom is critically low (< 10%), perform a bounded assist step right here
            // instead of risking OOM under a burst of allocations, unless a managed cell guard
            // is held on this thread (to preserve lock ordering with `RwLock::trace`).
            if !has_cell_guards && live.saturating_add(min_bytes) > (limit * 9) / 10 {
                let _ = self.step();
            }
        }
        Ok(())
    }

    pub(crate) fn acquire_empty_block_with_recovery(&self) -> Result<*mut BlockHeader> {
        let tams = self.current_tams_cycle_id();
        if let Ok(blk) = self.arena.acquire_empty_block(tams) {
            return Ok(blk);
        }
        if crate::cell::has_guards() {
            self.request_collection(CollectionKind::Full);
            return self.arena.acquire_empty_block(self.current_tams_cycle_id());
        }
        // Arena out of free blocks -> run a full collection and retry once.
        self.collect_full()?;
        self.arena.acquire_empty_block(self.current_tams_cycle_id())
    }

    fn check_pacing_trigger(&self, debt: usize) {
        if self.config.allocation_threshold == usize::MAX {
            return;
        }
        let limit = self.config.max_heap_bytes;
        let threshold = if limit == usize::MAX {
            self.config.allocation_threshold
        } else if self.config.allocation_threshold
            == crate::config::DEFAULT_ALLOCATION_THRESHOLD_BYTES
        {
            // Scale default young pacing trigger to ~45% of bounded heap (up to 32 MiB) so
            // 64 MiB+ heaps avoid 1,000+ GCs/sec churn while leaving >50% concurrent headroom.
            ((limit * 45) / 100).clamp(256 * 1024, 32 * 1024 * 1024)
        } else {
            self.config
                .allocation_threshold
                .min((limit / 2).max(256 * 1024))
        };
        if debt >= threshold {
            self.allocation_debt.store(0, Ordering::Relaxed);
            if !self.cycle_active.load(Ordering::Relaxed) {
                self.request_collection(CollectionKind::Young);
            }
        } else if limit != usize::MAX
            && !self.cycle_active.load(Ordering::Relaxed)
            && (self.managed_bytes.load(Ordering::Relaxed) >= (limit * 55) / 100
                || (limit >= BLOCK_SIZE * 4
                    && self.arena.committed_blocks().saturating_mul(BLOCK_SIZE)
                        >= (limit * 45) / 100))
        {
            self.allocation_debt.store(0, Ordering::Relaxed);
            self.request_collection(CollectionKind::Young);
        }
    }

    /// Ensures `size` bytes of managed headroom are available, triggering collection if needed.
    ///
    /// # Errors
    /// Returns [`Error::OutOfMemory`] if `size` cannot fit even after full collection.
    pub fn make_room(&self, size: usize) -> Result<()> {
        let limit = self.config.max_heap_bytes;
        if limit == usize::MAX {
            return Ok(());
        }
        if size > limit {
            return Err(Error::OutOfMemory);
        }
        if self
            .managed_bytes
            .load(Ordering::Relaxed)
            .saturating_add(size)
            <= limit
        {
            return Ok(());
        }
        let _measure = self
            .diagnostics
            .allocation_recovery
            .measure(self.config.diagnostics);
        // Try young collection first if we haven't already; then full collection.
        self.run_collection_to_completion(CollectionKind::Young)?;
        if self
            .managed_bytes
            .load(Ordering::Relaxed)
            .saturating_add(size)
            <= limit
        {
            return Ok(());
        }
        self.collect_full()?;
        if self
            .managed_bytes
            .load(Ordering::Relaxed)
            .saturating_add(size)
            <= limit
        {
            return Ok(());
        }
        // One more full pass in case finalizers/weak references freed additional graphs.
        self.collect_full()?;
        if self
            .managed_bytes
            .load(Ordering::Relaxed)
            .saturating_add(size)
            <= limit
        {
            Ok(())
        } else {
            Err(Error::OutOfMemory)
        }
    }

    /// Asynchronously ensures `size` bytes of managed headroom are available.
    ///
    /// # Errors
    /// Returns [`Error::OutOfMemory`] if `size` cannot fit even after full collection.
    pub async fn make_room_async(&self, size: usize) -> Result<()> {
        let limit = self.config.max_heap_bytes;
        if limit == usize::MAX
            || self
                .managed_bytes
                .load(Ordering::Relaxed)
                .saturating_add(size)
                <= limit
        {
            return Ok(());
        }
        if size > limit {
            return Err(Error::OutOfMemory);
        }
        let _measure = self
            .diagnostics
            .async_allocation_recovery
            .measure(self.config.diagnostics);
        self.collect_full_async().await?;
        if self
            .managed_bytes
            .load(Ordering::Relaxed)
            .saturating_add(size)
            <= limit
        {
            return Ok(());
        }
        self.collect_full_async().await?;
        if self
            .managed_bytes
            .load(Ordering::Relaxed)
            .saturating_add(size)
            <= limit
        {
            Ok(())
        } else {
            Err(Error::OutOfMemory)
        }
    }

    /// Records external allocation bytes against the pacing trigger.
    pub fn record_allocation(&self, size: usize) {
        self.account_tlab_bytes(size);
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

        // Drain recyclable pool before snapshotting sweepable blocks so no TLAB can claim
        // a recyclable block concurrently with this cycle's sweep!
        self.arena.clear_recyclable_pool();

        // Prepare per-block mark bitmaps BEFORE activating SATB (`satb_active = 1`) so ZERO
        // mutator or marker can observe stale bits or race with `clear_mark_bitmap()`.
        // G1-TAMS: snapshot ONLY non-ALLOCATING blocks into `sweep_blocks`.
        let blocks = self.arena.snapshot_active_blocks();
        let mut sweepable = Vec::with_capacity(blocks.len());
        let mut allocating = Vec::new();
        for blk in blocks {
            // SAFETY: `blk` is a live block in the arena.
            let hdr = unsafe { &*blk };
            if hdr.state.load(Ordering::Acquire) == BLOCK_STATE_ALLOCATING {
                hdr.clear_mark_bitmap();
                hdr.sweep_cycle_id.store(0, Ordering::Release);
                allocating.push(blk);
                continue;
            }
            if kind == CollectionKind::Full || hdr.generation.load(Ordering::Acquire) == GEN_YOUNG {
                hdr.prepare_for_cycle(cycle.cycle_id);
                sweepable.push(blk);
            } else {
                // GEN_OLD blocks are never marked during Young GC; skip 64-word bitmap clear!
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

    fn execute_root_scan(&self, kind: CollectionKind, cycle_id: u32) {
        {
            let cycle = lock(&self.cycle);
            if cycle.stage != CycleStage::RootScan {
                return;
            }
        }

        // 1. Asynchronous thread-local handshake across all registered mutators (zero global STW!).
        let self_slot = crate::handshake::current_attached_slot()
            .or_else(current_thread_slot)
            .map(|ptr| {
                // SAFETY: `current_attached_slot` is live while current thread's attach guard is active.
                unsafe { &*ptr }
            });
        let mut discovered_roots = Vec::with_capacity(256);
        self.handshake.execute_handshake(
            self_slot,
            self.current_alloc_mark_word(),
            self.config.diagnostics,
            |hdr| {
                discovered_roots.push(hdr);
            },
        );
        // Every mutator has now synchronized after `satb_active = 1` and had its stack roots
        // scanned. Publish post-RootScan G1-TAMS so all Immix blocks & LOS spans acquired
        // from this point onward are implicitly live (black) and skipped by marking & SATB!
        self.tams_cycle_id.store(cycle_id, Ordering::Release);

        // 2. Scan all 16 sharded GlobalRoots (owning Gc<T>, Java statics, class mirrors, pending refs).
        self.global_roots.visit_all(|hdr| {
            discovered_roots.push(hdr);
        });

        // 3. Mark all discovered roots into a local mark buffer and flush once.
        let mut local_stack = Vec::with_capacity(256);
        let mut local_marked = 0usize;
        for hdr in discovered_roots {
            self.mark_header_into(hdr, kind, cycle_id, &mut local_stack, &mut local_marked);
        }

        // 4. For Young collections, scan dirty cards in OLD blocks and OLD external LOS!
        if kind == CollectionKind::Young {
            self.scan_old_dirty_cards(cycle_id);
        }

        if local_marked > 0 {
            self.objects_marked_total
                .fetch_add(local_marked, Ordering::Relaxed);
        }
        if !local_stack.is_empty() {
            let mut queue = lock(&self.mark_queue);
            queue.extend(local_stack.into_iter().map(MarkWork::plain));
        }

        let mut cycle = lock(&self.cycle);
        if cycle.stage == CycleStage::RootScan {
            cycle.stage = CycleStage::Marking;
            self.cycle_cv.notify_all();
        }
    }

    fn scan_old_dirty_cards(&self, cycle_id: u32) {
        let mut deferred_old_work: Vec<MarkWork> = Vec::new();

        // Scan Immix OLD blocks' dirty cards.
        let blocks = self.arena.snapshot_active_blocks();
        for blk in blocks {
            // SAFETY: `blk` is a live block in the arena.
            let hdr = unsafe { &*blk };
            if hdr.generation.load(Ordering::Acquire) != GEN_OLD {
                continue;
            }
            // SAFETY: `blk` is a live OLD Immix block belonging to this arena.
            unsafe {
                self.arena.scan_and_clear_dirty_cards(blk, 1, |card_idx| {
                    let _ = CARD_SCAN_SAW_YOUNG.try_with(|saw| saw.set(false));
                    BlockHeader::visit_objects_in_card(blk, card_idx, |obj_hdr| {
                        // SAFETY: `obj_hdr` came from `obj_start_bitmap` inside live OLD `blk`.
                        let obj = &*obj_hdr;
                        if obj.is_rust_gc() {
                            if rust_type_descriptor(obj.type_id)
                                .is_some_and(|desc| desc.may_contain_refs)
                            {
                                deferred_old_work.push(MarkWork {
                                    header: obj_hdr,
                                    offset: 0,
                                    old_source: OldCardSource::ImmixCard {
                                        block: blk,
                                        card_idx,
                                    },
                                    saw_young: false,
                                });
                            }
                        } else {
                            self.trace_object_for_cycle(obj_hdr, CollectionKind::Young, cycle_id);
                        }
                    });
                    CARD_SCAN_SAW_YOUNG.try_with(Cell::get).unwrap_or(true)
                });
            }
        }

        // Scan OLD Arena LOS spans' dirty cards (Native Unix).
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        {
            let spans = self.arena.snapshot_arena_los_spans();
            for (span, obj_hdr) in spans {
                // SAFETY: `obj_hdr` sits at `BLOCK_HEADER_SIZE` inside `span.start_block`.
                let blk = unsafe { BlockHeader::from_interior_ptr(obj_hdr.cast::<u8>()) };
                // SAFETY: `blk` is the head block of `span`.
                if unsafe { (&*blk).generation.load(Ordering::Acquire) } != GEN_OLD {
                    continue;
                }
                // SAFETY: `blk` is the live head block of `span`.
                unsafe {
                    self.arena
                        .scan_and_clear_dirty_cards(blk, span.span_blocks, |card_idx| {
                            let _ = CARD_SCAN_SAW_YOUNG.try_with(|saw| saw.set(false));
                            self.trace_los_card_for_young(obj_hdr, card_idx, cycle_id);
                            CARD_SCAN_SAW_YOUNG.try_with(Cell::get).unwrap_or(true)
                        });
                }
            }
        }

        // Scan OLD External LOS entries with dirty cards.
        let dirty_external: Vec<*mut ObjectHeader> = {
            let los = lock(&self.arena.external_los);
            los.iter()
                .filter_map(|entry| {
                    (entry.generation == GEN_OLD && entry.dirty_card.swap(false, Ordering::AcqRel))
                        .then_some(entry.header)
                })
                .collect()
        };
        for obj_hdr in dirty_external {
            // SAFETY: `obj_hdr` is a live OLD external LOS header.
            let obj = unsafe { &*obj_hdr };
            if obj.is_rust_gc() {
                if rust_type_descriptor(obj.type_id).is_some_and(|desc| desc.may_contain_refs) {
                    deferred_old_work.push(MarkWork {
                        header: obj_hdr,
                        offset: 0,
                        old_source: OldCardSource::ExternalLos(obj_hdr),
                        saw_young: false,
                    });
                }
            } else {
                let _ = CARD_SCAN_SAW_YOUNG.try_with(|saw| saw.set(false));
                self.trace_object_for_cycle(obj_hdr, CollectionKind::Young, cycle_id);
                if CARD_SCAN_SAW_YOUNG.try_with(Cell::get).unwrap_or(true) {
                    self.arena.mark_external_los_card(obj_hdr);
                }
            }
        }

        if !deferred_old_work.is_empty() {
            lock(&self.mark_queue).extend(deferred_old_work);
        }
    }

    #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
    fn trace_los_card_for_young(&self, obj_hdr: *mut ObjectHeader, card_idx: usize, cycle_id: u32) {
        // SAFETY: `obj_hdr` is a valid live LOS object header.
        let hdr = unsafe { &*obj_hdr };
        if !hdr.is_rust_gc()
            && let Some(desc) = self.types.get(hdr.type_id)
            && matches!(desc.kind, FlatObjectKind::ReferenceArray)
        {
            // Fast lock-free slice-only card scan for huge flat reference arrays (e.g., Object[4097]!).
            let len = hdr.aux as usize;
            let card_start_off = card_idx * CARD_SIZE;
            let card_end_off = card_start_off + CARD_SIZE;
            let payload_start_off = BLOCK_HEADER_SIZE + HEADER_SIZE;
            let elem_bytes = size_of::<HeapRef>();
            let start_elem = card_start_off.saturating_sub(payload_start_off) / elem_bytes;
            let end_elem = card_end_off
                .saturating_sub(payload_start_off)
                .div_ceil(elem_bytes)
                .min(len);
            let payload = ObjectHeader::payload_ptr(obj_hdr).cast::<AtomicPtr<ObjectHeader>>();
            for idx in start_elem..end_elem {
                // SAFETY: `idx < len` within the live reference array.
                let child = unsafe { (&*payload.add(idx)).load(Ordering::Acquire) };
                if !child.is_null() {
                    self.mark_header(child, CollectionKind::Young, cycle_id);
                }
            }
            return;
        }
        self.trace_object_for_cycle(obj_hdr, CollectionKind::Young, cycle_id);
    }

    fn retain_old_card_if_needed(&self, work: &MarkWork) {
        if !work.saw_young {
            return;
        }
        match work.old_source {
            OldCardSource::None => {}
            OldCardSource::ImmixCard { block, card_idx } => {
                // SAFETY: `block` is a live OLD Immix block during a minor cycle.
                unsafe {
                    self.arena.mark_card_index_dirty(block, card_idx);
                }
            }
            OldCardSource::ExternalLos(header) => {
                self.arena.mark_external_los_card(header);
            }
        }
    }

    fn trace_work_step(
        &self,
        work: &mut MarkWork,
        budget: usize,
        kind: CollectionKind,
        cycle_id: u32,
    ) -> TraceProgress {
        if work.header.is_null() {
            return TraceProgress::Complete;
        }
        let _ = CARD_SCAN_SAW_YOUNG.try_with(|saw| saw.set(false));
        // SAFETY: `work.header` is live during marking.
        let hdr = unsafe { &*work.header };
        let progress = if hdr.is_rust_gc() {
            if let Some(desc) = rust_type_descriptor(hdr.type_id)
                && desc.may_contain_refs
            {
                let payload = ObjectHeader::payload_ptr(work.header);
                // SAFETY: `payload` is a live initialized `T`.
                unsafe { (desc.trace_step_fn)(payload, self, work.offset, budget) }
            } else {
                TraceProgress::Complete
            }
        } else {
            self.trace_object_for_cycle(work.header, kind, cycle_id);
            TraceProgress::Complete
        };
        if CARD_SCAN_SAW_YOUNG.try_with(Cell::get).unwrap_or(false) {
            work.saw_young = true;
        }
        progress
    }

    fn execute_mark_batch_parallel(
        &self,
        mut local_stack: Vec<MarkWork>,
        kind: CollectionKind,
        cycle_id: u32,
    ) {
        let mut remaining = self.config.incremental_step_size.max(8);
        let mut deferred = Vec::new();
        let mut children = Vec::new();
        let mut local_marked = 0usize;
        while remaining > 0 {
            let Some(mut item) = local_stack.pop() else {
                break;
            };
            let prev_offset = item.offset;
            // SAFETY: mark work retains a live header until the cycle finishes.
            let progress = if unsafe { (&*item.header).is_rust_gc() } {
                self.trace_work_step(&mut item, remaining, kind, cycle_id)
            } else {
                self.trace_object_for_cycle_into(
                    item.header,
                    kind,
                    cycle_id,
                    &mut children,
                    &mut local_marked,
                );
                local_stack.extend(children.drain(..).map(MarkWork::plain));
                TraceProgress::Complete
            };
            match progress {
                TraceProgress::Complete => {
                    self.retain_old_card_if_needed(&item);
                    remaining = remaining.saturating_sub(1);
                }
                TraceProgress::Continue(offset) => {
                    let consumed = offset.saturating_sub(prev_offset).max(1);
                    item.offset = offset;
                    local_stack.push(item);
                    remaining = remaining.saturating_sub(consumed);
                }
                TraceProgress::Busy => {
                    deferred.push(item);
                    remaining = remaining.saturating_sub(1);
                }
            }
        }
        if local_marked > 0 {
            self.objects_marked_total
                .fetch_add(local_marked, Ordering::Relaxed);
        }
        if !local_stack.is_empty() || !deferred.is_empty() {
            let mut queue = lock(&self.mark_queue);
            queue.splice(0..0, deferred);
            queue.extend(local_stack);
        }
        let mut cycle = lock(&self.cycle);
        cycle.active_markers = cycle.active_markers.saturating_sub(1);
        if cycle.stage == CycleStage::Marking
            && cycle.active_markers == 0
            && lock(&self.mark_queue).is_empty()
        {
            cycle.stage = CycleStage::Remark;
            self.cycle_cv.notify_all();
        }
    }

    fn execute_remark(&self, kind: CollectionKind, cycle_id: u32) {
        // Second asynchronous handshake drains any remaining mutator SATB buffers and
        // updates any newly registered roots before closing marking!
        let self_slot = crate::handshake::current_attached_slot()
            .or_else(current_thread_slot)
            .map(|ptr| {
                // SAFETY: active thread's attach guard keeps slot alive.
                unsafe { &*ptr }
            });
        let mut satb_roots = Vec::new();
        self.handshake.execute_handshake(
            self_slot,
            self.current_alloc_mark_word(),
            self.config.diagnostics,
            |hdr| {
                satb_roots.push(hdr);
            },
        );
        // Also re-scan global roots created concurrently during marking.
        self.global_roots.visit_all(|hdr| {
            satb_roots.push(hdr);
        });
        let mut local_stack = Vec::with_capacity(satb_roots.len().max(64));
        let mut local_marked = 0usize;
        for hdr in satb_roots {
            self.mark_header_into(hdr, kind, cycle_id, &mut local_stack, &mut local_marked);
        }
        if local_marked > 0 {
            self.objects_marked_total
                .fetch_add(local_marked, Ordering::Relaxed);
        }
        if !local_stack.is_empty() {
            lock(&self.mark_queue).extend(local_stack.into_iter().map(MarkWork::plain));
        }
        // For Young collections, re-scan any old cards dirtied concurrently during marking.
        if kind == CollectionKind::Young {
            self.scan_old_dirty_cards(cycle_id);
        }
        // Drain transitive closure from remark roots without deadlocking on busy locks.
        if !self.drain_mark_queue(kind, cycle_id, false) {
            return;
        }

        let mut cycle = lock(&self.cycle);
        if cycle.stage == CycleStage::Remark {
            cycle.stage = CycleStage::RefProcess;
        }
    }

    fn drain_mark_queue(&self, kind: CollectionKind, cycle_id: u32, force_complete: bool) -> bool {
        let step_budget = self.config.incremental_step_size.max(64);
        loop {
            let batch: Vec<MarkWork> = {
                let mut queue = lock(&self.mark_queue);
                if queue.is_empty() {
                    return true;
                }
                std::mem::take(&mut *queue)
            };
            let mut deferred: Vec<MarkWork> = Vec::new();
            let mut progressed = false;
            for mut item in batch {
                match self.trace_work_step(&mut item, step_budget, kind, cycle_id) {
                    TraceProgress::Complete => {
                        self.retain_old_card_if_needed(&item);
                        progressed = true;
                    }
                    TraceProgress::Continue(next_offset) => {
                        item.offset = next_offset;
                        deferred.push(item);
                        progressed = true;
                    }
                    TraceProgress::Busy => {
                        if force_complete && !crate::cell::has_guards() {
                            let _ = CARD_SCAN_SAW_YOUNG.try_with(|saw| saw.set(false));
                            self.trace_object_for_cycle(item.header, kind, cycle_id);
                            if CARD_SCAN_SAW_YOUNG.try_with(Cell::get).unwrap_or(false) {
                                item.saw_young = true;
                            }
                            self.retain_old_card_if_needed(&item);
                            progressed = true;
                        } else {
                            deferred.push(item);
                        }
                    }
                }
            }
            if !deferred.is_empty() {
                let mut queue = lock(&self.mark_queue);
                queue.splice(0..0, deferred);
                if !progressed {
                    return false;
                }
            }
        }
    }

    /// Returns true if `hdr` is live for `cycle_id` (marked, old during Young, or G1-TAMS newborn).
    fn is_live_for_cycle(
        &self,
        hdr: *mut ObjectHeader,
        kind: CollectionKind,
        cycle_id: u32,
    ) -> bool {
        if hdr.is_null() {
            return false;
        }
        // SAFETY: `hdr` has not been swept yet during `RefProcess`.
        let obj = unsafe { &*hdr };
        if kind == CollectionKind::Young && obj.is_old() {
            return true;
        }
        if !obj.is_los() {
            // SAFETY: non-LOS object resides inside a 64 KiB Immix block.
            let blk = unsafe { &*BlockHeader::from_interior_ptr(hdr.cast::<u8>()) };
            let offset = (hdr as usize) & BLOCK_MASK;
            return blk.sweep_cycle_id.load(Ordering::Acquire) != cycle_id
                || blk.is_granule_marked(offset);
        }
        if obj.is_external_los() {
            return self.arena.is_external_los_live(hdr, cycle_id);
        }
        // Arena LOS span head block (`sweep_cycle_id` holds `born_cycle_id`).
        // SAFETY: Arena LOS header lives at `BLOCK_HEADER_SIZE` inside its head block.
        let blk = unsafe { &*BlockHeader::from_interior_ptr(hdr.cast::<u8>()) };
        blk.sweep_cycle_id.load(Ordering::Acquire) >= cycle_id
            || blk.tams_cycle_id.load(Ordering::Acquire) >= cycle_id
            || blk.los_marked_cycle_id.load(Ordering::Acquire) == cycle_id
    }

    /// Exact 5-step Java Reference Processor (`Soft -> Weak -> Final -> Tentative Enqueue -> Phantom`).
    #[expect(clippy::too_many_lines, reason = "five ordered Java reference phases")]
    fn execute_ref_process(&self, kind: CollectionKind, cycle_id: u32) {
        let mut examined = 0usize;
        let mut woke_waiters = false;

        let mut tentative_enqueues: Vec<(Arc<WeakSlot>, *mut ObjectHeader)> = Vec::new();
        let mut flat_tentative_enqueues: Vec<*mut ObjectHeader> = Vec::new();
        let live_slots: Vec<Arc<WeakSlot>>;
        let live_flat_refs: Vec<(*mut ObjectHeader, ReferenceKind, usize)>;
        let mut final_marked_any = false;

        // Drain any SATB/mutation work enqueued after remark before weak/soft clearing.
        let _ = self.drain_mark_queue(kind, cycle_id, true);

        // Scope 1: Soft/Weak clearing and Final reference discovery under `reference_lock`.
        // Always release `reference_lock` before calling `drain_mark_queue()` so tracing
        // `cell::RwLock::read()` can never invert lock order with `RwLock::write() -> GcWeak::clear()`.
        {
            let _ref_guard = lock(&self.reference_lock);
            live_slots = {
                let mut guard = lock(&self.weak_slots);
                let mut active = Vec::with_capacity(guard.len());
                guard.retain(|weak| {
                    if let Some(slot) = weak.upgrade() {
                        active.push(slot);
                        true
                    } else {
                        false
                    }
                });
                active
            };
            live_flat_refs = {
                let guard = lock(&self.flat_refs);
                guard
                    .iter()
                    .filter_map(|entry| {
                        let ptr = entry.0;
                        if ptr.is_null() {
                            return None;
                        }
                        // SAFETY: `flat_refs` only holds headers not yet swept.
                        let type_id = unsafe { (&*ptr).type_id };
                        let desc = self.types.get(type_id)?;
                        let ref_kind = desc.reference_kind?;
                        let ref_off = desc.referent_offset as usize;
                        if ref_off < HEADER_SIZE {
                            return None;
                        }
                        Some((ptr, ref_kind, ref_off))
                    })
                    .collect()
            };

            // Step 1: Soft & Weak clearing (precedes Finalization!).
            for slot in &live_slots {
                if !matches!(slot.kind, ReferenceKind::Soft | ReferenceKind::Weak) {
                    continue;
                }
                if slot.cleared.load(Ordering::Acquire) {
                    continue;
                }
                if kind == CollectionKind::Young && slot.target_old.load(Ordering::Acquire) {
                    continue;
                }
                let target = slot.target.load(Ordering::Acquire);
                if target.is_null() {
                    continue;
                }
                examined += 1;
                if !self.is_live_for_cycle(target, kind, cycle_id) {
                    slot.cleared.store(true, Ordering::Release);
                    slot.target.store(std::ptr::null_mut(), Ordering::Release);
                    let owner = slot.owner.load(Ordering::Acquire);
                    if !owner.is_null() && !slot.enqueued.load(Ordering::Acquire) {
                        tentative_enqueues.push((slot.clone(), owner));
                    }
                }
            }
            for &(ref_obj, ref_kind, ref_off) in &live_flat_refs {
                if !matches!(ref_kind, ReferenceKind::Soft | ReferenceKind::Weak) {
                    continue;
                }
                // SAFETY: `ref_obj` is a valid flat Reference header with pointer field at `ref_off`.
                let slot = unsafe {
                    &*ref_obj
                        .cast::<u8>()
                        .add(ref_off)
                        .cast::<AtomicPtr<ObjectHeader>>()
                };
                let target = slot.load(Ordering::Acquire);
                if target.is_null() {
                    continue;
                }
                examined += 1;
                if !self.is_live_for_cycle(target, kind, cycle_id) {
                    slot.store(std::ptr::null_mut(), Ordering::Release);
                    // SAFETY: `ref_obj` is live until Sweep.
                    if unsafe { !(&*ref_obj).is_ref_enqueued() } {
                        flat_tentative_enqueues.push(ref_obj);
                    }
                }
            }

            // Step 2: Final references retain their referent until explicitly cleared and
            // enqueue their owner once the referent becomes finalizer-reachable.
            for slot in &live_slots {
                if slot.kind != ReferenceKind::Final || slot.cleared.load(Ordering::Acquire) {
                    continue;
                }
                if kind == CollectionKind::Young && slot.target_old.load(Ordering::Acquire) {
                    continue;
                }
                let target = slot.target.load(Ordering::Acquire);
                if target.is_null() {
                    continue;
                }
                examined += 1;
                if !self.is_live_for_cycle(target, kind, cycle_id) {
                    self.mark_header(target, kind, cycle_id);
                    final_marked_any = true;
                    let owner = slot.owner.load(Ordering::Acquire);
                    if !owner.is_null() && !slot.enqueued.load(Ordering::Acquire) {
                        tentative_enqueues.push((slot.clone(), owner));
                    }
                }
            }
            for &(ref_obj, ref_kind, ref_off) in &live_flat_refs {
                if ref_kind != ReferenceKind::Final {
                    continue;
                }
                // SAFETY: `ref_obj` is a valid flat Reference header with pointer field at `ref_off`.
                let slot = unsafe {
                    &*ref_obj
                        .cast::<u8>()
                        .add(ref_off)
                        .cast::<AtomicPtr<ObjectHeader>>()
                };
                let target = slot.load(Ordering::Acquire);
                if target.is_null() {
                    continue;
                }
                examined += 1;
                if !self.is_live_for_cycle(target, kind, cycle_id) {
                    self.mark_header(target, kind, cycle_id);
                    final_marked_any = true;
                    // SAFETY: `ref_obj` is live until Sweep.
                    if unsafe { !(&*ref_obj).is_ref_enqueued() } {
                        flat_tentative_enqueues.push(ref_obj);
                    }
                }
            }
        }

        if final_marked_any {
            let _ = self.drain_mark_queue(kind, cycle_id, true);
        }

        // Scope 2: Enqueue reachable Soft/Weak/Final owners, process Phantom references,
        // and prune unreachable flat Reference objects before Sweep.
        let mut phantom_retained_any = false;
        {
            let _ref_guard = lock(&self.reference_lock);
            // Step 3: Enqueue tentative Soft/Weak/Final owners that are now reachable
            // (either strongly OR via Finalization!).
            for (slot, owner) in tentative_enqueues {
                if self.is_live_for_cycle(owner, kind, cycle_id)
                    && slot
                        .enqueued
                        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok()
                {
                    let root_slot = self.insert_global_root(owner);
                    lock(&self.pending_refs).push_back(PendingReference { owner, root_slot });
                    woke_waiters = true;
                }
            }
            for ref_obj in flat_tentative_enqueues {
                if self.is_live_for_cycle(ref_obj, kind, cycle_id)
                    // SAFETY: `ref_obj` is live in this cycle.
                    && unsafe { (&*ref_obj).try_set_ref_enqueued() }
                {
                    let root_slot = self.insert_global_root(ref_obj);
                    lock(&self.pending_refs).push_back(PendingReference {
                        owner: ref_obj,
                        root_slot,
                    });
                    woke_waiters = true;
                }
            }

            // Step 4: Phantom & PhantomRetained references follow finalization.
            for slot in &live_slots {
                if !matches!(
                    slot.kind,
                    ReferenceKind::Phantom | ReferenceKind::PhantomRetained
                ) || slot.cleared.load(Ordering::Acquire)
                {
                    continue;
                }
                if kind == CollectionKind::Young && slot.target_old.load(Ordering::Acquire) {
                    continue;
                }
                let target = slot.target.load(Ordering::Acquire);
                if target.is_null() {
                    continue;
                }
                examined += 1;
                if !self.is_live_for_cycle(target, kind, cycle_id) {
                    if slot.kind == ReferenceKind::Phantom {
                        slot.cleared.store(true, Ordering::Release);
                        slot.target.store(std::ptr::null_mut(), Ordering::Release);
                    } else {
                        // Java 8 PhantomRetained keeps referent alive until explicit `clear()`.
                        self.mark_header(target, kind, cycle_id);
                        phantom_retained_any = true;
                    }
                    let owner = slot.owner.load(Ordering::Acquire);
                    if !owner.is_null()
                        && self.is_live_for_cycle(owner, kind, cycle_id)
                        && slot
                            .enqueued
                            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                            .is_ok()
                    {
                        let root_slot = self.insert_global_root(owner);
                        lock(&self.pending_refs).push_back(PendingReference { owner, root_slot });
                        woke_waiters = true;
                    }
                }
            }
            for &(ref_obj, ref_kind, ref_off) in &live_flat_refs {
                if !matches!(
                    ref_kind,
                    ReferenceKind::Phantom | ReferenceKind::PhantomRetained
                ) {
                    continue;
                }
                // SAFETY: `ref_obj` is a valid flat Reference header with pointer field at `ref_off`.
                let slot = unsafe {
                    &*ref_obj
                        .cast::<u8>()
                        .add(ref_off)
                        .cast::<AtomicPtr<ObjectHeader>>()
                };
                let target = slot.load(Ordering::Acquire);
                if target.is_null() {
                    continue;
                }
                examined += 1;
                if !self.is_live_for_cycle(target, kind, cycle_id) {
                    if ref_kind == ReferenceKind::Phantom {
                        slot.store(std::ptr::null_mut(), Ordering::Release);
                    } else {
                        self.mark_header(target, kind, cycle_id);
                        phantom_retained_any = true;
                    }
                    if self.is_live_for_cycle(ref_obj, kind, cycle_id)
                        // SAFETY: `ref_obj` is live in this cycle.
                        && unsafe { (&*ref_obj).try_set_ref_enqueued() }
                    {
                        let root_slot = self.insert_global_root(ref_obj);
                        lock(&self.pending_refs).push_back(PendingReference {
                            owner: ref_obj,
                            root_slot,
                        });
                        woke_waiters = true;
                    }
                }
            }
        }
        if phantom_retained_any {
            let _ = self.drain_mark_queue(kind, cycle_id, true);
        }
        // Step 5: Prune unreachable flat Reference objects and foreign-slot owners before Sweep!
        {
            let mut guard = lock(&self.flat_refs);
            guard.retain(|entry| self.is_live_for_cycle(entry.0, kind, cycle_id));
        }
        if self.has_foreign_slots.load(Ordering::Acquire) {
            let mut dropped_foreign = Vec::new();
            {
                let mut guard = lock(&self.foreign_slots);
                guard.retain(|&(owner, _), val| {
                    if self.is_live_for_cycle(owner as *mut ObjectHeader, kind, cycle_id) {
                        true
                    } else {
                        dropped_foreign.push(Arc::clone(val));
                        false
                    }
                });
                if guard.is_empty() {
                    self.has_foreign_slots.store(false, Ordering::Release);
                }
            }
            drop(dropped_foreign);
        }

        if woke_waiters {
            let wakers: Vec<Waker> = lock(&self.pending_wakers).drain(..).collect();
            for waker in wakers {
                waker.wake();
            }
        }

        // Close admission only when every admitted barrier has published and the
        // transitive mark queue is empty. Keep SATB enabled while tracing late work.
        if !self.close_mark_barriers(kind, cycle_id) {
            return;
        }

        if examined > 0 {
            let mut stats = lock(&self.stats);
            stats.references_examined = stats.references_examined.saturating_add(examined);
        }

        // Prepare recyclable pool rebuild if Full sweep.
        if kind == CollectionKind::Full {
            self.arena.clear_recyclable_pool();
        }

        let mut cycle = lock(&self.cycle);
        if cycle.stage == CycleStage::RefProcess {
            cycle.stage = CycleStage::Sweeping;
            self.cycle_cv.notify_all();
        }
    }

    fn execute_sweep_batch_parallel(
        &self,
        batch_blocks: Vec<*mut BlockHeader>,
        kind: CollectionKind,
        cycle_id: u32,
    ) {
        let mut local_empty = Vec::new();
        let mut swept_objects = 0usize;
        let mut swept_bytes = 0usize;
        let mut promoted_objects = 0usize;

        for blk in batch_blocks {
            // SAFETY: `blk` was snapshotted from active arena blocks and has not been freed.
            let hdr = unsafe { &*blk };
            if hdr.state.load(Ordering::Acquire) == BLOCK_STATE_ALLOCATING {
                continue;
            }
            let generation = hdr.generation.load(Ordering::Acquire);
            if kind == CollectionKind::Young && generation == GEN_OLD {
                continue;
            }

            // 1. Drop/finalize any dead `DropEntry` objects in this block (outside locks!).
            if hdr.has_drop_objects.load(Ordering::Acquire) {
                let dead = Self::extract_dead_drop_entries(hdr);
                for entry in dead {
                    self.destroy_dead_header(entry.header);
                }
            }

            // 2. O(1) exact accounting diff between pre-sweep allocation and marked survivors!
            let prev_objs = hdr.object_count.load(Ordering::Relaxed) as usize;
            let prev_bytes = hdr.charged_bytes.load(Ordering::Relaxed);
            let live_objs = hdr.cycle_live_objects.load(Ordering::Relaxed) as usize;
            let live_bytes = hdr.cycle_live_bytes.load(Ordering::Relaxed);

            let dead_objs = prev_objs.saturating_sub(live_objs);
            let dead_bytes = prev_bytes.saturating_sub(live_bytes);
            swept_objects = swept_objects.saturating_add(dead_objs);
            swept_bytes = swept_bytes.saturating_add(dead_bytes);

            hdr.object_count.store(
                u32::try_from(live_objs).unwrap_or(u32::MAX),
                Ordering::Relaxed,
            );
            hdr.charged_bytes.store(live_bytes, Ordering::Relaxed);
            hdr.sweep_cycle_id.store(0, Ordering::Release);

            if live_objs == 0 {
                local_empty.push(blk);
            } else {
                // Only promote young blocks to GEN_OLD when they are dense (>= 50% live lines)
                // OR 100% survived (`dead_objs == 0`, e.g. boot/static blocks). Sparse young
                // blocks with dead objects keep recycling their empty lines in GEN_YOUNG instead
                // of bloating OLD and forcing Full GCs!
                let live_lines = hdr.count_live_lines();
                let mut current_gen = generation;
                let mut promoted = false;
                if generation == GEN_YOUNG {
                    let next_age = hdr.age.fetch_add(1, Ordering::Relaxed).saturating_add(1);
                    let eligible_to_promote = dead_objs == 0 || live_lines >= 128;
                    if usize::from(next_age) >= self.config.promotion_age && eligible_to_promote {
                        current_gen = GEN_OLD;
                        promoted = true;
                        promoted_objects = promoted_objects.saturating_add(live_objs);
                    } else if !eligible_to_promote {
                        hdr.age.store(0, Ordering::Relaxed);
                    }
                }
                if promoted || dead_objs > 0 {
                    self.sweep_and_optionally_promote_block_objects(blk, promoted);
                }
                if promoted {
                    hdr.generation.store(GEN_OLD, Ordering::Release);
                }
                hdr.publish_swept_lines();
                if current_gen == GEN_YOUNG && live_lines <= RECYCLE_LINE_LIMIT {
                    self.arena.push_recyclable_block(blk);
                } else {
                    hdr.state.store(BLOCK_STATE_FULL, Ordering::Release);
                }
            }
        }

        // Apply batch sweep stats immediately.
        if swept_objects > 0 {
            let _ = self
                .live_objects
                .try_update(Ordering::AcqRel, Ordering::Relaxed, |cur| {
                    Some(cur.saturating_sub(swept_objects))
                });
        }
        if swept_bytes > 0 {
            self.release_managed_bytes(swept_bytes);
        }

        if swept_objects > 0 || swept_bytes > 0 || promoted_objects > 0 {
            let mut stats = lock(&self.stats);
            stats.objects_swept = stats.objects_swept.saturating_add(swept_objects);
            stats.bytes_freed = stats.bytes_freed.saturating_add(swept_bytes);
            stats.managed_bytes_freed = stats.managed_bytes_freed.saturating_add(swept_bytes);
            stats.objects_promoted = stats.objects_promoted.saturating_add(promoted_objects);
        }

        let should_finish = {
            let mut cycle = lock(&self.cycle);
            cycle.empty_blocks.extend(local_empty);
            cycle.cycle_freed_bytes = cycle.cycle_freed_bytes.saturating_add(swept_bytes);
            cycle.active_sweepers = cycle.active_sweepers.saturating_sub(1);
            if cycle.stage == CycleStage::Sweeping
                && cycle.sweep_cursor >= cycle.sweep_blocks.len()
                && cycle.active_sweepers == 0
            {
                cycle.stage = CycleStage::Finishing;
                true
            } else {
                false
            }
        };

        if should_finish {
            self.finish_sweep_and_close_cycle(kind, cycle_id);
        }
    }

    fn extract_dead_drop_entries(blk: &BlockHeader) -> Vec<DropEntry> {
        let ptr = blk.drop_list.load(Ordering::Acquire);
        if ptr.is_null() {
            return Vec::new();
        }
        // SAFETY: `ptr` lives until arena teardown.
        let list = unsafe { &*ptr };
        let mut entries = lock(&list.entries);
        let mut dead = Vec::new();
        let mut idx = 0;
        while idx < entries.len() {
            let Some(&entry) = entries.get(idx) else {
                break;
            };
            let offset = (entry.header as usize) & BLOCK_MASK;
            if blk.is_granule_marked(offset) {
                idx += 1;
            } else {
                let removed = entries.swap_remove(idx);
                blk.clear_object_start(offset);
                dead.push(removed);
            }
        }
        if entries.is_empty() {
            blk.has_drop_objects.store(false, Ordering::Release);
        }
        dead
    }

    /// O(1) word-wise bitmap sweep: clears all dead bits in `obj_start_bitmap` in 64 plain stores
    /// (`starts & marks`, zero per-object atomic RMWs!), optionally promoting marked survivors.
    fn sweep_and_optionally_promote_block_objects(&self, blk: *mut BlockHeader, promote: bool) {
        // SAFETY: `blk` is a valid Immix block exclusively owned by sweep.
        let hdr = unsafe { &*blk };
        let base = blk.cast::<u8>();
        for (word_idx, (start_word, mark_word)) in hdr
            .obj_start_bitmap
            .iter()
            .zip(hdr.mark_bitmap.iter())
            .enumerate()
        {
            let starts = start_word.load(Ordering::Acquire);
            if starts == 0 {
                continue;
            }
            let marks = mark_word.load(Ordering::Acquire);
            let live = starts & marks;
            if live != starts {
                start_word.store(live, Ordering::Release);
            }
            if promote {
                let mut mask = live;
                while mask != 0 {
                    let bit = mask.trailing_zeros() as usize;
                    mask &= mask - 1;
                    let offset = (word_idx * 64 + bit) << crate::header::GRANULE_SHIFT;
                    if (BLOCK_HEADER_SIZE..BLOCK_SIZE).contains(&offset) {
                        // SAFETY: `offset` came from `obj_start_bitmap` inside `blk`.
                        unsafe {
                            let obj_hdr = base.add(offset).cast::<ObjectHeader>();
                            (&*obj_hdr).set_old();
                            self.arena.mark_card_for_addr(obj_hdr, 0);
                        }
                    }
                }
            }
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "sweep finalization across Immix, LOS, and stats"
    )]
    fn finish_sweep_and_close_cycle(&self, kind: CollectionKind, cur_cycle: u32) {
        // 1. Reclaim empty Immix blocks back to arena in O(1).
        let empty = {
            let mut cycle = lock(&self.cycle);
            std::mem::take(&mut cycle.empty_blocks)
        };
        let decommit = kind == CollectionKind::Full && empty.len() > 32;
        self.arena.reclaim_empty_blocks(&empty, decommit);

        // 2. Single-pass O(N) Arena LOS sweep (Native Unix), honoring G1-TAMS (`born_cycle_id < cur_cycle`).
        #[cfg(all(unix, target_pointer_width = "64", not(miri)))]
        let (mut los_swept_objs, mut los_swept_bytes, mut los_promoted) = {
            let (swept_o, swept_b, prom, deferred) = self.arena.sweep_arena_los_spans(
                kind == CollectionKind::Full,
                cur_cycle,
                self.config.promotion_age,
                &self.types,
            );
            if !deferred.is_empty() {
                for &(_, obj_hdr) in &deferred {
                    self.destroy_dead_header(obj_hdr);
                }
                self.arena
                    .reclaim_deferred_los_spans(&deferred, kind == CollectionKind::Full);
            }
            (swept_o, swept_b, prom)
        };
        #[cfg(not(all(unix, target_pointer_width = "64", not(miri))))]
        let (mut los_swept_objs, mut los_swept_bytes, mut los_promoted) = (0usize, 0usize, 0usize);

        // 3. Sweep External LOS entries, honoring G1-TAMS (`born_cycle_id < cur_cycle`).
        let dead_external = {
            let mut los = lock(&self.arena.external_los);
            let mut dead = Vec::new();
            let mut idx = 0;
            while idx < los.len() {
                let Some(entry) = los.get_mut(idx) else {
                    break;
                };
                if entry.born_cycle_id >= cur_cycle
                    || (kind == CollectionKind::Young && entry.generation == GEN_OLD)
                {
                    idx += 1;
                    continue;
                }
                let marked = entry.marked_cycle_id.load(Ordering::Acquire) == cur_cycle;
                if marked {
                    if entry.generation == GEN_YOUNG {
                        entry.age = entry.age.saturating_add(1);
                        if usize::from(entry.age) >= self.config.promotion_age {
                            // SAFETY: `entry.header` is live.
                            unsafe {
                                (&*entry.header).set_old();
                            }
                            entry.dirty_card.store(true, Ordering::Release);
                            entry.generation = GEN_OLD;
                            los_promoted += 1;
                        }
                    }
                    idx += 1;
                } else {
                    let removed = los.swap_remove(idx);
                    los_swept_objs += 1;
                    los_swept_bytes = los_swept_bytes.saturating_add(removed.charged_bytes);
                    dead.push(removed);
                }
            }
            dead
        };
        for entry in dead_external {
            self.destroy_dead_header(entry.header);
            // SAFETY: value dropped above; no live references remain.
            unsafe {
                Arena::dealloc_external_los(&entry);
            }
        }

        if los_swept_objs > 0 {
            let _ = self
                .live_objects
                .try_update(Ordering::AcqRel, Ordering::Relaxed, |cur| {
                    Some(cur.saturating_sub(los_swept_objs))
                });
        }
        if los_swept_bytes > 0 {
            self.release_managed_bytes(los_swept_bytes);
        }

        // 4. Refresh `target_old` on active weak slots so minor collections skip promoted targets!
        {
            let _ref_guard = lock(&self.reference_lock);
            let slots = lock(&self.weak_slots);
            for weak in slots.iter() {
                if let Some(slot) = weak.upgrade()
                    && !slot.cleared.load(Ordering::Acquire)
                    && !slot.target_old.load(Ordering::Acquire)
                {
                    let target = slot.target.load(Ordering::Acquire);
                    if !target.is_null() {
                        // SAFETY: non-cleared weak slot points to a live header.
                        if unsafe { (&*target).is_old() } {
                            slot.target_old.store(true, Ordering::Release);
                        }
                    }
                }
            }
        }

        // 5. Close cycle and update statistics & adaptive pacing.
        self.diagnostics
            .pending_barrier_records
            .store(0, Ordering::Relaxed);
        self.tams_cycle_id.store(0, Ordering::Release);
        let post_live = self.managed_bytes.load(Ordering::Relaxed);
        let post_committed_bytes = self.arena.committed_blocks().saturating_mul(BLOCK_SIZE);
        let limit = self.config.max_heap_bytes;
        let duration = {
            let mut cycle = lock(&self.cycle);
            cycle.stage = CycleStage::Idle;
            self.cycle_active.store(false, Ordering::Release);
            cycle.total_generation += 1;
            match kind {
                CollectionKind::Full => {
                    cycle.full_generation += 1;
                    cycle.young_since_full = 0;
                }
                CollectionKind::Young => {
                    cycle.young_since_full += 1;
                    if (self.config.full_collection_interval > 0
                        && cycle.young_since_full >= self.config.full_collection_interval)
                        || (self.config.allocation_threshold != usize::MAX
                            && limit != usize::MAX
                            && (post_live > (limit * 55) / 100
                                || (limit >= BLOCK_SIZE * 4
                                    && post_committed_bytes >= (limit * 70) / 100)))
                    {
                        cycle.pending_full = true;
                    }
                }
            }
            let started_at = cycle.started_at;
            let used_before = cycle.used_before;
            let committed_before = cycle.committed_before;
            let elapsed = started_at.map(|s| s.elapsed());
            self.cycle_cv.notify_all();
            (started_at, used_before, committed_before, elapsed)
        };
        let (cycle_started_at, used_before, committed_before, duration) = duration;
        let ended_at = crate::diagnostics::now();

        #[cfg(all(
            feature = "pause-recorder",
            target_os = "linux",
            target_has_atomic = "64"
        ))]
        if let Some(recorder) = &self.pause_recorder {
            recorder.collection_completed();
        }
        let used_after = self.managed_bytes.load(Ordering::Relaxed);
        let committed_after = self.committed_heap_bytes();
        let mut stats = lock(&self.stats);
        stats.collections_completed = stats.collections_completed.saturating_add(1);
        match kind {
            CollectionKind::Young => {
                stats.young_collections = stats.young_collections.saturating_add(1);
            }
            CollectionKind::Full => {
                stats.full_collections = stats.full_collections.saturating_add(1);
                if ended_at.is_some() {
                    stats.last_full_collection_end = ended_at;
                }
            }
        }
        stats.objects_swept = stats.objects_swept.saturating_add(los_swept_objs);
        stats.bytes_freed = stats.bytes_freed.saturating_add(los_swept_bytes);
        stats.managed_bytes_freed = stats.managed_bytes_freed.saturating_add(los_swept_bytes);
        stats.objects_promoted = stats.objects_promoted.saturating_add(los_promoted);
        stats.live_objects = self.live_objects.load(Ordering::Relaxed);
        stats.bytes_managed = used_after;
        stats.bytes_live = used_after;
        let gc_id = stats.collections_completed as u64;
        stats.last_gc_info = Some(crate::config::GcRecord {
            id: gc_id,
            is_full: kind == CollectionKind::Full,
            started_at: cycle_started_at,
            ended_at,
            used_before,
            committed_before,
            used_after,
            committed_after,
            max_bytes: self.config.max_heap_bytes,
        });
        if let Some(d) = duration {
            stats.last_collection_duration = Some(d);
            stats.total_collection_time = stats.total_collection_time.saturating_add(d);
            let us = u64::try_from(d.as_micros()).unwrap_or(u64::MAX);
            stats.concurrent_time_us = stats.concurrent_time_us.saturating_add(us);
        }
        drop(stats);
        {
            let mut pacing = lock(&self.pacing);
            pacing.samples = pacing.samples.saturating_add(1);
            if let Some(d) = duration {
                let ns = u64::try_from(d.as_nanos()).unwrap_or(u64::MAX);
                if ns > 0 {
                    pacing.reclaim_latency_ns = ns;
                }
            }
        }
    }

    /// Runs finalizer, drops Rust payload, and removes any cold `handle_index` entry for a dead header.
    fn destroy_dead_header(&self, header: *mut ObjectHeader) {
        if header.is_null() {
            return;
        }
        // SAFETY: `header` is unreachable and exclusively owned by sweep.
        let hdr = unsafe { &*header };
        if hdr.has_handle_registration()
            && let Some(raw_id) = hdr.existing_id()
        {
            let id = ObjectId::from_i64(raw_id.cast_signed());
            self.handle_index
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&id);
        }
        if !hdr.has_drop() || !hdr.is_rust_gc() {
            return;
        }
        let Some(desc) = rust_type_descriptor(hdr.type_id) else {
            return;
        };
        let payload = ObjectHeader::payload_ptr(header);
        if let Some(finalize_fn) = desc.finalize_fn {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // SAFETY: `payload` is a live initialized `T` whose finalizer hasn't run.
                unsafe {
                    finalize_fn(payload.cast());
                }
            }));
        }
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: `payload` is initialized and being dropped exactly once during sweep.
            unsafe {
                (desc.drop_fn)(payload);
            }
        }));
    }

    // -----------------------------------------------------------------------
    // Marking & Tracing Core
    // -----------------------------------------------------------------------

    #[inline]
    pub(crate) fn enqueue_mark_root(&self, header: *mut ObjectHeader) {
        if header.is_null() {
            return;
        }
        let kind = if self.active_kind.load(Ordering::Acquire) != 0 {
            CollectionKind::Full
        } else {
            CollectionKind::Young
        };
        let cycle_id = self.active_cycle_id.load(Ordering::Acquire);
        if cycle_id == 0 {
            return;
        }
        self.mark_header(header, kind, cycle_id);
    }

    #[inline]
    pub(crate) fn mark_header_if_same_heap(
        &self,
        header: *mut ObjectHeader,
        owner_collector: &*const Self,
    ) {
        // Tracing the final queued work must still follow children after reference
        // processing closes SATB. The flag gates mutator barriers, not traversal
        // of the collector's already admitted mark work.
        if header.is_null() {
            return;
        }
        if !owner_collector.is_null() && !std::ptr::eq(*owner_collector, self) {
            return;
        }
        self.enqueue_mark_root(header);
    }

    fn mark_header(&self, header: *mut ObjectHeader, kind: CollectionKind, cycle_id: u32) {
        let mut local_stack = Vec::new();
        let mut local_marked = 0usize;
        self.mark_header_into(header, kind, cycle_id, &mut local_stack, &mut local_marked);
        if local_marked > 0 {
            self.objects_marked_total
                .fetch_add(local_marked, Ordering::Relaxed);
        }
        if !local_stack.is_empty() {
            lock(&self.mark_queue).extend(local_stack.into_iter().map(MarkWork::plain));
        }
    }

    /// Marks a single header for `cycle_id`, returning `true` iff it was newly marked and may
    /// contain outgoing references that must be traced.
    #[inline]
    fn mark_header_one(
        &self,
        header: *mut ObjectHeader,
        kind: CollectionKind,
        cycle_id: u32,
        local_marked: &mut usize,
    ) -> bool {
        if header.is_null() {
            return false;
        }
        // SAFETY: `header` is a reachable managed object pointer.
        let hdr = unsafe { &*header };
        if kind == CollectionKind::Young {
            if hdr.is_old() {
                return false;
            }
            let _ = CARD_SCAN_SAW_YOUNG.try_with(|saw| saw.set(true));
        }

        let is_los = hdr.is_los();
        let immix_blk_and_off: Option<(*mut BlockHeader, usize)> = if !is_los {
            // SAFETY: non-LOS object sits in a 64 KiB-aligned Immix block.
            let blk = unsafe { BlockHeader::from_interior_ptr(header.cast::<u8>()) };
            // SAFETY: `blk` is valid while `header` is reachable.
            let blk_ref = unsafe { &*blk };
            // G1-TAMS: blocks acquired strictly after RootScan completed for `cycle_id` are
            // implicitly live (black) and cannot hold the sole reference to an unmarked object.
            if blk_ref.tams_cycle_id.load(Ordering::Acquire) >= cycle_id {
                return false;
            }
            let offset = (header as usize) & BLOCK_MASK;
            if !blk_ref.try_mark_granule(offset) {
                return false;
            }
            Some((blk, offset))
        } else if hdr.is_external_los() {
            if !self.arena.try_mark_external_los(header, cycle_id) {
                return false;
            }
            None
        } else {
            // Arena LOS span head block.
            // SAFETY: Arena LOS header lives at `BLOCK_HEADER_SIZE` inside its head block.
            let blk = unsafe { BlockHeader::from_interior_ptr(header.cast::<u8>()) };
            // SAFETY: `blk` is the valid head block of this LOS span.
            let blk_ref = unsafe { &*blk };
            // G1-TAMS: LOS objects born after RootScan completed for `cycle_id` are implicitly
            // live (black) and need neither marking nor tracing.
            if blk_ref.tams_cycle_id.load(Ordering::Acquire) >= cycle_id {
                return false;
            }
            if blk_ref.los_marked_cycle_id.swap(cycle_id, Ordering::AcqRel) == cycle_id {
                return false;
            }
            None
        };

        *local_marked += 1;

        // Compute object size & charged bytes + whether it may have outgoing edges (100% lock-free!).
        let (total_size, charged_bytes, may_have_refs) = if hdr.is_rust_gc() {
            if let Some(desc) = rust_type_descriptor(hdr.type_id) {
                let charged = if hdr.aux != 0 || desc.payload_size == 0 {
                    hdr.aux as usize
                } else {
                    desc.payload_size
                };
                (desc.total_size, charged, desc.may_contain_refs)
            } else {
                (HEADER_SIZE, HEADER_SIZE, false)
            }
        } else if let Some(desc) = self.types.get(hdr.type_id) {
            let sz = desc.total_alloc_size(hdr.aux);
            let refs = match desc.kind {
                FlatObjectKind::Instance => !desc.ref_offsets.is_empty(),
                FlatObjectKind::ReferenceArray => hdr.aux > 0,
                FlatObjectKind::PrimitiveArray { .. } => false,
            };
            (sz, sz, refs)
        } else {
            (HEADER_SIZE, HEADER_SIZE, false)
        };

        // Update Immix block line marks, `obj_start_bitmap`, and exact cycle live tallies ONLY
        // for blocks participating in `cycle_id`'s sweep (not currently-ALLOCATING blocks!).
        if let Some((blk, offset)) = immix_blk_and_off {
            // SAFETY: `blk` is valid while `header` is reachable.
            let blk_ref = unsafe { &*blk };
            if blk_ref.sweep_cycle_id.load(Ordering::Acquire) == cycle_id {
                blk_ref.mark_lines(offset, total_size);
                blk_ref.set_object_start(offset);
                blk_ref.record_marked_object(charged_bytes);
            }
        }

        may_have_refs
    }

    #[inline]
    fn mark_header_into(
        &self,
        header: *mut ObjectHeader,
        kind: CollectionKind,
        cycle_id: u32,
        local_stack: &mut Vec<*mut ObjectHeader>,
        local_marked: &mut usize,
    ) {
        if self.mark_header_one(header, kind, cycle_id, local_marked) {
            local_stack.push(header);
        }
    }

    fn trace_object_for_cycle(
        &self,
        header: *mut ObjectHeader,
        kind: CollectionKind,
        cycle_id: u32,
    ) {
        let mut local_stack = Vec::new();
        let mut local_marked = 0;
        self.trace_object_for_cycle_into(
            header,
            kind,
            cycle_id,
            &mut local_stack,
            &mut local_marked,
        );
        if local_marked > 0 {
            self.objects_marked_total
                .fetch_add(local_marked, Ordering::Relaxed);
        }
        if !local_stack.is_empty() {
            lock(&self.mark_queue).extend(local_stack.into_iter().map(MarkWork::plain));
        }
    }

    #[inline]
    fn trace_object_for_cycle_into(
        &self,
        header: *mut ObjectHeader,
        kind: CollectionKind,
        cycle_id: u32,
        local_stack: &mut Vec<*mut ObjectHeader>,
        local_marked: &mut usize,
    ) {
        if header.is_null() {
            return;
        }
        // SAFETY: `header` is live during marking.
        let hdr = unsafe { &*header };
        if hdr.is_rust_gc() {
            if let Some(desc) = rust_type_descriptor(hdr.type_id)
                && desc.may_contain_refs
            {
                let payload = ObjectHeader::payload_ptr(header);
                // SAFETY: `payload` is a live initialized `T`.
                unsafe {
                    (desc.trace_fn)(payload, self);
                }
            }
            return;
        }

        // Lock-free, zero-allocation flat JVM instance/array tracing (zero enum dispatch!).
        let Some(desc) = self.types.get(hdr.type_id) else {
            return;
        };
        match desc.kind {
            FlatObjectKind::Instance => {
                let skip_referent = desc.reference_kind.is_some();
                let base = header.cast::<u8>();
                for &off in &desc.ref_offsets {
                    if skip_referent && off == desc.referent_offset {
                        continue;
                    }
                    // SAFETY: `off` is a validated reference field offset inside this instance.
                    let slot =
                        unsafe { &*base.add(off as usize).cast::<AtomicPtr<ObjectHeader>>() };
                    let child = slot.load(Ordering::Acquire);
                    if !child.is_null() {
                        self.mark_header_into(child, kind, cycle_id, local_stack, local_marked);
                    }
                }
            }
            FlatObjectKind::ReferenceArray => {
                let len = hdr.aux as usize;
                let base = ObjectHeader::payload_ptr(header).cast::<AtomicPtr<ObjectHeader>>();
                let mut idx = 0usize;
                while idx + 4 <= len {
                    // SAFETY: `idx + 4 <= len` within the inline reference array.
                    let (c0, c1, c2, c3) = unsafe {
                        (
                            (&*base.add(idx)).load(Ordering::Relaxed),
                            (&*base.add(idx + 1)).load(Ordering::Relaxed),
                            (&*base.add(idx + 2)).load(Ordering::Relaxed),
                            (&*base.add(idx + 3)).load(Ordering::Relaxed),
                        )
                    };
                    if ((c0 as usize) | (c1 as usize) | (c2 as usize) | (c3 as usize)) != 0 {
                        std::sync::atomic::fence(Ordering::Acquire);
                        for child in [c0, c1, c2, c3] {
                            if !child.is_null() {
                                self.mark_header_into(
                                    child,
                                    kind,
                                    cycle_id,
                                    local_stack,
                                    local_marked,
                                );
                            }
                        }
                    }
                    idx += 4;
                }
                while idx < len {
                    // SAFETY: `idx < len` within the inline reference array.
                    let child = unsafe { (&*base.add(idx)).load(Ordering::Acquire) };
                    if !child.is_null() {
                        self.mark_header_into(child, kind, cycle_id, local_stack, local_marked);
                    }
                    idx += 1;
                }
            }
            FlatObjectKind::PrimitiveArray { .. } => {}
        }
    }

    // -----------------------------------------------------------------------
    // Barriers, Roots, Weak Registry, and Handles
    // -----------------------------------------------------------------------

    fn begin_mark_barrier(&self) -> Option<MarkBarrier<'_>> {
        if self.satb_active.load(Ordering::Acquire) == 0 {
            return None;
        }
        self.active_mark_barriers
            .try_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                if state & MARK_BARRIERS_OPEN == 0 {
                    None
                } else {
                    state.checked_add(1)
                }
            })
            .ok()
            .map(|_| MarkBarrier(&self.active_mark_barriers))
    }

    fn close_mark_barriers(&self, kind: CollectionKind, cycle_id: u32) -> bool {
        loop {
            if !self.drain_mark_queue(kind, cycle_id, true) {
                return false;
            }
            let queue = lock(&self.mark_queue);
            // Closing the same atomic word used for admission prevents a new
            // barrier from entering between the zero-count check and closure.
            if queue.is_empty()
                && self
                    .active_mark_barriers
                    .compare_exchange(MARK_BARRIERS_OPEN, 0, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            {
                self.satb_active.store(0, Ordering::Release);
                return true;
            }
            drop(queue);
            #[cfg(not(target_family = "wasm"))]
            thread::yield_now();
        }
    }

    #[inline]
    pub(crate) fn satb_record_if_active(&self, header: *mut ObjectHeader) {
        if !header.is_null()
            && let Some(_barrier) = self.begin_mark_barrier()
        {
            self.satb_record_slow(header);
        }
    }

    #[cold]
    fn satb_record_slow(&self, header: *mut ObjectHeader) {
        let cycle_id = self.active_cycle_id.load(Ordering::Acquire);
        if cycle_id == 0 {
            return;
        }
        let is_full = self.active_kind.load(Ordering::Acquire) != 0;
        // Fast lock-free G1-TAMS & already-marked pre-filter: skips 99%+ of overwritten
        // newborn Immix/LOS objects and old-gen objects during Young GC without touching
        // `satb_buf` or `mark_queue`!
        // SAFETY: `header` is non-null and currently referenced from the overwritten slot.
        let hdr = unsafe { &*header };
        if !is_full && hdr.is_old() {
            return;
        }
        if !hdr.is_los() {
            // SAFETY: non-LOS object lives in a 64 KiB-aligned Immix block.
            let blk = unsafe { BlockHeader::from_interior_ptr(header.cast::<u8>()) };
            // SAFETY: `blk` is valid while `header` is live.
            let blk_ref = unsafe { &*blk };
            if blk_ref.tams_cycle_id.load(Ordering::Acquire) >= cycle_id
                || blk_ref.is_granule_marked((header as usize) & BLOCK_MASK)
            {
                return;
            }
        } else if !hdr.is_external_los() {
            // SAFETY: Arena LOS header lives inside its 64 KiB-aligned head block.
            let blk = unsafe { BlockHeader::from_interior_ptr(header.cast::<u8>()) };
            // SAFETY: `blk` is valid while `header` is live.
            let blk_ref = unsafe { &*blk };
            if blk_ref.tams_cycle_id.load(Ordering::Acquire) >= cycle_id
                || blk_ref.los_marked_cycle_id.load(Ordering::Acquire) == cycle_id
            {
                return;
            }
        }

        // Do NOT call `slot.acknowledge_self()` here: `satb_record_slow` runs from `Drop`
        // (e.g. `GcObject::drop`) and heap write barriers, which may execute while the mutator
        // holds VM locks (such as `Thread::stack.write()` during `run_sync_interpreter`). Invoking
        // `frame_root_scanner` from inside a write barrier or destructor would self-deadlock on
        // non-reentrant VM locks. Handshakes are serviced at explicit safepoint polls and TLAB
        // slow paths outside VM locks.
        //
        // Mark & enqueue directly rather than buffering in `slot.satb_buffer`:
        // `mark_header` is lock-free when already marked (or old during Young), and direct
        // publication guarantees SATB records emitted after `execute_remark`'s handshake
        // (including from detached mutator threads) can never be stranded undrained across Sweep.
        self.enqueue_mark_root(header);
    }

    /// Resurrection/SATB shade barrier called on `GcWeak::upgrade` and handle recovery.
    #[inline]
    pub(crate) fn shade_for_resurrection(&self, header: *mut ObjectHeader) {
        self.satb_record_if_active(header);
    }

    /// Marks `owner`'s generational card dirty without pushing redundant owner trace work.
    pub(crate) fn mark_owner_card_dirty(&self, owner: *mut ObjectHeader) {
        if owner.is_null() {
            return;
        }
        // SAFETY: `owner` is a live managed object header.
        unsafe {
            self.arena.mark_card_for_addr(owner, 0);
        }
    }

    /// Called by `cell::RwLock` write-guard unlock to dirty the generational card and,
    /// when changed edges were not individually rooted for SATB demotion, re-gray the owner.
    pub(crate) fn record_owner_mutation_with_barrier(
        &self,
        owner: *mut ObjectHeader,
        record_owner_barrier: bool,
    ) {
        if owner.is_null() {
            return;
        }
        // SAFETY: `owner` is a live managed object header.
        unsafe {
            self.arena.mark_card_for_addr(owner, 0);
        }
        if record_owner_barrier && let Some(_barrier) = self.begin_mark_barrier() {
            self.diagnostics
                .pending_barrier_records
                .fetch_add(1, Ordering::Relaxed);
            if self.config.diagnostics {
                self.diagnostics
                    .barrier_record
                    .record(crate::diagnostics::now());
            }
            // Re-push mutated parent to mark queue so any unrooted child edge is traced.
            lock(&self.mark_queue).push(MarkWork::plain(owner));
        }
    }

    #[inline]
    pub(crate) fn insert_global_root(&self, header: *mut ObjectHeader) -> GlobalRootSlot {
        self.global_roots.insert(header)
    }

    #[inline]
    pub(crate) fn remove_global_root_with_satb(
        &self,
        slot: GlobalRootSlot,
        header: *mut ObjectHeader,
    ) {
        self.satb_record_if_active(header);
        let _ = self.global_roots.remove(slot);
    }

    pub(crate) fn register_weak_slot(&self, slot: &Arc<WeakSlot>) {
        lock(&self.weak_slots).push(Arc::downgrade(slot));
    }

    pub(crate) fn reference_processing_lock(&self) -> MutexGuard<'_, ()> {
        lock(&self.reference_lock)
    }

    pub(crate) fn register_handle(&self, id: ObjectId, header: *mut ObjectHeader) {
        if header.is_null() {
            return;
        }
        // SAFETY: `header` is live while `as_handle_i64` is called on a `Gc<T>`.
        let hdr = unsafe { &*header };
        if !hdr.has_handle_registration() {
            self.handle_index
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(id, HandlePtr(header));
            // Only register a drop entry for non-LOS POD objects (`!has_drop()`), and only once;
            // objects with `HAS_DROP_BIT` already have a `DropEntry` from allocation!
            if hdr.try_set_handle_registered() && !hdr.is_los() && !hdr.has_drop() {
                // SAFETY: non-LOS object resides inside a 64 KiB Immix block.
                let blk = unsafe { BlockHeader::from_interior_ptr(header.cast::<u8>()) };
                // SAFETY: `blk` is live.
                unsafe {
                    (&*blk).register_drop_entry(DropEntry {
                        header,
                        charged_bytes: 0,
                    });
                }
            }
        }
    }

    pub(crate) fn lookup_handle(&self, id: ObjectId) -> Option<*mut ObjectHeader> {
        self.handle_index
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&id)
            .map(|h| h.0)
    }

    /// Verifies safely (without dereferencing reclaimed memory) that `header` is a currently
    /// live allocation inside this collector matching `expected_id`.
    #[must_use]
    pub(crate) fn is_live_header_with_id(
        &self,
        header: *mut ObjectHeader,
        expected_id: ObjectId,
    ) -> bool {
        if !self.arena.is_active_header(header) {
            return false;
        }
        // SAFETY: `is_active_header` verified `header` belongs to an active block or LOS span.
        let existing = unsafe { (&*header).existing_id() };
        let expected = expected_id.to_i64().cast_unsigned();
        existing.is_none_or(|id| id == expected)
    }

    /// Registers `root` as a manual global root and returns its removal token ID.
    ///
    /// # Panics
    /// Panics if `root` belongs to a different collector or points to an expired/reclaimed edge.
    pub fn add_root<T: Trace>(&self, root: &Gc<T>) -> usize {
        assert!(
            root.belongs_to(self),
            "cannot register root from a foreign collector"
        );
        assert!(
            self.is_live_header_with_id(root.header_ptr(), root.identity()),
            "cannot register an expired heap edge as a root"
        );
        self.insert_global_root(root.header_ptr()).as_usize()
    }

    /// Wraps `root` in a new [`GcRootGuard<T>`].
    ///
    /// # Panics
    /// Panics if `root` belongs to a different collector or points to an expired/reclaimed edge.
    pub fn create_root_guard<T: Trace>(self: &Arc<Self>, root: Gc<T>) -> GcRootGuard<T> {
        assert!(
            root.belongs_to(self),
            "cannot create root guard for a handle from a foreign collector"
        );
        assert!(
            self.is_live_header_with_id(root.header_ptr(), root.identity()),
            "cannot create root guard for an expired heap edge"
        );
        let slot = self.insert_global_root(root.header_ptr());
        GcRootGuard::new(self.clone(), slot, root)
    }

    /// Removes a manual global root previously registered via [`Self::add_root`].
    pub fn remove_root_by_id(&self, id: usize) {
        if let Some(header) = self.global_roots.remove(GlobalRootSlot::from_usize(id)) {
            self.satb_record_if_active(header);
        }
    }

    /// Removes one global root matching `root`'s payload address.
    ///
    /// # Safety
    /// `root` must point to a managed `Gc<T>` payload allocated in this collector.
    pub unsafe fn remove_root<T: Trace>(&self, root: &T) {
        let payload_addr = std::ptr::from_ref(root) as usize;
        if let Some(header) = self.arena.header_from_payload_addr(payload_addr) {
            self.satb_record_if_active(header);
            let _ = self.global_roots.remove_by_header(header);
        }
    }

    /// Returns true if a young collection cycle is currently in progress.
    #[must_use]
    pub fn is_young_collection(&self) -> bool {
        self.satb_active.load(Ordering::Acquire) != 0
            && self.active_kind.load(Ordering::Acquire) == 0
    }

    /// Returns true if the managed payload at `address` is currently in the young generation.
    #[must_use]
    pub fn is_young_allocation(&self, address: usize) -> bool {
        self.arena
            .header_from_payload_addr(address)
            .is_some_and(|hdr| {
                // SAFETY: `header_from_payload_addr` validated `hdr` against active arena storage.
                unsafe { !(&*hdr).is_old() }
            })
    }

    /// Marks `owner`'s generational card dirty (remembered set).
    #[inline]
    pub fn remember<T>(&self, owner: &Gc<T>) {
        // SAFETY: `owner` holds a live managed `ObjectHeader`.
        unsafe {
            self.arena.mark_card_for_addr(owner.header_ptr(), 0);
        }
    }

    /// Write barrier for Rust `Gc<T>` facade mutations.
    #[inline]
    pub fn write_barrier<T: Trace>(&self, target: &Gc<T>) {
        self.record_owner_mutation_with_barrier(target.header_ptr(), true);
    }

    /// Cold SATB pre-write barrier helper for JIT-compiled reference stores.
    #[cold]
    #[inline(never)]
    pub fn record_satb_old_ref(&self, old_ref: *mut ObjectHeader) {
        if !old_ref.is_null() {
            self.satb_record_if_active(old_ref);
        }
    }

    /// Cold card-table write-barrier fallback for JIT-compiled reference stores targeting
    /// non-contiguous slab blocks (Windows/Miri) or External LOS objects.
    ///
    /// # Safety
    /// If non-null, `owner` must point to a live managed [`ObjectHeader`] belonging to this collector.
    #[cold]
    #[inline(never)]
    pub unsafe fn mark_slot_card_dirty(&self, owner: *mut ObjectHeader, slot_addr: usize) {
        if !owner.is_null() {
            // SAFETY: caller guarantees `owner` is a live managed object header in this collector.
            unsafe {
                self.arena.mark_card_for_addr(owner, slot_addr);
            }
        }
    }

    /// Returns `(arena_base, arena_end)` for 2-instruction JIT card-table range checks
    /// (`(0, 0)` on non-contiguous slab targets).
    #[inline]
    #[must_use]
    pub const fn arena_address_range(&self) -> (usize, usize) {
        self.arena.address_range()
    }

    /// Returns the biased card-table base pointer for 2-instruction JIT card marks.
    #[inline]
    #[must_use]
    pub fn arena_card_table_bias(&self) -> *mut u8 {
        self.arena.card_table_bias()
    }

    /// Returns the pointer to the 1-byte global SATB active flag for JIT write barriers.
    #[inline]
    #[must_use]
    pub fn satb_active_flag_ptr(&self) -> *const AtomicU8 {
        self.satb_active_ptr()
    }

    /// Returns `true` if any flat slot in this collector currently holds a foreign-collector reference.
    #[inline]
    #[must_use]
    pub fn has_foreign_slots(&self) -> bool {
        self.has_foreign_slots.load(Ordering::Relaxed)
    }

    /// Retains a foreign-collector owner associated with `(owner, byte_offset)`.
    #[cold]
    pub fn set_foreign_slot(
        &self,
        owner: *mut ObjectHeader,
        byte_offset: usize,
        foreign_owner: Arc<dyn std::any::Any + Send + Sync>,
    ) {
        let mut guard = lock(&self.foreign_slots);
        guard.insert((owner as usize, byte_offset), foreign_owner);
        self.has_foreign_slots.store(true, Ordering::Release);
    }

    /// Releases any foreign-collector owner stored at `(owner, byte_offset)`.
    #[cold]
    pub fn clear_foreign_slot(&self, owner: *mut ObjectHeader, byte_offset: usize) {
        if !self.has_foreign_slots.load(Ordering::Acquire) {
            return;
        }
        let removed = {
            let mut guard = lock(&self.foreign_slots);
            let removed = guard.remove(&(owner as usize, byte_offset));
            if guard.is_empty() {
                self.has_foreign_slots.store(false, Ordering::Release);
            }
            removed
        };
        drop(removed);
    }

    /// Returns the foreign-collector owner stored at `(owner, byte_offset)`, if any.
    #[cold]
    #[must_use]
    pub fn get_foreign_slot(
        &self,
        owner: *mut ObjectHeader,
        byte_offset: usize,
    ) -> Option<Arc<dyn std::any::Any + Send + Sync>> {
        if !self.has_foreign_slots.load(Ordering::Acquire) {
            return None;
        }
        lock(&self.foreign_slots)
            .get(&(owner as usize, byte_offset))
            .cloned()
    }

    // -----------------------------------------------------------------------
    // Pending Reference Queue (Java ReferenceHandler Integration)
    // -----------------------------------------------------------------------

    /// Returns true if at least one cleared/finalizable reference owner is queued for transfer.
    #[must_use]
    pub fn has_pending_references(&self) -> bool {
        !lock(&self.pending_refs).is_empty()
    }

    /// Asynchronously waits until at least one pending reference owner is available.
    pub async fn wait_for_pending_references(&self) {
        struct PendingFuture<'a>(&'a GarbageCollector);
        impl Future for PendingFuture<'_> {
            type Output = ();
            fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
                if self.0.has_pending_references() {
                    return Poll::Ready(());
                }
                lock(&self.0.pending_wakers).push(cx.waker().clone());
                if self.0.has_pending_references() {
                    Poll::Ready(())
                } else {
                    Poll::Pending
                }
            }
        }
        PendingFuture(self).await;
    }

    /// Transfers the next pending flat `java.lang.ref.Reference` owner together with its
    /// owning [`GlobalRootSlot`].
    #[must_use]
    pub fn take_pending_flat_reference(&self) -> Option<(*mut ObjectHeader, GlobalRootSlot)> {
        let pending = lock(&self.pending_refs).pop_front()?;
        Some((pending.owner, pending.root_slot))
    }

    /// Transfers the next pending reference owner into an owning rooted [`Gc<T>`].
    ///
    /// # Errors
    /// Returns [`Error::InvalidPointer`] if the queued owner does not have Rust type `T`.
    pub fn take_pending_reference<T: Trace + 'static>(self: &Arc<Self>) -> Result<Option<Gc<T>>> {
        let Some(pending) = lock(&self.pending_refs).pop_front() else {
            return Ok(None);
        };
        // SAFETY: `pending.root_slot` keeps `pending.owner` alive until after we root it below.
        let type_id = unsafe { (&*pending.owner).type_id };
        if !rust_type_matches::<T>(type_id) {
            self.remove_global_root_with_satb(pending.root_slot, pending.owner);
            return Err(Error::InvalidPointer(
                "pending reference owner type mismatch".to_owned(),
            ));
        }
        let rooted = Gc::from_live_header_rooted(self, pending.owner);
        self.remove_global_root_with_satb(pending.root_slot, pending.owner);
        Ok(Some(rooted))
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

struct DetachFallback(Option<(Arc<MutatorSlot>, crate::handshake::AttachToken)>);

impl Drop for DetachFallback {
    fn drop(&mut self) {
        if let Some((slot, prev)) = &self.0 {
            slot.detach(*prev);
        }
    }
}

struct DetachSlot<'a>(&'a MutatorSlot, crate::handshake::AttachToken);

impl Drop for DetachSlot<'_> {
    fn drop(&mut self) {
        self.0.detach(self.1);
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
