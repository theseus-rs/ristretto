//! Garbage-collected smart pointer [`Gc<T>`] backed directly by the Generational Immix heap.

use crate::collector::{GarbageCollector, Trace};
use crate::error::{Error, Result};
use crate::finalizer::Finalize;
use crate::handles::GlobalRootSlot;
use crate::header::{ObjectHeader, rust_type_matches};
use crate::identity::ObjectId;
use crate::root_guard::GcRootGuard;
use std::borrow::Borrow;
use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::ops::Deref;
use std::ptr::NonNull;
use std::sync::{Arc, Weak};
use triomphe::Arc as RootArc;

/// Shared global root registration backing one or more cloned owning [`Gc<T>`] handles.
pub(crate) struct OwnedRoot {
    pub(crate) collector: Arc<GarbageCollector>,
    pub(crate) slot: GlobalRootSlot,
    pub(crate) header: *mut ObjectHeader,
}

// SAFETY: `header` belongs to `collector`'s heap and stays live while `slot` is registered.
unsafe impl Send for OwnedRoot {}
// SAFETY: `OwnedRoot` is immutable until `Drop`, which removes `slot` from `collector`.
unsafe impl Sync for OwnedRoot {}

impl fmt::Debug for OwnedRoot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OwnedRoot")
            .field("slot", &self.slot)
            .finish_non_exhaustive()
    }
}

impl Drop for OwnedRoot {
    fn drop(&mut self) {
        self.collector
            .remove_global_root_with_satb(self.slot, self.header);
    }
}

#[derive(Clone)]
enum Owner {
    Edge(Weak<GarbageCollector>),
    Root(RootArc<OwnedRoot>),
}

/// A garbage-collected pointer to a value `T` allocated directly in the Generational Immix heap.
///
/// The payload `T` sits immediately after the 16-byte [`ObjectHeader`], so dereferencing
/// a `Gc<T>` is a single direct pointer load with zero read barrier.
pub struct Gc<T> {
    pub(crate) ptr: NonNull<T>,
    pub(crate) header: *mut ObjectHeader,
    pub(crate) identity: ObjectId,
    pub(crate) phantom: PhantomData<T>,
    owner: Owner,
}

// SAFETY: managed payloads are immutable through `&Gc<T>` unless wrapped in interior mutability.
unsafe impl<T: Send + Sync> Send for Gc<T> {}
// SAFETY: shared `&Gc<T>` only reads `&T` or performs atomic GC operations.
unsafe impl<T: Send + Sync> Sync for Gc<T> {}

impl<T> Gc<T> {
    #[inline]
    fn read_or_init_header_id(header: *mut ObjectHeader) -> ObjectId {
        if header.is_null() {
            return ObjectId::from_i64(0);
        }
        // SAFETY: called only at construction when `header` points to a live managed object.
        let hdr = unsafe { &*header };
        let id =
            hdr.get_or_init_id(|| ObjectId::allocate().map_or(1, |id| id.to_i64().cast_unsigned()));
        ObjectId::from_i64(id.cast_signed())
    }

    /// Returns the raw [`ObjectHeader`] pointer preceding this payload.
    #[inline]
    pub(crate) const fn header_ptr(&self) -> *mut ObjectHeader {
        self.header
    }

    /// Returns a weak reference to the owning collector.
    pub(crate) fn collector(&self) -> Weak<GarbageCollector> {
        match &self.owner {
            Owner::Edge(weak) => weak.clone(),
            Owner::Root(root) => Arc::downgrade(&root.collector),
        }
    }

    /// Creates a `Gc<T>` owning an already-registered global root `slot` for `header`.
    pub(crate) fn from_rooted_slot(
        collector: &Arc<GarbageCollector>,
        header: *mut ObjectHeader,
        slot: GlobalRootSlot,
    ) -> Self {
        let identity = Self::read_or_init_header_id(header);
        let payload = ObjectHeader::payload_ptr(header).cast::<T>();
        // SAFETY: `header` is non-null, rooted via `slot`, and initialized with `T` at `HEADER_SIZE`.
        let ptr = unsafe { NonNull::new_unchecked(payload) };
        Self {
            ptr,
            header,
            identity,
            phantom: PhantomData,
            owner: Owner::Root(RootArc::new(OwnedRoot {
                collector: collector.clone(),
                slot,
                header,
            })),
        }
    }

