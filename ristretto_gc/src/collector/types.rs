use super::GarbageCollector;
use crate::header::ObjectHeader;
use std::sync::Arc;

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

/// VM hook integrating class, class-loader, and weak hidden-class unloading with GC cycles.
///
/// Implementations must never acquire locks that mutators hold across allocations, safepoints,
/// or `reference_processing_lock()` (such as `GcWeak`/`FlatWeak::upgrade`), ensuring deadlock-free
/// zero-STW concurrent execution.
pub trait ClassUnloadingHook: Send + Sync {
    /// Visits all off-heap references owned by unloadable classes/loaders during a Young GC
    /// so minor collections never prematurely reclaim young objects referenced from old
    /// unloadable class metadata.
    fn trace_all_for_young(&self, visit: &mut dyn FnMut(*mut ObjectHeader));

    /// Traces outgoing heap edges of any tracked unloadable loader or class whose managed
    /// header is currently live (`is_live(hdr) == true`) and has not yet been traced in
    /// `cycle_id`.
    ///
    /// Returns `true` if at least one new header was passed to `visit`, allowing the collector
    /// to iterate to a sound JLS §12.7 reachability fixpoint.
    fn trace_marked_full(
        &self,
        cycle_id: u64,
        is_live: &dyn Fn(*mut ObjectHeader) -> bool,
        visit: &mut dyn FnMut(*mut ObjectHeader),
    ) -> bool;

    /// Invoked during Full GC `RefProcess` strictly after mark barriers have closed and the
    /// live set for `cycle_id` is final (before `Sweeping` deallocates dead headers).
    ///
    /// Implementations identify definitively unreachable unloadable loaders and classes here
    /// and queue them for post-sweep reclamation.
    fn on_full_mark_complete(&self, _cycle_id: u64, _is_live: &dyn Fn(*mut ObjectHeader) -> bool) {}

    /// Invoked during Full GC `Finishing` strictly after all Immix blocks and LOS spans have
    /// been swept (before `CycleStage::Idle` is published).
    ///
    /// Implementations prune unloaded loaders/classes from VM and JIT caches, prune cleared
    /// weak pools (e.g., `StringPool`), and recycle `TypeTable` IDs via
    /// [`GarbageCollector::unregister_type`].
    fn on_full_sweep_complete(&self, collector: &GarbageCollector);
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

#[cfg(test)]
mod tests {
    use super::*;

    struct MinimalTrace(u32);

    // SAFETY: contains no GC references; exercises all default `Trace` trait methods.
    unsafe impl Trace for MinimalTrace {
        fn trace(&self, _collector: &GarbageCollector) {}
    }

    #[test]
    fn default_trace_methods_return_expected_defaults() {
        let mut val = MinimalTrace(7);
        assert!(MinimalTrace::may_contain_gc_references());
        assert!(val.needs_write_barrier());
        assert!(!val.can_skip_unroot_after_write());
        assert!(!val.edges_rooted_before_unroot());
        assert_eq!(val.trace_work(), 32);
        assert!(MinimalTrace::needs_clear());
        assert!(!MinimalTrace::has_bounded_cleanup());
        assert!(MinimalTrace::has_bounded_drop());
        assert_eq!(val.clear_step(0, 10), TraceProgress::Complete);
        assert_eq!(val.external_size(), 0);
        assert_eq!(MinimalTrace::slice_external_size(&[MinimalTrace(1)]), 0);
        assert!(val.heap_owner().is_none());
    }
}
