use super::GarbageCollector;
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

/// VM-supplied callback participating in GC root scanning, conditional Full-GC tracing
/// (such as JLS §12.7 class-loader reachability), and pre-sweep metadata unloading.
pub trait GcReachabilityHook: Send + Sync {
    /// Reports managed object headers that must be treated as roots during a **Young**
    /// collection (class unloading only occurs during Full collections).
    fn visit_young_roots(&self, visitor: &mut dyn FnMut(*mut crate::header::ObjectHeader));

    /// Conditionally marks managed objects owned by entities whose sentinel header (e.g., a
    /// custom `ClassLoader`) is already marked in the current **Full** collection cycle.
    ///
    /// Returns `true` if any previously unmarked header was supplied to `mark`.
    fn trace_full_conditional(
        &self,
        is_marked: &dyn Fn(*mut crate::header::ObjectHeader) -> bool,
        mark: &mut dyn FnMut(*mut crate::header::ObjectHeader),
    ) -> bool;

    /// Detaches and unloads VM metadata for entities whose sentinel header is not live at the
    /// end of a **Full** collection's reference-processing phase (immediately before sweep).
    fn on_full_unload(&self, is_live: &dyn Fn(*mut crate::header::ObjectHeader) -> bool);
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