    /// Creates a `Gc<T>` owning a newly registered root for an already-live header.
    pub(crate) fn from_live_header_rooted(
        collector: &Arc<GarbageCollector>,
        header: *mut ObjectHeader,
    ) -> Self {
        let slot = collector.insert_global_root(header);
        Self::from_rooted_slot(collector, header, slot)
    }

    /// Creates an edge (non-owning) `Gc<T>` pointing to `header`.
    pub(crate) fn from_header_edge(
        collector: Weak<GarbageCollector>,
        header: *mut ObjectHeader,
    ) -> Self {
        let identity = Self::read_or_init_header_id(header);
        let payload = ObjectHeader::payload_ptr(header).cast::<T>();
        // SAFETY: `header` is non-null and initialized with `T` at `HEADER_SIZE`.
        let ptr = unsafe { NonNull::new_unchecked(payload) };
        Self {
            ptr,
            header,
            identity,
            phantom: PhantomData,
            owner: Owner::Edge(collector),
        }
    }

    /// Returns the aligned heap allocation size for `data`, including header and external size.
    ///
    /// # Errors
    /// Returns [`Error::OutOfMemory`] on arithmetic overflow.
    pub fn allocation_size(data: &T) -> Result<usize>
    where
        T: Trace,
    {
        Self::allocation_size_with_external(data.external_size())
    }

    /// Returns the logical managed charge for `T` plus `bytes` of external storage.
    ///
    /// # Errors
    /// Returns [`Error::OutOfMemory`] on arithmetic overflow.
    pub fn allocation_size_with_external(bytes: usize) -> Result<usize> {
        let Some(total) = size_of::<T>().checked_add(bytes) else {
            return Err(Error::OutOfMemory);
        };
        Ok(total)
    }

    /// Allocates `data` in `collector` and returns an owning [`GcRootGuard<T>`].
    ///
    /// # Panics
    /// Panics if heap allocation fails (`OutOfMemory`).
    #[expect(clippy::expect_used, reason = "legacy infallible allocation API")]
    #[expect(clippy::new_ret_no_self, reason = "legacy API returns GcRootGuard<T>")]
    pub fn new(collector: &Arc<GarbageCollector>, data: T) -> GcRootGuard<T>
    where
        T: Trace + 'static,
    {
        Self::try_new(collector, data).expect("GC allocation failed")
    }

    /// Fallibly allocates `data` in `collector`, running collection/recovery if needed.
    ///
    /// # Errors
    /// Returns [`Error::OutOfMemory`] if heap limits cannot be satisfied after collection.
    pub fn try_new(collector: &Arc<GarbageCollector>, data: T) -> Result<GcRootGuard<T>>
    where
        T: Trace + 'static,
    {
        collector.allocate_rust_guard(data, None, true)
    }

    /// Fallibly allocates `data` without triggering recovery on budget exhaustion,
    /// returning `(Error, data)` if the heap budget is full.
    ///
    /// # Errors
    /// Returns `(Error::OutOfMemory, data)` immediately if the heap budget is full.
    pub fn try_new_once(
        collector: &Arc<GarbageCollector>,
        data: T,
    ) -> std::result::Result<GcRootGuard<T>, (Error, T)>
    where
        T: Trace + 'static,
    {
        collector.allocate_rust_guard_once(data, None)
    }

    /// Asynchronously allocates `data`, yielding while waiting for collection recovery if full.
    ///
    /// # Errors
    /// Returns [`Error::OutOfMemory`] if space cannot be reclaimed.
    pub async fn try_new_async(
        collector: &Arc<GarbageCollector>,
        mut data: T,
    ) -> Result<GcRootGuard<T>>
    where
        T: Trace + 'static,
    {
        let size = Self::allocation_size(&data)?;
        match collector.allocate_rust_guard_once(data, None) {
            Ok(guard) => return Ok(guard),
            Err((Error::OutOfMemory, returned)) => data = returned,
            Err((err, _)) => return Err(err),
        }
        collector.make_room_async(size).await?;
        match collector.allocate_rust_guard_once(data, None) {
            Ok(guard) => Ok(guard),
            Err((err, _)) => Err(err),
        }
    }

