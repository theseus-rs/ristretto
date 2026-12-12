//! Zero-STW asynchronous thread-local handshake and safepoint coordinator.
//!
//! Phase transitions (`Idle -> Mark`, `Mark -> Remark`, `Sweep -> Idle`) never stop
//! all mutator threads at once. Instead:
//! - Detached mutators (parked Tokio tasks, blocking I/O, monitor waits, idle contexts)
//!   are scanned directly by the collector without waking or waiting on them.
//! - Attached mutators observe `safepoint_flag != 0` at their next loop backedge,
//!   method entry, or TLAB refill, immediately scan their own stack/handle roots,
//!   flush their local SATB buffer, update their cached `alloc_mark_word`, and resume
//!   without waiting for any other thread.

use crate::collector::GarbageCollector;
use crate::diagnostics::Timing;
use crate::handles::{HandleStorage, ShadowFrame};
use crate::header::ObjectHeader;
use crate::histogram::{LatencyHistogram, LatencyHistogramSnapshot};
use crate::tlab::Tlab;
use portable_atomic::AtomicU64;
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

thread_local! {
    static CURRENT_ATTACHED_SLOT: Cell<*const MutatorSlot> = const { Cell::new(std::ptr::null()) };
}

/// Returns the [`MutatorSlot`] currently attached on this OS thread, if any.
/// Used by [`HandshakeCoordinator::execute_handshake`] so a thread can never deadlock
/// waiting on its own attached slot.
#[inline]
#[must_use]
pub(crate) fn current_attached_slot() -> Option<*const MutatorSlot> {
    CURRENT_ATTACHED_SLOT
        .try_with(|cell| {
            let ptr = cell.get();
            (!ptr.is_null()).then_some(ptr)
        })
        .ok()
        .flatten()
}

/// Mutator is outside synchronous GC-unsafe fast paths (e.g., parked in `.await`,
/// blocking I/O, or idle). Collector may scan its saved roots directly.
pub const MUTATOR_DETACHED: u32 = 0;
/// Base state value when at least one synchronous attach guard is active (`1..MUTATOR_SCANNING`).
pub const MUTATOR_ATTACHED: u32 = 1;
/// Collector temporarily owns a detached mutator's saved root buffers for scanning.
pub const MUTATOR_SCANNING: u32 = u32::MAX;

/// Local SATB pre-write barrier buffer size per mutator.
pub const SATB_BUFFER_CAP: usize = 256;

/// Callback registered by the VM to scan interpreter frames for live managed references.
pub type FrameRootScanner = Box<dyn Fn(&mut dyn FnMut(*mut ObjectHeader)) + Send + Sync>;