    /// Allocates `data` without an owning root registration (caller must immediately root or store).
    ///
    /// # Safety
    /// Caller must prevent collection from sweeping the object before storing it in a live parent or root.
    ///
    /// # Panics
    /// Panics if heap allocation fails (`OutOfMemory`).
    #[expect(clippy::expect_used, reason = "legacy infallible unrooted API")]
    pub unsafe fn new_unrooted(collector: &GarbageCollector, data: T) -> Self
    where
        T: Trace + 'static,
    {
        collector
            .allocate_rust_unrooted(data, None, true)
            .expect("GC unrooted allocation failed")
    }

    /// Allocates `data` with a custom [`Finalize`] hook invoked before drop on sweep.
    ///
    /// # Panics
    /// Panics if heap allocation fails (`OutOfMemory`).
    #[expect(clippy::expect_used, reason = "legacy infallible finalizer API")]
    pub fn new_with_finalizer(collector: &Arc<GarbageCollector>, data: T) -> GcRootGuard<T>
    where
        T: Trace + Finalize + 'static,
    {
        collector
            .allocate_rust_guard(data, Some(crate::finalizer::finalize::<T>), true)
            .expect("GC finalizer allocation failed")
    }

    /// Compatibility alias for [`Self::new`].
    pub fn with_collector(collector: &Arc<GarbageCollector>, data: T) -> GcRootGuard<T>
    where
        T: Trace + 'static,
    {
        Self::new(collector, data)
    }

    /// Compatibility alias for [`Self::new_unrooted`].
    ///
    /// # Safety
    /// Same safety invariants as [`Self::new_unrooted`].
    pub unsafe fn with_collector_unrooted(collector: &GarbageCollector, data: T) -> Self
    where
        T: Trace + 'static,
    {
        // SAFETY: forwarded to `new_unrooted`.
        unsafe { Self::new_unrooted(collector, data) }
    }

    /// Compatibility alias for [`Self::new_with_finalizer`].
    pub fn with_collector_and_finalizer(
        collector: &Arc<GarbageCollector>,
        data: T,
    ) -> GcRootGuard<T>
    where
        T: Trace + Finalize + 'static,
    {
        Self::new_with_finalizer(collector, data)
    }

    /// Allocates with a custom finalizer and returns an unrooted handle.
    ///
    /// # Safety
    /// Same safety invariants as [`Self::new_unrooted`].
    ///
    /// # Panics
    /// Panics if heap allocation fails (`OutOfMemory`).
    #[expect(
        clippy::expect_used,
        reason = "legacy infallible unrooted finalizer API"
    )]
    pub unsafe fn with_collector_and_finalizer_unrooted(
        collector: &GarbageCollector,
        data: T,
    ) -> Self
    where
        T: Trace + Finalize + 'static,
    {
        collector
            .allocate_rust_unrooted(data, Some(crate::finalizer::finalize::<T>), true)
            .expect("GC unrooted finalizer allocation failed")
    }

    /// Returns a unique, non-recycled process identity for this managed object.
    ///
    /// Safe to call even after the target object or collector has been reclaimed.
    #[inline]
    #[must_use]
    pub const fn identity(&self) -> ObjectId {
        self.identity
    }

    /// Encodes this object's opaque handle for JIT/VM boundaries, registering it in the
    /// collector's cold handle index if not yet registered.
    #[must_use]
    pub fn as_handle_i64(&self) -> i64 {
        let id = self.identity();
        if let Some(gc) = self.collector().upgrade() {
            gc.register_handle(id, self.header);
        }
        id.to_i64()
    }

    /// Recovers an owning rooted [`Gc<T>`] from an opaque handle previously produced by [`Self::as_handle_i64`].
    ///
    /// # Errors
    /// Returns [`Error::InvalidPointer`] if the handle is zero, stale, reclaimed, or wrong type.
    pub fn from_handle_rooted(collector: &Arc<GarbageCollector>, handle: i64) -> Result<Self>
    where
        T: Trace + 'static,
    {
        if handle == 0 {
            return Err(Error::InvalidPointer("null object handle".to_owned()));
        }
        let id = ObjectId::from_i64(handle);
        let (header, slot) = collector
            .try_root_handle(id, |hdr| {
                hdr.is_rust_gc() && rust_type_matches::<T>(hdr.type_id)
            })
            .ok_or_else(|| {
                Error::InvalidPointer(format!("unknown, reclaimed, or mismatched handle {handle}"))
            })?;
        Ok(Self::from_rooted_slot(collector, header, slot))
    }

    /// Returns true if `self` and `other` point to the exact same managed object.
    #[inline]
    #[must_use]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        self.ptr == other.ptr
    }

    /// Returns the raw payload pointer.
    #[inline]
    #[must_use]
    pub fn as_ptr(&self) -> *const T {
        self.ptr.as_ptr()
    }

    /// Encodes the raw payload pointer address as an `i64`.
    #[inline]
    #[must_use]
    pub fn as_ptr_i64(&self) -> i64 {
        (self.ptr.as_ptr().expose_provenance() as u64).cast_signed()
    }

    /// Reconstructs an unrooted `Gc<T>` from a raw payload pointer.
    ///
    /// # Safety
    /// `ptr` must point to a valid live `Gc<T>` allocation.
    ///
    /// # Errors
    /// Returns [`Error::InvalidPointer`] if `ptr` is null.
    pub unsafe fn from_raw(ptr: *const T) -> Result<Self> {
        let non_null = NonNull::new(ptr.cast_mut())
            .ok_or_else(|| Error::InvalidPointer("null raw Gc pointer".to_owned()))?;
        // SAFETY: caller guarantees `ptr` came from a valid `Gc<T>` allocation.
        let header = unsafe { ObjectHeader::from_payload_ptr(ptr.cast::<u8>()) };
        let identity = Self::read_or_init_header_id(header);
        Ok(Self {
            ptr: non_null,
            header,
            identity,
            phantom: PhantomData,
            owner: Owner::Edge(Weak::new()),
        })
    }

    /// Reconstructs an unrooted `Gc<T>` from a raw payload address `i64`.
    ///
    /// # Safety
    /// `ptr` must be a valid address returned by [`Self::as_ptr_i64`].
    ///
    /// # Errors
    /// Returns [`Error::InvalidPointer`] if `ptr` is zero.
    pub unsafe fn from_raw_i64(ptr: i64) -> Result<Self> {
        if ptr == 0 {
            return Err(Error::InvalidPointer("null raw i64 pointer".to_owned()));
        }
        let addr = usize::try_from(ptr.cast_unsigned())
            .map_err(|_| Error::InvalidPointer("pointer address out of range".to_owned()))?;
        // SAFETY: forwarded to `from_raw`.
        unsafe { Self::from_raw(std::ptr::with_exposed_provenance(addr)) }
    }

    /// Recovers an owning rooted `Gc<T>` from a raw payload address on `collector`.
    ///
    /// # Errors
    /// Returns [`Error::InvalidPointer`] if the address is null, unaligned, not live, or wrong type.
    pub fn from_raw_rooted(collector: &Arc<GarbageCollector>, address: i64) -> Result<Self>
    where
        T: Trace + 'static,
    {
        if address == 0 {
            return Err(Error::InvalidPointer("null raw address".to_owned()));
        }
        let addr = usize::try_from(address.cast_unsigned())
            .map_err(|_| Error::InvalidPointer("raw address out of range".to_owned()))?;
        let (header, slot) = collector
            .try_root_payload_addr(addr, |hdr| {
                hdr.is_rust_gc() && rust_type_matches::<T>(hdr.type_id)
            })
            .ok_or_else(|| {
                Error::InvalidPointer(format!("unrecognized or mismatched raw address {addr:#x}"))
            })?;
        Ok(Self::from_rooted_slot(collector, header, slot))
    }

    /// Unsafely obtains a mutable reference to the managed value.
    ///
    /// # Safety
    /// Caller must guarantee exclusive access and invoke write barriers if references change.
    #[inline]
    pub unsafe fn get_mut_unchecked(&mut self) -> &mut T {
        // SAFETY: caller upholds exclusive aliasing invariants.
        unsafe { self.ptr.as_mut() }
    }

    /// Returns true if this handle belongs to `collector`.
    #[must_use]
    pub fn belongs_to(&self, collector: &GarbageCollector) -> bool {
        match &self.owner {
            Owner::Root(root) => std::ptr::eq(Arc::as_ptr(&root.collector), collector),
            Owner::Edge(weak) => weak
                .upgrade()
                .is_some_and(|gc| std::ptr::eq(Arc::as_ptr(&gc), collector)),
        }
    }

    /// Returns an owning rooted clone of this handle.
    ///
    /// # Panics
    /// Panics if cloning an unrooted heap edge whose target object was already reclaimed.
    #[must_use]
    #[expect(
        clippy::expect_used,
        reason = "documented panicking contract on expired edge"
    )]
    pub fn rooted_clone(&self) -> Self {
        match &self.owner {
            Owner::Root(root) => Self {
                ptr: self.ptr,
                header: self.header,
                identity: self.identity,
                phantom: PhantomData,
                owner: Owner::Root(root.clone()),
            },
            Owner::Edge(weak) => {
                if let Some(gc) = weak.upgrade() {
                    let (header, slot) = gc
                        .try_root_header_addr(
                            self.header as usize,
                            Some(self.identity),
                            ObjectHeader::is_rust_gc,
                        )
                        .expect("cannot clone an expired or reclaimed GC edge");
                    Self::from_rooted_slot(&gc, header, slot)
                } else {
                    assert!(
                        self.header.is_null() || weak.ptr_eq(&Weak::new()),
                        "cannot clone a GC edge whose collector was dropped"
                    );
                    Self {
                        ptr: self.ptr,
                        header: self.header,
                        identity: self.identity,
                        phantom: PhantomData,
                        owner: Owner::Edge(Weak::new()),
                    }
                }
            }
        }
    }

    /// Fallible alias for [`Self::rooted_clone`].
    ///
    /// # Errors
    /// Returns [`Error::InvalidPointer`] if cloning an expired edge whose object was reclaimed.
    pub fn try_rooted_clone(&self) -> Result<Self> {
        match &self.owner {
            Owner::Root(root) => Ok(Self {
                ptr: self.ptr,
                header: self.header,
                identity: self.identity,
                phantom: PhantomData,
                owner: Owner::Root(root.clone()),
            }),
            Owner::Edge(weak) => {
                if let Some(gc) = weak.upgrade() {
                    let Some((header, slot)) = gc.try_root_header_addr(
                        self.header as usize,
                        Some(self.identity),
                        ObjectHeader::is_rust_gc,
                    ) else {
                        return Err(Error::InvalidPointer(
                            "cannot clone an expired or reclaimed GC edge".to_owned(),
                        ));
                    };
                    Ok(Self::from_rooted_slot(&gc, header, slot))
                } else if weak.ptr_eq(&Weak::new()) {
                    Ok(Self {
                        ptr: self.ptr,
                        header: self.header,
                        identity: self.identity,
                        phantom: PhantomData,
                        owner: Owner::Edge(Weak::new()),
                    })
                } else {
                    Err(Error::InvalidPointer(
                        "GC edge collector has been dropped".to_owned(),
                    ))
                }
            }
        }
    }

    /// Demotes an owning handle into a traced heap edge (must be owned by a traced parent!).
    ///
    /// # Safety
    /// The caller must ensure `self` is stored inside a live managed parent object that will
    /// trace it.
    pub unsafe fn unroot(&mut self) {
        if let Owner::Root(root) = &self.owner {
            let weak = Arc::downgrade(&root.collector);
            self.owner = Owner::Edge(weak);
        }
    }

    /// Creates a new [`GcRootGuard<T>`] rooting this handle on `collector`.
    ///
    /// # Errors
    /// Returns [`Error::InvalidPointer`] if this handle belongs to a different collector
    /// or refers to an expired/reclaimed object.
    pub fn as_root(&self, collector: &Arc<GarbageCollector>) -> Result<GcRootGuard<T>>
    where
        T: Trace,
    {
        if !self.belongs_to(collector) {
            return Err(Error::InvalidPointer(
                "handle belongs to a different collector".to_owned(),
            ));
        }
        let (header, slot) = collector
            .try_root_header_addr(
                self.header as usize,
                Some(self.identity),
                ObjectHeader::is_rust_gc,
            )
            .ok_or_else(|| {
                Error::InvalidPointer("handle refers to a reclaimed object".to_owned())
            })?;
        let edge = Self {
            ptr: self.ptr,
            header,
            identity: self.identity,
            phantom: PhantomData,
            owner: Owner::Edge(Arc::downgrade(collector)),
        };
        Ok(GcRootGuard::new(collector.clone(), slot, edge))
    }

    /// Invokes a write barrier after mutating this object or storing a reference into it.
    #[inline]
    pub fn write_barrier(&self, collector: &GarbageCollector)
    where
        T: Trace,
    {
        collector.write_barrier(self);
    }

    // Internal helpers for `GcRootGuard`.

    pub(crate) fn with_registration(mut self, registration: RootArc<OwnedRoot>) -> Self {
        if self.header == registration.header {
            self.owner = Owner::Root(registration);
            self
        } else {
            // The guard's inner `Gc<T>` was replaced via `DerefMut` (possibly from a foreign heap).
            // Release the old guard registration and preserve the replacement's own owning root.
            drop(registration);
            match self.owner {
                Owner::Root(_) => self,
                Owner::Edge(_) => self.rooted_clone(),
            }
        }
    }

    pub(crate) fn clone_with_registration(&self, registration: RootArc<OwnedRoot>) -> Self {
        if self.header == registration.header {
            Self {
                ptr: self.ptr,
                header: self.header,
                identity: self.identity,
                phantom: PhantomData,
                owner: Owner::Root(registration),
            }
        } else {
            self.rooted_clone()
        }
    }

    pub(crate) unsafe fn clone_for_guard(&self, registration: &RootArc<OwnedRoot>) -> Self {
        if self.header == registration.header {
            Self {
                ptr: self.ptr,
                header: self.header,
                identity: self.identity,
                phantom: PhantomData,
                owner: Owner::Edge(Arc::downgrade(&registration.collector)),
            }
        } else {
            self.rooted_clone()
        }
    }

    pub(crate) fn suppress_guard_edge_barrier(&mut self, registration: &RootArc<OwnedRoot>) {
        if self.header == registration.header && matches!(self.owner, Owner::Edge(_)) {
            self.owner = Owner::Edge(Weak::new());
        }
    }
}