/// Shared per-mutator coordination block registered with [`HandshakeCoordinator`].
///
/// The owning mutator holds an `Arc<MutatorSlot>` and mutates its TLAB/SATB/handles
/// while `state` is in `1..MUTATOR_SCANNING`. While `state == MUTATOR_DETACHED (0)`, the
/// collector may transition `DETACHED -> SCANNING` to scan saved roots, flush SATB buffers,
/// and retire idle TLAB blocks.
pub struct MutatorSlot {
    /// `0` = `MUTATOR_DETACHED`, `1..u32::MAX` = attached depth, `u32::MAX` = `MUTATOR_SCANNING`.
    pub state: AtomicU32,
    /// Set to `1` by collector when a thread-local handshake is requested.
    /// Polled in 1 instruction at JIT backedges, method entries, and TLAB refills.
    pub safepoint_flag: AtomicU8,
    /// Highest handshake epoch completed for this mutator.
    pub acked_epoch: AtomicU64,
    /// Set to `true` when the owning context/thread is dropped.
    pub retired: AtomicBool,
    /// Active JIT [`ShadowFrame`] chain head (updated by mutator while attached).
    pub shadow_frame_top: AtomicPtr<ShadowFrame>,
    /// Optional callback for scanning thread-owned interpreter frames (registered by VM in M2).
    pub frame_root_scanner: Mutex<Option<FrameRootScanner>>,
    /// Per-mutator lock-free bump-allocated handle storage (`HandleScope`).
    pub handles: HandleStorage,
    /// Local SATB pre-write barrier buffer (protected by mutex only on flush/scan).
    pub satb_buffer: Mutex<Vec<*mut ObjectHeader>>,
    /// Per-mutator TLAB owned by this slot (also safely retirable by collector while DETACHED).
    pub(crate) tlab: Mutex<Option<Tlab>>,
    /// Monotonic counter incremented whenever Rust code or a GC handshake modifies `self.tlab`,
    /// letting synchronous Fast-JIT helpers skip `jit_tlab_sync_in` without locking when untouched.
    pub(crate) tlab_epoch: AtomicU64,
    /// Saved TLAB block pointer if the mutator currently holds an Immix block.
    pub active_tlab_block: AtomicPtr<crate::arena::BlockHeader>,
    /// Pending un-flushed TLAB byte count for statistics/pacing.
    pub pending_alloc_bytes: AtomicUsize,
    /// Pending un-flushed TLAB object count for statistics.
    pub pending_alloc_objects: AtomicUsize,
    /// Cumulative bytes allocated by this mutator (flushed TLAB + LOS allocations).
    pub total_allocated_bytes: AtomicU64,
}

// SAFETY: raw pointers in `MutatorSlot` belong to the collector heap and are synchronized
// via the `state` (`ATTACHED`/`DETACHED`/`SCANNING`) protocol and per-field mutexes.
unsafe impl Send for MutatorSlot {}
// SAFETY: all fields are atomic or mutex-protected.
unsafe impl Sync for MutatorSlot {}

impl std::fmt::Debug for MutatorSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MutatorSlot")
            .field("state", &self.state.load(Ordering::Relaxed))
            .field(
                "safepoint_flag",
                &self.safepoint_flag.load(Ordering::Relaxed),
            )
            .field("acked_epoch", &self.acked_epoch.load(Ordering::Relaxed))
            .field("retired", &self.retired.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

/// Saved thread-local attach state returned by [`MutatorSlot::attach`] and consumed by
/// [`MutatorSlot::detach`].
#[derive(Clone, Copy, Debug)]
pub struct AttachToken {
    prev_slot: *const MutatorSlot,
    saved_prev_depth: u32,
}

impl MutatorSlot {
    /// Creates a newly registered mutator slot starting in `MUTATOR_DETACHED` state.
    #[must_use]
    pub fn new(current_epoch: u64) -> Self {
        Self {
            state: AtomicU32::new(MUTATOR_DETACHED),
            safepoint_flag: AtomicU8::new(0),
            acked_epoch: AtomicU64::new(current_epoch),
            retired: AtomicBool::new(false),
            shadow_frame_top: AtomicPtr::new(std::ptr::null_mut()),
            frame_root_scanner: Mutex::new(None),
            handles: HandleStorage::new(),
            satb_buffer: Mutex::new(Vec::with_capacity(SATB_BUFFER_CAP)),
            tlab: Mutex::new(None),
            tlab_epoch: AtomicU64::new(0),
            active_tlab_block: AtomicPtr::new(std::ptr::null_mut()),
            pending_alloc_bytes: AtomicUsize::new(0),
            pending_alloc_objects: AtomicUsize::new(0),
            total_allocated_bytes: AtomicU64::new(0),
        }
    }

    /// Increments attach depth (yielding briefly if the collector currently holds `MUTATOR_SCANNING`),
    /// suspends any distinct outer attached slot on this OS thread so at most one slot is ever
    /// `MUTATOR_ATTACHED` per thread, binds this slot into thread-local storage, and returns an
    /// [`AttachToken`] to restore in [`Self::detach`].
    #[inline]
    pub fn attach(&self) -> AttachToken {
        let self_ptr = std::ptr::from_ref(self);
        let prev_slot = CURRENT_ATTACHED_SLOT
            .try_with(Cell::get)
            .unwrap_or(std::ptr::null());
        // If nesting a different MutatorSlot inside an already-attached outer slot on this same
        // OS thread (e.g. `context.scope(vm.invoke_main(...))`), temporarily detach the quiescent
        // outer slot so zero-STW handshakes can scan it directly instead of waiting on a slot
        // whose safepoint flag is shadowed by the inner context.
        let saved_prev_depth = if !prev_slot.is_null() && prev_slot != self_ptr {
            // SAFETY: `prev_slot` is held alive by the outer `AttachGuard` higher on this thread's stack.
            unsafe { (&*prev_slot).suspend_state_only() }
        } else {
            0
        };
        let mut cur = self.state.load(Ordering::Acquire);
        loop {
            if cur == MUTATOR_SCANNING || cur == MUTATOR_SCANNING - 1 {
                #[cfg(not(target_family = "wasm"))]
                std::thread::yield_now();
                cur = self.state.load(Ordering::Acquire);
                continue;
            }
            match self.state.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    let _ = CURRENT_ATTACHED_SLOT.try_with(|c| c.set(self_ptr));
                    return AttachToken {
                        prev_slot,
                        saved_prev_depth,
                    };
                }
                Err(observed) => cur = observed,
            }
        }
    }

    /// Decrements attach depth (transitioning back to `MUTATOR_DETACHED` when depth reaches 0),
    /// resumes any suspended outer slot, and restores the previous thread-local slot binding.
    #[inline]
    pub fn detach(&self, token: AttachToken) {
        let _ = self
            .state
            .try_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                (cur != MUTATOR_DETACHED && cur != MUTATOR_SCANNING).then_some(cur - 1)
            });
        if !token.prev_slot.is_null() && token.saved_prev_depth != 0 {
            // SAFETY: `token.prev_slot` is held alive by the outer guard higher on this thread's stack.
            unsafe {
                (&*token.prev_slot).resume_state_only(token.saved_prev_depth);
            }
        }
        let _ = CURRENT_ATTACHED_SLOT.try_with(|c| c.set(token.prev_slot));
    }

    #[inline]
    fn suspend_state_only(&self) -> u32 {
        let mut cur = self.state.load(Ordering::Acquire);
        loop {
            if cur == MUTATOR_DETACHED || cur == MUTATOR_SCANNING {
                return 0;
            }
            match self.state.compare_exchange_weak(
                cur,
                MUTATOR_DETACHED,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return cur,
                Err(observed) => cur = observed,
            }
        }
    }

    #[inline]
    fn resume_state_only(&self, saved: u32) {
        if saved == 0 {
            return;
        }
        let mut cur = self.state.load(Ordering::Acquire);
        loop {
            if cur == MUTATOR_SCANNING || cur >= MUTATOR_SCANNING - saved {
                #[cfg(not(target_family = "wasm"))]
                std::thread::yield_now();
                cur = self.state.load(Ordering::Acquire);
                continue;
            }
            match self.state.compare_exchange_weak(
                cur,
                cur + saved,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return,
                Err(observed) => cur = observed,
            }
        }
    }

    /// Temporarily suspends this thread's active attach depth (`state -> MUTATOR_DETACHED`)
    /// across a nested blocking/async wait so parked mutators never delay zero-STW GC handshakes.
    #[inline]
    pub fn suspend_attach(&self) -> (u32, *const Self) {
        let saved = self.suspend_state_only();
        let prev_tls = CURRENT_ATTACHED_SLOT
            .try_with(|c| {
                let old = c.get();
                c.set(std::ptr::null());
                old
            })
            .unwrap_or(std::ptr::null());
        (saved, prev_tls)
    }

    /// Restores attach depth suspended by [`Self::suspend_attach`].
    #[inline]
    pub fn resume_attach(&self, saved: u32, prev_tls: *const Self) {
        self.resume_state_only(saved);
        let _ = CURRENT_ATTACHED_SLOT.try_with(|c| c.set(prev_tls));
    }

    /// Enqueues a single overwritten reference into this mutator's SATB buffer.
    /// Returns `true` if the buffer reached capacity and should be flushed to the collector.
    #[inline]
    pub fn push_satb(&self, header: *mut ObjectHeader) -> bool {
        if header.is_null() {
            return false;
        }
        let mut buf = self
            .satb_buffer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        buf.push(header);
        buf.len() >= SATB_BUFFER_CAP
    }

    /// Drains all buffered SATB pointers from this mutator into `sink`.
    pub fn drain_satb(&self, mut sink: impl FnMut(*mut ObjectHeader)) {
        let mut buf = self
            .satb_buffer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for ptr in buf.drain(..) {
            if !ptr.is_null() {
                sink(ptr);
            }
        }
    }

    /// Scans this mutator's shadow frames, VM interpreter frames, `HandleStorage`, and SATB buffer.
    ///
    /// # Safety
    /// Must only be called either by the owning mutator itself at a safepoint poll, or by
    /// the collector while holding `MUTATOR_SCANNING` on a detached mutator.
    pub unsafe fn scan_roots_and_satb(&self, mut visitor: impl FnMut(*mut ObjectHeader)) {
        // 1. JIT linked shadow-frame chain.
        let top = self.shadow_frame_top.load(Ordering::Acquire);
        if !top.is_null() {
            // SAFETY: mutator is at safepoint or detached; chain is quiescent.
            unsafe {
                ShadowFrame::visit_chain(top, &mut visitor);
            }
        }
        // 2. Registered VM interpreter frame root scanner, if any.
        if let Some(scanner) = self
            .frame_root_scanner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            scanner(&mut visitor);
        }
        // 3. Thread-local HandleStorage (lock-free!).
        self.handles.visit_roots(&mut visitor);
        // 4. Local SATB buffer.
        self.drain_satb(&mut visitor);
    }

    /// Called by the owning mutator when `safepoint_flag != 0` at a safepoint poll.
    pub fn acknowledge_self(&self, target_epoch: u64, root_sink: impl FnMut(*mut ObjectHeader)) {
        self.acknowledge_self_inner(
            target_epoch,
            #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
            None,
            root_sink,
        );
    }

    #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
    pub(crate) fn acknowledge_self_recorded(
        &self,
        target_epoch: u64,
        pause_recorder: Option<&crate::pause_recorder::PauseRecorder>,
        root_sink: impl FnMut(*mut ObjectHeader),
    ) {
        self.acknowledge_self_inner(target_epoch, pause_recorder, root_sink);
    }

    fn acknowledge_self_inner(
        &self,
        target_epoch: u64,
        #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))] pause_recorder: Option<
            &crate::pause_recorder::PauseRecorder,
        >,
        mut root_sink: impl FnMut(*mut ObjectHeader),
    ) {
        if self.acked_epoch.load(Ordering::Acquire) < target_epoch {
            #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
            let _stall = pause_recorder.map(|recorder| {
                recorder.record_stall(crate::pause_recorder::StallKind::HandshakeSelfScan)
            });
            // SAFETY: called by the owning mutator at its own safepoint poll.
            unsafe {
                self.scan_roots_and_satb(&mut root_sink);
            }
            // Clear the flag before publishing `acked_epoch` so a subsequent handshake
            // starting immediately after `acked_epoch` is observed cannot have its flag cleared.
            self.safepoint_flag.store(0, Ordering::SeqCst);
            self.acked_epoch.store(target_epoch, Ordering::Release);
        } else {
            self.safepoint_flag.store(0, Ordering::SeqCst);
        }
    }

    /// Dekker-ordered safepoint acknowledgment against `epoch_source`.
    ///
    /// Guarantees a mutator can never clear `safepoint_flag` after a subsequent handshake
    /// increments `epoch_source` and sets `safepoint_flag = 1`, preventing lost-wakeup stalls.
    pub fn acknowledge_self_with_epoch(
        &self,
        epoch_source: &AtomicU64,
        root_sink: impl FnMut(*mut ObjectHeader),
    ) {
        self.acknowledge_self_with_epoch_inner(
            epoch_source,
            #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
            None,
            root_sink,
        );
    }

    /// Dekker-ordered safepoint acknowledgment against `epoch_source`, recording a
    /// `HandshakeSelfScan` stall when `pause_recorder` is present.
    #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
    pub fn acknowledge_self_with_epoch_recorded(
        &self,
        epoch_source: &AtomicU64,
        pause_recorder: Option<&crate::pause_recorder::PauseRecorder>,
        root_sink: impl FnMut(*mut ObjectHeader),
    ) {
        self.acknowledge_self_with_epoch_inner(epoch_source, pause_recorder, root_sink);
    }

    fn acknowledge_self_with_epoch_inner(
        &self,
        epoch_source: &AtomicU64,
        #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))] pause_recorder: Option<
            &crate::pause_recorder::PauseRecorder,
        >,
        mut root_sink: impl FnMut(*mut ObjectHeader),
    ) {
        loop {
            let target_epoch = epoch_source.load(Ordering::SeqCst);
            if self.acked_epoch.load(Ordering::Acquire) < target_epoch {
                #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
                let _stall = pause_recorder.map(|recorder| {
                    recorder.record_stall(crate::pause_recorder::StallKind::HandshakeSelfScan)
                });
                // SAFETY: called by the owning mutator at its own safepoint poll.
                unsafe {
                    self.scan_roots_and_satb(&mut root_sink);
                }
                self.safepoint_flag.store(0, Ordering::SeqCst);
                self.acked_epoch.store(target_epoch, Ordering::Release);
            } else {
                self.safepoint_flag.store(0, Ordering::SeqCst);
            }
            let latest_epoch = epoch_source.load(Ordering::SeqCst);
            if self.acked_epoch.load(Ordering::Acquire) >= latest_epoch {
                break;
            }
        }
    }
}