impl<T> Drop for Gc<T> {
    fn drop(&mut self) {
        if let Owner::Edge(weak) = &self.owner
            && let Some(gc) = weak.upgrade()
        {
            // SATB pre-write deletion barrier if a heap edge is overwritten/dropped during marking.
            gc.satb_record_if_active(self.header);
        }
    }
}

impl<T> Clone for Gc<T> {
    #[inline]
    fn clone(&self) -> Self {
        self.rooted_clone()
    }
}

impl<T> Deref for Gc<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &Self::Target {
        // SAFETY: `self` keeps the managed allocation alive via root or traced parent.
        unsafe { self.ptr.as_ref() }
    }
}

impl<T> AsRef<T> for Gc<T> {
    #[inline]
    fn as_ref(&self) -> &T {
        self
    }
}

impl<T> Borrow<T> for Gc<T> {
    #[inline]
    fn borrow(&self) -> &T {
        self
    }
}

// SAFETY: `Gc<T>` traces its target header and demotes/re-roots cleanly on `unroot`/`root`.
unsafe impl<T: Trace> Trace for Gc<T> {
    fn trace(&self, collector: &GarbageCollector) {
        collector.mark_header_if_same_heap(self.header, &self.owner_collector_ptr());
    }

    fn root(&mut self) {
        if matches!(self.owner, Owner::Edge(_)) {
            *self = self.rooted_clone();
        }
    }

    unsafe fn unroot(&mut self, owner: crate::TraceOwner<'_>) {
        if let Owner::Root(root) = &self.owner
            && let Some(owner_gc) = owner.collector().upgrade()
            && std::ptr::eq(Arc::as_ptr(&root.collector), Arc::as_ptr(&owner_gc))
        {
            // Shade child before releasing root if marking is active, and mark parent's card!
            owner_gc.satb_record_if_active(self.header);
            let weak = Arc::downgrade(&root.collector);
            self.owner = Owner::Edge(weak);
        }
    }

    fn edges_rooted_before_unroot(&self) -> bool {
        matches!(self.owner, Owner::Root(_))
    }
}

impl<T> Gc<T> {
    #[inline]
    fn owner_collector_ptr(&self) -> *const GarbageCollector {
        match &self.owner {
            Owner::Root(root) => Arc::as_ptr(&root.collector),
            Owner::Edge(weak) => weak.as_ptr(),
        }
    }
}

impl<T: PartialEq> PartialEq for Gc<T> {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

impl<T: Eq> Eq for Gc<T> {}

impl<T: PartialOrd> PartialOrd for Gc<T> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        (**self).partial_cmp(&**other)
    }
}

impl<T: Ord> Ord for Gc<T> {
    fn cmp(&self, other: &Self) -> Ordering {
        (**self).cmp(&**other)
    }
}