/// Coordinates asynchronous thread-local handshakes across all registered mutators.
#[derive(Debug)]
pub struct HandshakeCoordinator {
    epoch: AtomicU64,
    mutators: Mutex<Vec<Arc<MutatorSlot>>>,
    /// Records individual handshake round durations for latency telemetry.
    pub(crate) handshake_timing: Timing,
    /// Log-linear histogram of full handshake round durations (ns).
    pub(crate) round_histogram: LatencyHistogram,
    /// Log-linear histogram of per-mutator time-to-safepoint (TTSP) durations (ns).
    pub(crate) ttsp_histogram: LatencyHistogram,
    /// Monotonic start timestamp (ns) of the currently active handshake (`0` if untracked).
    handshake_start_ns: AtomicU64,
    /// Peak per-mutator TTSP (ns) observed during the current GC cycle.
    cycle_max_ttsp_ns: AtomicU64,
    /// Total completed safepoint handshakes.
    safepoint_count: AtomicU64,
    /// Cumulative time spent waiting for mutators to synchronize (ns).
    safepoint_sync_time_ns: AtomicU64,
    /// Cumulative total safepoint handshake duration (ns).
    total_safepoint_time_ns: AtomicU64,
}

impl Default for HandshakeCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

impl HandshakeCoordinator {
    /// Creates a new handshake coordinator at epoch 0.
    #[must_use]
    pub fn new() -> Self {
        Self {
            epoch: AtomicU64::new(0),
            mutators: Mutex::new(Vec::new()),
            handshake_timing: Timing::default(),
            round_histogram: LatencyHistogram::new(),
            ttsp_histogram: LatencyHistogram::new(),
            handshake_start_ns: AtomicU64::new(0),
            cycle_max_ttsp_ns: AtomicU64::new(0),
            safepoint_count: AtomicU64::new(0),
            safepoint_sync_time_ns: AtomicU64::new(0),
            total_safepoint_time_ns: AtomicU64::new(0),
        }
    }

    /// Returns `(round_histogram, ttsp_histogram)` snapshots for [`crate::Diagnostics`].
    #[must_use]
    pub(crate) fn histogram_snapshots(
        &self,
    ) -> (LatencyHistogramSnapshot, LatencyHistogramSnapshot) {
        (
            self.round_histogram.snapshot(),
            self.ttsp_histogram.snapshot(),
        )
    }

    /// Resets and returns the maximum per-mutator TTSP (ns) observed during the current cycle.
    pub(crate) fn take_cycle_max_ttsp_ns(&self) -> u64 {
        self.cycle_max_ttsp_ns.swap(0, Ordering::Relaxed)
    }

    /// Records a single mutator's time-to-safepoint sample when handshake timing is armed.
    #[inline]
    pub(crate) fn record_mutator_ttsp(&self) {
        let start = self.handshake_start_ns.load(Ordering::Relaxed);
        if start != 0
            && let Some(now) = crate::clock::monotonic_time_ns()
        {
            let ttsp = now.saturating_sub(start);
            self.ttsp_histogram.record_ns(ttsp);
            self.cycle_max_ttsp_ns.fetch_max(ttsp, Ordering::Relaxed);
        }
    }

    /// Returns `(safepoint_count, safepoint_sync_time_ns, total_safepoint_time_ns)`.
    #[must_use]
    pub fn safepoint_stats(&self) -> (u64, u64, u64) {
        (
            self.safepoint_count.load(Ordering::Relaxed),
            self.safepoint_sync_time_ns.load(Ordering::Relaxed),
            self.total_safepoint_time_ns.load(Ordering::Relaxed),
        )
    }