impl<T: Hash> Hash for Gc<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (**self).hash(state);
    }
}

impl<T: fmt::Debug> fmt::Debug for Gc<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (**self).fmt(f)
    }
}

impl<T: fmt::Display> fmt::Display for Gc<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (**self).fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FinVal(u32);
    // SAFETY: `FinVal` contains no GC pointers.
    unsafe impl Trace for FinVal {
        fn trace(&self, _collector: &GarbageCollector) {}
    }
    impl Finalize for FinVal {
        fn finalize(&self) {}
    }

    #[test]
    fn gc_pointer_conversions_traits_unrooted_and_edge_cloning() {
        let gc = GarbageCollector::new();
        let a = Gc::new(&gc, 10u32).into_rooted();
        let b = Gc::new(&gc, 20u32).into_rooted();

        // Debug on OwnedRoot (via Owner::Root).
        if let Owner::Root(root) = &a.owner {
            assert!(format!("{root:?}").contains("OwnedRoot"));
        }

        // Null header id helper.
        assert_eq!(
            Gc::<u32>::read_or_init_header_id(std::ptr::null_mut()),
            ObjectId::from_i64(0)
        );

        // Traits: PartialOrd, Ord, Debug, Display, AsRef, edges_rooted_before_unroot, write_barrier.
        assert_eq!(a.partial_cmp(&b), Some(Ordering::Less));
        assert_eq!(b.cmp(&a), Ordering::Greater);
        assert_eq!(format!("{a:?}"), "10");
        assert_eq!(format!("{b}"), "20");
        assert_eq!(*a.as_ref(), 10);
        assert!(a.edges_rooted_before_unroot());
        a.write_barrier(&gc);

        // Error paths on null handles / raw pointers / addresses.
        assert!(Gc::<u32>::from_handle_rooted(&gc, 0).is_err());
        // SAFETY: null pointer returns InvalidPointer error.
        assert!(unsafe { Gc::<u32>::from_raw(std::ptr::null()) }.is_err());
        // SAFETY: zero i64 returns InvalidPointer error.
        assert!(unsafe { Gc::<u32>::from_raw_i64(0) }.is_err());
        assert!(Gc::<u32>::from_raw_rooted(&gc, 0).is_err());

        // as_handle_i64 + from_handle_rooted round-trip.
        let handle = a.as_handle_i64();
        let recovered = Gc::<u32>::from_handle_rooted(&gc, handle).expect("handle recovery");
        assert_eq!(*recovered, 10);

        // Raw Weak::new() edge via from_raw: clone, try_rooted_clone, get_mut_unchecked.
        // SAFETY: `a` remains rooted and live while `raw_edge` is inspected.
        let mut raw_edge = unsafe { Gc::from_raw(a.as_ptr()) }.expect("from_raw");
        let cloned_edge = raw_edge.clone();
        assert_eq!(*cloned_edge, 10);
        let try_cloned = raw_edge.try_rooted_clone().expect("try_rooted_clone");
        assert_eq!(*try_cloned, 10);
        // SAFETY: exclusive mutation of a copy primitive in a single-threaded test.
        unsafe {
            *raw_edge.get_mut_unchecked() = 15;
        }
        assert_eq!(*a, 15);

        // new_unrooted and with_collector_unrooted + as_root.
        // SAFETY: single-threaded test with no collection before rooting via `as_root`.
        let unrooted1 = unsafe { Gc::new_unrooted(&gc, 111u32) };
        let rooted1 = unrooted1.as_root(&gc).expect("as_root 1").into_rooted();
        assert_eq!(*rooted1, 111);
        // SAFETY: single-threaded test with no collection before rooting via `as_root`.
        let unrooted2 = unsafe { Gc::with_collector_unrooted(&gc, 222u32) };
        let rooted2 = unrooted2.as_root(&gc).expect("as_root 2").into_rooted();
        assert_eq!(*rooted2, 222);

        // Guard whose inner Gc was replaced via DerefMut hits `with_registration` replacement branch.
        let mut g_guard = Gc::new(&gc, 300u32);
        *g_guard = unrooted1;
        let replaced_rooted = g_guard.into_rooted();
        assert_eq!(*replaced_rooted, 111);

        // Exercise wrong-collector `as_root`, wrong-type `from_handle_rooted`/`from_raw_rooted`,
        // `write_barrier`, `with_collector_and_finalizer`, `with_collector_and_finalizer_unrooted`,
        // and `try_rooted_clone` on an expired edge + dropped collector edge.
        let other_gc =
            GarbageCollector::with_config(crate::Configuration::builder().threads(0).build());
        assert!(a.as_root(&other_gc).is_err());
        assert!(Gc::<u64>::from_handle_rooted(&gc, handle).is_err());
        assert!(Gc::<u64>::from_raw_rooted(&gc, a.as_ptr_i64()).is_err());
        assert!(Gc::<u32>::from_raw_rooted(&gc, 0x1000).is_err());
        a.write_barrier(&gc);

        let fin1 = Gc::with_collector_and_finalizer(&gc, FinVal(1));
        assert_eq!(fin1.0, 1);
        // SAFETY: immediately rooted via `as_root` in single-threaded test.
        let fin2_unrooted = unsafe { Gc::with_collector_and_finalizer_unrooted(&gc, FinVal(2)) };
        let fin2 = fin2_unrooted.as_root(&gc).expect("root fin2");
        assert_eq!(fin2.0, 2);

        // Edge whose target object is collected fails `try_rooted_clone` and `as_root`.
        let mut doomed = Gc::new(&gc, 999u32).into_rooted();
        // SAFETY: intentionally creating a dangling edge to test rejection after collection.
        unsafe {
            doomed.unroot();
        }
        gc.collect_full().expect("reclaim doomed");
        assert!(doomed.try_rooted_clone().is_err());
        assert!(doomed.as_root(&gc).is_err());

        // Edge whose collector has been dropped fails `try_rooted_clone`.
        let dropped_edge = {
            let tmp_gc =
                GarbageCollector::with_config(crate::Configuration::builder().threads(0).build());
            let mut tmp_val = Gc::new(&tmp_gc, 77u32).into_rooted();
            // SAFETY: testing dropped-collector detection on unrooted edge.
            unsafe {
                tmp_val.unroot();
            }
            tmp_val
        };
        assert!(dropped_edge.try_rooted_clone().is_err());
    }

    #[test]
    fn gc_try_new_async_recovers_after_oom_via_async_collection() {
        let config = crate::Configuration::builder()
            .threads(0)
            .allocation_threshold(usize::MAX)
            .max_heap_bytes(256 * 1024)
            .build();
        let gc = GarbageCollector::with_config(config);
        // Fill the heap with uncollected garbage (threads=0, threshold=MAX) so the initial
        // `allocate_rust_guard_once` hits `Err(OutOfMemory)` and falls through to `make_room_async`.
        let mut garbage = Vec::new();
        for _ in 0..8 {
            if let Ok(g) = Gc::try_new(&gc, vec![0u8; 48 * 1024]) {
                garbage.push(g);
            }
        }
        drop(garbage);

        // Simple noop-waker poll loop for `Gc::try_new_async` (no tokio dev-dep needed).
        let mut fut = std::pin::pin!(Gc::try_new_async(&gc, vec![7u8; 64 * 1024]));
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        let guard = loop {
            match fut.as_mut().poll(&mut cx) {
                std::task::Poll::Ready(res) => break res.expect("async alloc"),
                std::task::Poll::Pending => {
                    std::thread::yield_now();
                }
            }
        };
        assert_eq!(guard.len(), 64 * 1024);

        // Single allocation exceeding max_heap_bytes returns Err(OutOfMemory) after async recovery.
        let mut oom_fut = std::pin::pin!(Gc::try_new_async(&gc, vec![0u8; 512 * 1024]));
        let oom_res = loop {
            match oom_fut.as_mut().poll(&mut cx) {
                std::task::Poll::Ready(res) => break res,
                std::task::Poll::Pending => std::thread::yield_now(),
            }
        };
        assert!(oom_res.is_err());
    }
}