    /// Current global handshake epoch.
    #[inline]
    #[must_use]
    pub fn current_epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    /// Reference to the atomic handshake epoch counter for Dekker-ordered self-acknowledgment.
    #[inline]
    #[must_use]
    pub const fn epoch_atomic(&self) -> &AtomicU64 {
        &self.epoch
    }

    /// Registers a new mutator slot and returns its handle.
    pub fn register(&self) -> Arc<MutatorSlot> {
        let mut list = self
            .mutators
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let slot = Arc::new(MutatorSlot::new(self.epoch.load(Ordering::Acquire)));
        list.push(slot.clone());
        slot
    }

    /// Number of currently non-retired registered mutators.
    #[must_use]
    pub fn active_mutators(&self) -> usize {
        self.mutators
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|slot| !slot.retired.load(Ordering::Relaxed))
            .count()
    }

    /// Number of registered mutators currently attached (`state != MUTATOR_DETACHED`).
    #[must_use]
    pub fn attached_mutators(&self) -> usize {
        self.mutators
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|slot| {
                !slot.retired.load(Ordering::Relaxed)
                    && slot.state.load(Ordering::Acquire) != MUTATOR_DETACHED
            })
            .count()
    }

    /// Retires any Immix TLAB blocks held by currently detached mutators (and the caller's
    /// own attached slot if its TLAB mutex is not already held) so parked/idle threads never
    /// hold un-sweepable 64 KiB blocks hostage across GC cycles.
    pub(crate) fn retire_detached_tlabs(
        &self,
        collector: &GarbageCollector,
        self_slot: Option<&MutatorSlot>,
    ) {
        let slots: Vec<Arc<MutatorSlot>> = {
            let list = self
                .mutators
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            list.clone()
        };
        for slot in &slots {
            if slot.retired.load(Ordering::Acquire) {
                continue;
            }
            if slot
                .state
                .compare_exchange(
                    MUTATOR_DETACHED,
                    MUTATOR_SCANNING,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
            {
                if let Ok(mut guard) = slot.tlab.try_lock()
                    && let Some(tlab) = guard.as_mut()
                {
                    tlab.retire_block(collector, slot);
                }
                slot.state.store(MUTATOR_DETACHED, Ordering::Release);
            }
        }
        if let Some(current) = self_slot
            && let Ok(mut guard) = current.tlab.try_lock()
            && let Some(tlab) = guard.as_mut()
        {
            crate::tlab::flush_pending_jit_tlab_into(tlab, current);
            tlab.retire_block(collector, current);
        }
    }

    /// Runs one complete asynchronous thread-local handshake round across all registered
    /// mutators, delivering every scanned root and buffered SATB edge to `root_sink`.
    ///
    /// - Never blocks detached mutators (parked Tokio tasks / blocking syscalls).
    /// - Never forces attached mutators to wait on each other.
    /// - Automatically services `self_slot` (if the caller is itself an attached mutator)
    ///   so a mutator triggering collection never deadlocks waiting on itself.
    pub fn execute_handshake(
        &self,
        self_slot: Option<&MutatorSlot>,
        alloc_mark_word: u64,
        diagnostics_enabled: bool,
        root_sink: impl FnMut(*mut ObjectHeader),
    ) -> u64 {
        self.execute_handshake_inner(
            self_slot,
            alloc_mark_word,
            diagnostics_enabled,
            #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
            None,
            root_sink,
        )
    }

    #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
    pub(crate) fn execute_handshake_recorded(
        &self,
        self_slot: Option<&MutatorSlot>,
        alloc_mark_word: u64,
        diagnostics_enabled: bool,
        pause_recorder: Option<&crate::pause_recorder::PauseRecorder>,
        root_sink: impl FnMut(*mut ObjectHeader),
    ) -> u64 {
        self.execute_handshake_inner(
            self_slot,
            alloc_mark_word,
            diagnostics_enabled,
            pause_recorder,
            root_sink,
        )
    }

    #[expect(
        clippy::too_many_lines,
        reason = "asynchronous thread-local handshake coordination across attached, detached, and Wasm slots"
    )]
    fn execute_handshake_inner(
        &self,
        self_slot: Option<&MutatorSlot>,
        alloc_mark_word: u64,
        diagnostics_enabled: bool,
        #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))] pause_recorder: Option<
            &crate::pause_recorder::PauseRecorder,
        >,
        mut root_sink: impl FnMut(*mut ObjectHeader),
    ) -> u64 {
        let _measure = self.handshake_timing.measure(diagnostics_enabled);
        let started_at = crate::diagnostics::now();
        if diagnostics_enabled {
            let start_ns = crate::clock::monotonic_time_ns().unwrap_or(0);
            self.handshake_start_ns.store(start_ns, Ordering::Release);
        }
        let target_epoch = self.epoch.fetch_add(1, Ordering::SeqCst) + 1;

        // Snapshot registered slots and prune retired ones.
        let slots: Vec<Arc<MutatorSlot>> = {
            let mut list = self
                .mutators
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            list.retain(|slot| !slot.retired.load(Ordering::Acquire));
            list.clone()
        };

        // First, request safepoint on all slots. SeqCst pairs with `acknowledge_self_with_epoch`
        // so mutator flag clearing can never erase a newly published handshake request.
        for slot in &slots {
            if slot.acked_epoch.load(Ordering::Acquire) < target_epoch {
                slot.safepoint_flag.store(1, Ordering::SeqCst);
            }
        }

        // Service the caller's own slot immediately if it is attached on this thread.
        if let Some(current) = self_slot {
            if let Ok(mut guard) = current.tlab.try_lock()
                && let Some(tlab) = guard.as_mut()
            {
                crate::tlab::flush_pending_jit_tlab_into(tlab, current);
                tlab.alloc_mark_word = alloc_mark_word;
                current.tlab_epoch.fetch_add(1, Ordering::Relaxed);
            }
            #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
            current.acknowledge_self_with_epoch_recorded(
                &self.epoch,
                pause_recorder,
                &mut root_sink,
            );
            #[cfg(not(all(feature = "pause-recorder", target_has_atomic = "64")))]
            current.acknowledge_self_with_epoch(&self.epoch, &mut root_sink);
            if diagnostics_enabled {
                self.record_mutator_ttsp();
            }
        }

        // Complete detached slots directly and wait briefly only for actively attached slots
        // to hit their next safepoint poll.
        let mut pending = true;
        while pending {
            pending = false;
            for slot in &slots {
                if slot.retired.load(Ordering::Acquire)
                    || slot.acked_epoch.load(Ordering::Acquire) >= target_epoch
                {
                    continue;
                }
                // Try claiming a detached slot for immediate direct root scan.
                if slot
                    .state
                    .compare_exchange(
                        MUTATOR_DETACHED,
                        MUTATOR_SCANNING,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    )
                    .is_ok()
                {
                    if let Ok(mut guard) = slot.tlab.try_lock()
                        && let Some(tlab) = guard.as_mut()
                    {
                        tlab.alloc_mark_word = alloc_mark_word;
                        slot.tlab_epoch.fetch_add(1, Ordering::Relaxed);
                    }
                    if slot.acked_epoch.load(Ordering::Acquire) < target_epoch {
                        // SAFETY: we exclusively hold `MUTATOR_SCANNING` on a detached slot.
                        unsafe {
                            slot.scan_roots_and_satb(&mut root_sink);
                        }
                        slot.safepoint_flag.store(0, Ordering::SeqCst);
                        slot.acked_epoch.store(target_epoch, Ordering::Release);
                    } else {
                        slot.safepoint_flag.store(0, Ordering::SeqCst);
                    }
                    slot.state.store(MUTATOR_DETACHED, Ordering::Release);
                    if diagnostics_enabled {
                        self.record_mutator_ttsp();
                    }
                } else {
                    pending = true;
                }
            }
            if pending {
                #[cfg(not(target_family = "wasm"))]
                std::thread::yield_now();
                #[cfg(target_family = "wasm")]
                {
                    // On single-threaded Wasm, no other OS thread can advance an attached slot.
                    // Scan any remaining slot directly (it belongs to the single cooperative thread).
                    for slot in &slots {
                        if !slot.retired.load(Ordering::Acquire)
                            && slot.acked_epoch.load(Ordering::Acquire) < target_epoch
                        {
                            if let Ok(mut guard) = slot.tlab.try_lock()
                                && let Some(tlab) = guard.as_mut()
                            {
                                tlab.alloc_mark_word = alloc_mark_word;
                                slot.tlab_epoch.fetch_add(1, Ordering::Relaxed);
                            }
                            #[cfg(all(feature = "pause-recorder", target_has_atomic = "64"))]
                            let _stall = pause_recorder.map(|recorder| {
                                recorder.record_stall(
                                    crate::pause_recorder::StallKind::HandshakeSelfScan,
                                )
                            });
                            // SAFETY: single-threaded Wasm cooperative execution.
                            unsafe {
                                slot.scan_roots_and_satb(&mut root_sink);
                            }
                            slot.safepoint_flag.store(0, Ordering::SeqCst);
                            slot.acked_epoch.store(target_epoch, Ordering::Release);
                        }
                    }
                    break;
                }
            }
        }

        if diagnostics_enabled {
            self.handshake_start_ns.store(0, Ordering::Release);
        }
        self.safepoint_count.fetch_add(1, Ordering::Relaxed);
        if let Some(start) = started_at {
            let elapsed = start.elapsed();
            let elapsed_ns = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
            self.safepoint_sync_time_ns
                .fetch_add(elapsed_ns, Ordering::Relaxed);
            self.total_safepoint_time_ns
                .fetch_add(elapsed_ns, Ordering::Relaxed);
            if diagnostics_enabled {
                self.round_histogram.record_ns(elapsed_ns);
            }
        } else if diagnostics_enabled {
            self.round_histogram.record_duration(None);
        }

        target_epoch
    }
}
