//! Flat Immix-backed Java objects and arrays (`GcObject`, `FlatObjectView`, `FlatReference`).
//!
//! Every live Java instance or array resides directly inside `ristretto_gc`'s 64 KiB Immix
//! blocks or coalescing LOS with a 16-byte `ObjectHeader` followed immediately by packed
//! aligned fields or inline array elements — zero `RwLock`, zero `HeapBuffer`, zero `ArrayElements`.

#![expect(
    unsafe_code,
    reason = "flat Immix object/array views perform audited pointer and atomic field/element access"
)]
#![expect(
    clippy::cast_ptr_alignment,
    reason = "Immix ObjectHeader and packed field/array offsets are naturally aligned"
)]

mod array_ops;
mod borrowed;
mod object_view;
mod raw_ops;
mod reference_view;
mod wrappers;

pub use array_ops::{flat_arraycopy_prim_raw, flat_arraycopy_ref_raw};
pub use borrowed::{BorrowedObject, BorrowedReturn, BorrowedValue, PinnedGcObject};
pub use object_view::FlatObjectView;
pub(crate) use object_view::resolve_instance_field_slot;
pub use raw_ops::{
    AtomicPrimitiveElement, FastArrayAccess, FastRefStore, MAX_ARRAY_LENGTH, RawFieldValue,
    flat_array_alloc_size, flat_array_length_raw, flat_header_class, flat_header_class_ref,
    flat_heap_ref_class_name, flat_read_byte_elem_raw, flat_read_field_ordered,
    flat_read_field_raw, flat_read_prim_elem_raw, flat_read_ref_elem, flat_read_ref_elem_checked,
    flat_read_ref_elem_ordered, flat_try_write_ref_elem_fast, flat_write_byte_elem_raw,
    flat_write_field_ordered, flat_write_field_raw, flat_write_prim_elem_raw, flat_write_ref_elem,
    flat_write_ref_elem_ordered, primitive_array_class_name, primitive_array_element_size,
    primitive_array_type_info,
};
pub(crate) use reference_view::values_equal_with_visited;
pub use reference_view::{FlatReference, FlatReferenceMut};
pub use wrappers::{
    ClassHeapValue, FlatGuard, FlatObjectArray, FlatRefArrayWriteGuard, FlatSliceMut, FlatSliceRef,
    GcObjectWeak,
};

use crate::Error::InvalidValueType;
use crate::{Class, Result, Value};
use ristretto_classfile::BaseType;
use ristretto_gc::{
    FlatObjectKind, GarbageCollector, GlobalRootSlot, HeapRef, IS_REFERENCE_BIT, ObjectHeader,
    ObjectId, TYPE_ID_BOOLEAN_ARRAY, TYPE_ID_BYTE_ARRAY, TYPE_ID_CHAR_ARRAY, TYPE_ID_DOUBLE_ARRAY,
    TYPE_ID_FLOAT_ARRAY, TYPE_ID_INT_ARRAY, TYPE_ID_LONG_ARRAY, TYPE_ID_SHORT_ARRAY,
};
use std::fmt::{self, Debug, Display};
use std::marker::PhantomData;
use std::mem::ManuallyDrop;
use std::sync::{Arc, Weak};
use wrappers::write_ref_elem_with_foreign;

/// A rooted handle to a flat Immix-allocated Java instance or array.
///
/// Safe to store in [`Value`], static fields, host Rust structs, and across Tokio `.await`
/// points. Interpreter locals and operand stacks store raw `Copy` [`HeapRef`] instead so
/// `aload`/`astore`/`dup` perform zero atomic operations.
pub struct GcObject {
    header: *mut ObjectHeader,
    collector: Arc<GarbageCollector>,
    root_slot: GlobalRootSlot,
}

// SAFETY: `GcObject` holds a rooted `ObjectHeader` inside a thread-safe `GarbageCollector`.
unsafe impl Send for GcObject {}
// SAFETY: all mutations through `GcObject` use JMM atomics and collector write barriers.
unsafe impl Sync for GcObject {}

impl Clone for GcObject {
    #[inline]
    fn clone(&self) -> Self {
        self.rooted_clone()
    }
}

impl Drop for GcObject {
    #[inline]
    fn drop(&mut self) {
        self.collector
            .unroot_flat_header(self.root_slot, self.header);
    }
}

impl Debug for GcObject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.as_reference() {
            Ok(reference) => Debug::fmt(&reference, f),
            Err(_) => write!(f, "GcObject({:#x})", self.header.addr()),
        }
    }
}

impl Display for GcObject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.as_reference() {
            Ok(reference) => Display::fmt(&reference, f),
            Err(_) => write!(f, "Object({:#x})", self.header.addr()),
        }
    }
}

impl GcObject {
    /// Wraps a live flat `ObjectHeader` with a newly registered global root.
    #[inline]
    #[must_use]
    pub fn from_live_header_rooted(gc: &Arc<GarbageCollector>, header: *mut ObjectHeader) -> Self {
        let root_slot = gc.root_flat_header(header);
        Self {
            header,
            collector: Arc::clone(gc),
            root_slot,
        }
    }

    /// Wraps an optional live [`HeapRef`] into a rooted `Option<GcObject>`.
    #[inline]
    #[must_use]
    pub fn from_heap_ref_rooted(gc: &Arc<GarbageCollector>, href: HeapRef) -> Option<Self> {
        if href.is_null() {
            None
        } else {
            Some(Self::from_live_header_rooted(gc, href.0))
        }
    }

    /// Takes ownership of an already-registered `(header, root_slot)` pair.
    #[inline]
    #[must_use]
    pub fn from_owned_root(
        gc: &Arc<GarbageCollector>,
        header: *mut ObjectHeader,
        root_slot: GlobalRootSlot,
    ) -> Self {
        Self {
            header,
            collector: Arc::clone(gc),
            root_slot,
        }
    }

    /// Attempts to wrap a raw `ObjectHeader` address into a rooted [`GcObject`] belonging to `gc`.
    ///
    /// Returns `None` if `address` is null or does not refer to a currently live flat JVM object
    /// or array in `gc`.
    #[inline]
    #[must_use]
    pub fn try_from_raw_address(gc: &Arc<GarbageCollector>, address: usize) -> Option<Self> {
        let (header, root_slot) = gc.try_root_live_flat_header(address)?;
        Some(Self::from_owned_root(gc, header, root_slot))
    }

    /// Consumes this handle without unrooting it, returning its raw `(header, root_slot)` pair
    /// (for zero-overhead transfer into `ActiveFrame` pinned roots).
    #[inline]
    #[must_use]
    pub fn into_raw_root(self) -> (*mut ObjectHeader, GlobalRootSlot) {
        let mut this = ManuallyDrop::new(self);
        let header = this.header;
        let root_slot = this.root_slot;
        // SAFETY: `this` is wrapped in `ManuallyDrop` so `GcObject::drop` does not unroot
        // `root_slot`; dropping `collector` releases this handle's strong `Arc` refcount.
        unsafe {
            std::ptr::drop_in_place(&raw mut this.collector);
        }
        (header, root_slot)
    }

    /// Allocates a new zero-initialized flat Java class instance synchronously.
    ///
    /// # Errors
    /// Returns an error if layout inspection or managed allocation fails.
    pub fn try_new_instance(gc: &Arc<GarbageCollector>, class: &Arc<Class>) -> Result<Self> {
        let layout = class.instance_layout()?;
        if layout.reference_kind.is_some() {
            let _ = class.conditional_referent_slot(&layout.fields)?;
        }
        let size = layout.instance_size as usize;
        let extra_flags = if layout.reference_kind.is_some() {
            IS_REFERENCE_BIT
        } else {
            0
        };
        drop(layout);
        let type_id = class.gc_type_id(gc)?;
        let (header, root_slot) = gc.alloc_flat_zeroed_rooted(size, type_id, 0, extra_flags)?;
        #[cfg(target_family = "wasm")]
        gc.step();
        Ok(Self::from_owned_root(gc, header, root_slot))
    }

    /// Asynchronously allocates a new zero-initialized flat Java class instance, awaiting
    /// collection recovery rather than running synchronous recovery inline.
    ///
    /// # Errors
    /// Returns an error if layout inspection or managed allocation fails.
    pub async fn try_new_instance_async(
        gc: &Arc<GarbageCollector>,
        class: &Arc<Class>,
    ) -> Result<Self> {
        let (size, extra_flags) = {
            let layout = class.instance_layout()?;
            if layout.reference_kind.is_some() {
                let _ = class.conditional_referent_slot(&layout.fields)?;
            }
            (
                layout.instance_size as usize,
                if layout.reference_kind.is_some() {
                    IS_REFERENCE_BIT
                } else {
                    0
                },
            )
        };
        let type_id = class.gc_type_id(gc)?;
        let (header, root_slot) = gc
            .alloc_flat_zeroed_rooted_async(size, type_id, 0, extra_flags)
            .await?;
        #[cfg(target_family = "wasm")]
        gc.step();
        Ok(Self::from_owned_root(gc, header, root_slot))
    }

    /// Allocates a new zero-initialized flat primitive array synchronously.
    ///
    /// # Errors
    /// Returns an error if size overflows or managed allocation fails.
    pub fn try_new_primitive_array(
        gc: &Arc<GarbageCollector>,
        base_type: &BaseType,
        len: usize,
    ) -> Result<Self> {
        let (type_id, elem_size) = primitive_array_type_info(base_type);
        let (total_size, aux) = flat_array_alloc_size(len, elem_size)?;
        let (header, root_slot) = gc.alloc_flat_zeroed_rooted(total_size, type_id, aux, 0)?;
        #[cfg(target_family = "wasm")]
        gc.step();
        Ok(Self::from_owned_root(gc, header, root_slot))
    }

    /// Asynchronously allocates a new zero-initialized flat primitive array.
    ///
    /// # Errors
    /// Returns an error if size overflows or managed allocation fails.
    pub async fn try_new_primitive_array_async(
        gc: &Arc<GarbageCollector>,
        base_type: &BaseType,
        len: usize,
    ) -> Result<Self> {
        let (type_id, elem_size) = primitive_array_type_info(base_type);
        let (total_size, aux) = flat_array_alloc_size(len, elem_size)?;
        let (header, root_slot) = gc
            .alloc_flat_zeroed_rooted_async(total_size, type_id, aux, 0)
            .await?;
        let obj = Self::from_owned_root(gc, header, root_slot);
        let mut remaining_yields = total_size / (64 * 1024);
        if remaining_yields > 0 {
            std::future::poll_fn(|cx| {
                if remaining_yields == 0 {
                    std::task::Poll::Ready(())
                } else {
                    remaining_yields -= 1;
                    cx.waker().wake_by_ref();
                    std::task::Poll::Pending
                }
            })
            .await;
        }
        #[cfg(target_family = "wasm")]
        gc.step();
        Ok(obj)
    }

    /// Allocates a flat primitive array and copies `data` directly into its inline payload.
    ///
    /// # Errors
    /// Returns an error if size overflows or managed allocation fails.
    pub fn try_from_primitive_slice<T: Copy>(
        gc: &Arc<GarbageCollector>,
        type_id: u32,
        data: &[T],
    ) -> Result<Self> {
        let (total_size, aux) = flat_array_alloc_size(data.len(), size_of::<T>())?;
        let (header, root_slot) = gc.alloc_flat_zeroed_rooted(total_size, type_id, aux, 0)?;
        if !data.is_empty() {
            // SAFETY: inline payload has `data.len() * size_of::<T>()` aligned bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    data.as_ptr(),
                    ObjectHeader::payload_ptr(header).cast::<T>(),
                    data.len(),
                );
            }
        }
        #[cfg(target_family = "wasm")]
        gc.step();
        Ok(Self::from_owned_root(gc, header, root_slot))
    }

    /// Asynchronously allocates a flat primitive array and copies `data` into its inline payload.
    ///
    /// # Errors
    /// Returns an error if size overflows or managed allocation fails.
    pub async fn try_from_primitive_slice_async<T: Copy>(
        gc: &Arc<GarbageCollector>,
        type_id: u32,
        data: &[T],
    ) -> Result<Self> {
        let (total_size, aux) = flat_array_alloc_size(data.len(), size_of::<T>())?;
        let (header, root_slot) = gc
            .alloc_flat_zeroed_rooted_async(total_size, type_id, aux, 0)
            .await?;
        if !data.is_empty() {
            // SAFETY: inline payload has `data.len() * size_of::<T>()` aligned bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    data.as_ptr(),
                    ObjectHeader::payload_ptr(header).cast::<T>(),
                    data.len(),
                );
            }
        }
        #[cfg(target_family = "wasm")]
        gc.step();
        Ok(Self::from_owned_root(gc, header, root_slot))
    }

    /// Asynchronously allocates a flat primitive array of `len` elements and populates it in
    /// 64 KiB cooperative batches via `fill`.
    ///
    /// # Errors
    /// Returns an error if size overflows, managed allocation fails, or `fill` fails.
    pub async fn try_from_primitive_iter_async<T: Copy + Send>(
        gc: &Arc<GarbageCollector>,
        type_id: u32,
        len: usize,
        mut fill: impl FnMut(usize) -> Result<T>,
    ) -> Result<Self> {
        let Some(elem_size) = primitive_array_element_size(type_id) else {
            return Err(InvalidValueType(format!(
                "Invalid primitive array type_id {type_id}"
            )));
        };
        if elem_size != size_of::<T>() {
            return Err(InvalidValueType(format!(
                "Element width mismatch for primitive array type_id {type_id}"
            )));
        }
        let (total_size, aux) = flat_array_alloc_size(len, elem_size)?;
        let (header, root_slot) = gc
            .alloc_flat_zeroed_rooted_async(total_size, type_id, aux, 0)
            .await?;
        let obj = Self::from_owned_root(gc, header, root_slot);
        let batch_elems = (64 * 1024 / elem_size).max(1);
        let mut idx = 0;
        while idx < len {
            let end = (idx + batch_elems).min(len);
            for i in idx..end {
                let value = fill(i)?;
                // SAFETY: `obj` roots the flat array, `i < len`, and `elem_size == size_of::<T>()`.
                unsafe {
                    ObjectHeader::payload_ptr(obj.header)
                        .cast::<T>()
                        .add(i)
                        .write(value);
                }
            }
            idx = end;
            if idx < len {
                let mut yielded = false;
                std::future::poll_fn(|cx| {
                    if std::mem::replace(&mut yielded, true) {
                        std::task::Poll::Ready(())
                    } else {
                        cx.waker().wake_by_ref();
                        std::task::Poll::Pending
                    }
                })
                .await;
            }
        }
        #[cfg(target_family = "wasm")]
        gc.step();
        Ok(obj)
    }

    /// Allocates a new all-null flat reference array synchronously.
    ///
    /// # Errors
    /// Returns an error if size overflows or managed allocation fails.
    pub fn try_new_reference_array(
        gc: &Arc<GarbageCollector>,
        class: &Arc<Class>,
        len: usize,
    ) -> Result<Self> {
        let type_id = class.gc_type_id(gc)?;
        let (total_size, aux) = flat_array_alloc_size(len, size_of::<HeapRef>())?;
        let (header, root_slot) = gc.alloc_flat_zeroed_rooted(total_size, type_id, aux, 0)?;
        #[cfg(target_family = "wasm")]
        gc.step();
        Ok(Self::from_owned_root(gc, header, root_slot))
    }

    /// Asynchronously allocates a new all-null flat reference array.
    ///
    /// # Errors
    /// Returns an error if size overflows or managed allocation fails.
    pub async fn try_new_reference_array_async(
        gc: &Arc<GarbageCollector>,
        class: &Arc<Class>,
        len: usize,
    ) -> Result<Self> {
        let type_id = class.gc_type_id(gc)?;
        let (total_size, aux) = flat_array_alloc_size(len, size_of::<HeapRef>())?;
        let (header, root_slot) = gc
            .alloc_flat_zeroed_rooted_async(total_size, type_id, aux, 0)
            .await?;
        let obj = Self::from_owned_root(gc, header, root_slot);
        let mut remaining_yields = total_size / (64 * 1024);
        if remaining_yields > 0 {
            std::future::poll_fn(|cx| {
                if remaining_yields == 0 {
                    std::task::Poll::Ready(())
                } else {
                    remaining_yields -= 1;
                    cx.waker().wake_by_ref();
                    std::task::Poll::Pending
                }
            })
            .await;
        }
        #[cfg(target_family = "wasm")]
        gc.step();
        Ok(obj)
    }

    /// Allocates a flat reference array populated from `values`.
    ///
    /// # Errors
    /// Returns an error if any element is not an object reference or allocation fails.
    pub fn try_from_reference_values(
        gc: &Arc<GarbageCollector>,
        class: &Arc<Class>,
        values: &[Value],
    ) -> Result<Self> {
        let array = Self::try_new_reference_array(gc, class, values.len())?;
        for (idx, value) in values.iter().enumerate() {
            let Value::Object(opt) = value else {
                return Err(InvalidValueType(
                    "Reference array element must be an object".to_owned(),
                ));
            };
            // SAFETY: `array` is rooted and `idx < values.len()`.
            unsafe {
                write_ref_elem_with_foreign(gc, array.header, idx, opt.as_ref());
            }
        }
        Ok(array)
    }

    /// Asynchronously allocates a flat reference array populated from `values`.
    ///
    /// # Errors
    /// Returns an error if any element is not an object reference or allocation fails.
    pub async fn try_from_reference_values_async(
        gc: &Arc<GarbageCollector>,
        class: &Arc<Class>,
        values: &[Value],
    ) -> Result<Self> {
        let array = Self::try_new_reference_array_async(gc, class, values.len()).await?;
        for (idx, value) in values.iter().enumerate() {
            let Value::Object(opt) = value else {
                return Err(InvalidValueType(
                    "Reference array element must be an object".to_owned(),
                ));
            };
            // SAFETY: `array` is rooted and `idx < values.len()`.
            unsafe {
                write_ref_elem_with_foreign(gc, array.header, idx, opt.as_ref());
            }
        }
        Ok(array)
    }

    /// Asynchronously shallow-clones this flat Java object or array directly inside Immix memory.
    ///
    /// # Errors
    /// Returns an error if the collector is unavailable or heap memory is exhausted.
    pub async fn try_clone_async(&self) -> Result<Self> {
        // SAFETY: `self` keeps `self.collector` alive and `self.header` rooted across the clone.
        let (dst, slot) = unsafe {
            self.collector
                .alloc_flat_clone_rooted_async(self.heap_ref())
                .await?
        };
        #[cfg(target_family = "wasm")]
        self.collector.step();
        Ok(Self::from_owned_root(&self.collector, dst, slot))
    }

    /// Creates a new independently rooted handle pointing to the same flat Immix object.
    #[inline]
    #[must_use]
    pub fn rooted_clone(&self) -> Self {
        let root_slot = self.collector.root_flat_header(self.header);
        Self {
            header: self.header,
            collector: Arc::clone(&self.collector),
            root_slot,
        }
    }

    /// Raw pointer to the 16-byte `ObjectHeader` in the Immix heap.
    #[inline]
    #[must_use]
    pub const fn header_ptr(&self) -> *mut ObjectHeader {
        self.header
    }

    /// Unrooted `Copy` [`HeapRef`] pointing to this object's `ObjectHeader`.
    #[inline]
    #[must_use]
    pub const fn heap_ref(&self) -> HeapRef {
        HeapRef(self.header)
    }

    /// Weak handle to the owning [`GarbageCollector`].
    #[inline]
    #[must_use]
    pub fn collector(&self) -> Weak<GarbageCollector> {
        Arc::downgrade(&self.collector)
    }

    /// Returns true if `self` and `other` point to the exact same Java object identity.
    #[inline]
    #[must_use]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        self.header == other.header
    }

    /// Returns true if this object was allocated in `gc`.
    #[inline]
    #[must_use]
    pub fn belongs_to(&self, gc: &Arc<GarbageCollector>) -> bool {
        Arc::ptr_eq(&self.collector, gc)
    }

    /// Creates a host-side weak witness pointing to this flat Immix object.
    #[inline]
    #[must_use]
    pub fn downgrade(&self) -> GcObjectWeak {
        // SAFETY: `self` keeps `self.header` rooted and live in `self.collector`.
        let inner = unsafe {
            ristretto_gc::FlatWeak::new(
                Arc::downgrade(&self.collector),
                self.header,
                ristretto_gc::ReferenceKind::Weak,
            )
        };
        GcObjectWeak { inner }
    }

    /// Stable 48-bit [`ObjectId`] stored inline inside `ObjectHeader::mark_word`.
    #[inline]
    #[must_use]
    pub fn identity(&self) -> ObjectId {
        // SAFETY: `self` keeps `self.collector` alive and `self.header` rooted.
        unsafe { self.collector.flat_object_identity(self.header) }
    }

    /// Registers this object in the cold numeric handle table and returns its stable `i64` handle.
    #[must_use]
    pub fn as_handle_i64(&self) -> i64 {
        // SAFETY: `self` keeps `self.collector` alive and `self.header` rooted.
        unsafe { self.collector.register_flat_handle(self.header) }
    }

    /// Resolves a numeric handle created by [`Self::as_handle_i64`] back into a rooted `GcObject`.
    #[must_use]
    pub fn from_handle_rooted(gc: &Arc<GarbageCollector>, handle: i64) -> Option<Self> {
        let (header, root_slot) = gc.lookup_flat_handle(handle)?;
        Some(Self::from_owned_root(gc, header, root_slot))
    }

    /// Object's Immix `TypeTable` ID (`1..=8` for primitive arrays, `>= 9` for classes & ref arrays).
    #[inline]
    #[must_use]
    pub fn type_id(&self) -> u32 {
        // SAFETY: `self` keeps `self.collector` alive and `self.header` rooted.
        unsafe { (&*self.header).type_id }
    }

    /// Array length (`ObjectHeader::aux`) for arrays, `0` for class instances.
    #[inline]
    #[must_use]
    pub fn array_length(&self) -> usize {
        // SAFETY: `self` keeps `self.collector` alive and `self.header` rooted.
        unsafe { (&*self.header).aux as usize }
    }

    /// Stable identity hash code for `java.lang.Object.hashCode()`.
    #[inline]
    #[must_use]
    #[expect(clippy::cast_possible_truncation, reason = "Java hashCode is 32-bit")]
    pub fn hash_code(&self) -> usize {
        self.identity().to_i64().cast_unsigned() as usize
    }

    /// Attempts to ensure a raw `ObjectHeader`'s monitor header state is inflated
    /// (`INFLATED_LOCK_BIT`).
    ///
    /// - If already inflated (`10`), returns `true`.
    /// - If unlocked (`00`), atomically transitions `00 -> 10` and returns `true`.
    /// - If thin-locked by another thread (`01`), marks contended (`01 -> 11`) and returns `false`.
    /// - If already thin-locked + contended (`11`), returns `false`.
    ///
    /// # Safety
    /// `header` must point to a live, initialized [`ObjectHeader`] that remains valid for the
    /// duration of this call.
    #[inline]
    #[must_use]
    pub unsafe fn try_inflate_header_sync(header: *const ObjectHeader) -> bool {
        use ristretto_gc::header::{
            BIAS_OWNER_MASK, INFLATED_LOCK_BIT, LOCK_MASK, THIN_CONTENDED_BITS, THIN_LOCK_BIT,
        };
        use std::sync::atomic::Ordering;

        // SAFETY: caller guarantees `header` points to a live, initialized `ObjectHeader`.
        let mw = unsafe { &(*header).mark_word };
        let mut word = mw.load(Ordering::Acquire);
        loop {
            match word & LOCK_MASK {
                INFLATED_LOCK_BIT => return true,
                0 => {
                    let next = (word & !(LOCK_MASK | BIAS_OWNER_MASK)) | INFLATED_LOCK_BIT;
                    match mw.compare_exchange_weak(word, next, Ordering::AcqRel, Ordering::Acquire)
                    {
                        Ok(_) => return true,
                        Err(observed) => word = observed,
                    }
                }
                THIN_LOCK_BIT => {
                    // Never transition a biased header (`BIAS_OWNER_MASK != 0`) to
                    // `THIN_CONTENDED_BITS` outside `GarbageCollector::revoke_biased_lock`;
                    // serializing biased `01 -> 11` transitions under `bias_revoke_lock` prevents
                    // revocation ABA.
                    if (word & BIAS_OWNER_MASK) != 0 {
                        return false;
                    }
                    let next = (word & !LOCK_MASK) | THIN_CONTENDED_BITS;
                    match mw.compare_exchange_weak(word, next, Ordering::AcqRel, Ordering::Acquire)
                    {
                        Ok(_) => return false,
                        Err(observed) => word = observed,
                    }
                }
                _ => return false,
            }
        }
    }

    /// Attempts to deflate an uncontended inflated monitor header (`10`) back to unlocked (`00`).
    ///
    /// Caller MUST hold the heavy `Monitor` lock with zero waiters so no other thread can acquire
    /// the heavy monitor concurrently while the header transitions `10 -> 00`. If the header is
    /// not in the inflated (`10`) state, it is left unchanged.
    ///
    /// # Safety
    /// `header` must point to a live, initialized `ObjectHeader`.
    #[inline]
    pub unsafe fn try_deflate_header_sync(header: *mut ObjectHeader) {
        use ristretto_gc::header::{INFLATED_LOCK_BIT, LOCK_MASK};
        use std::sync::atomic::Ordering;

        // SAFETY: caller guarantees `header` points to a live, initialized `ObjectHeader`.
        let mw = unsafe { &(*header).mark_word };
        let mut word = mw.load(Ordering::Relaxed);
        while (word & LOCK_MASK) == INFLATED_LOCK_BIT {
            let next = word & !LOCK_MASK;
            match mw.compare_exchange_weak(word, next, Ordering::Release, Ordering::Relaxed) {
                Ok(_) => return,
                Err(observed) => word = observed,
            }
        }
    }

    /// Attempts to deflate this object's monitor header (`10 -> 00`) while holding its uncontended
    /// heavy `Monitor`.
    #[inline]
    pub fn try_deflate_monitor_sync(&self) {
        // SAFETY: `self` keeps `self.header` rooted and live.
        unsafe { Self::try_deflate_header_sync(self.header) }
    }

    /// Attempts to ensure this object's monitor header state is inflated (`INFLATED_LOCK_BIT`),
    /// returning `(inflated, bias_revoked)`.
    ///
    /// - If already inflated (`10`), returns `(true, false)`.
    /// - If unlocked (`00`), atomically transitions `00 -> 10` and returns `(true, false)`.
    /// - If biased to another thread, revokes the bias via a fence handshake and retries inflation,
    ///   reporting `bias_revoked = true` so callers can prevent deflation/re-biasing ping-pong.
    /// - If thin-locked by another thread (`01`), marks contended (`01 -> 11`) and returns `(false, false)`.
    /// - If already thin-locked + contended (`11`), returns `(false, false)`.
    #[inline]
    #[must_use]
    pub fn try_inflate_monitor_sync_with_revocation(&self) -> (bool, bool) {
        // SAFETY: `self` keeps `self.header` rooted and live.
        if unsafe { Self::try_inflate_header_sync(self.header) } {
            return (true, false);
        }
        #[cfg(not(target_family = "wasm"))]
        if self.is_monitor_biased() {
            // SAFETY: `self` keeps `self.header` rooted and live.
            unsafe {
                let revoked = self.collector.revoke_biased_lock(self.header);
                return (Self::try_inflate_header_sync(self.header), revoked);
            }
        }
        (false, false)
    }

    /// Attempts to ensure this object's monitor header state is inflated (`INFLATED_LOCK_BIT`).
    #[inline]
    #[must_use]
    pub fn try_inflate_monitor_sync(&self) -> bool {
        self.try_inflate_monitor_sync_with_revocation().0
    }

    /// Returns `true` if this object's monitor header is currently biased to a thread
    /// (`(mark_word & BIAS_OWNER_MASK) != 0`).
    #[inline]
    #[must_use]
    pub fn is_monitor_biased(&self) -> bool {
        // SAFETY: `self` keeps `self.header` rooted and live.
        unsafe { (&*self.header).is_monitor_biased() }
    }

    /// Clears any biased-lock owner ID in `mark_word[52..64]` while preserving the active
    /// `LOCK_MASK` (`01`/`11`), `HASH_BIT`, `ID_HASH_MASK`, and GC bits.
    #[inline]
    pub fn clear_monitor_bias(&self) {
        use ristretto_gc::header::BIAS_OWNER_MASK;
        use std::sync::atomic::Ordering;

        // SAFETY: `self` keeps `self.header` rooted and live.
        let mw = unsafe { &(*self.header).mark_word };
        let mut word = mw.load(Ordering::Acquire);
        while (word & BIAS_OWNER_MASK) != 0 {
            let next = word & !BIAS_OWNER_MASK;
            match mw.compare_exchange_weak(word, next, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return,
                Err(observed) => word = observed,
            }
        }
    }

    /// Ensures this object's monitor header state is inflated (`INFLATED_LOCK_BIT`), cooperatively
    /// waiting if another thread currently owns a Fast-JIT thin or biased lock on this object.
    ///
    /// Returns `true` if biased-lock revocation occurred while inflating this monitor.
    pub async fn inflate_monitor_async_with_revocation(&self) -> bool {
        let mut any_revoked = false;
        #[cfg(not(target_family = "wasm"))]
        {
            let mut spin = 0u32;
            loop {
                let (inflated, revoked) = self.try_inflate_monitor_sync_with_revocation();
                any_revoked |= revoked;
                if inflated {
                    return any_revoked;
                }
                if spin < 8 {
                    spin += 1;
                    tokio::task::yield_now().await;
                } else {
                    tokio::time::sleep(std::time::Duration::from_micros(50)).await;
                }
            }
        }
        #[cfg(target_family = "wasm")]
        {
            loop {
                let (inflated, revoked) = self.try_inflate_monitor_sync_with_revocation();
                any_revoked |= revoked;
                if inflated {
                    return any_revoked;
                }
                tokio::task::yield_now().await;
            }
        }
    }

    /// Ensures this object's monitor header state is inflated (`INFLATED_LOCK_BIT`), cooperatively
    /// waiting if another thread currently owns a Fast-JIT thin or biased lock on this object.
    pub async fn inflate_monitor_async(&self) {
        let _ = self.inflate_monitor_async_with_revocation().await;
    }

    /// Atomically publishes the inflated monitor state (`10`) in this object's `mark_word` after
    /// the current thin-lock owner has already acquired the heavy `Monitor`, clearing any
    /// biased-lock owner bits in `mark_word[52..64]` while preserving `HASH_BIT` and `ObjectId`.
    #[inline]
    pub fn mark_monitor_inflated(&self) {
        use ristretto_gc::header::{BIAS_OWNER_MASK, INFLATED_LOCK_BIT, LOCK_MASK};
        use std::sync::atomic::Ordering;

        // SAFETY: `self` keeps `self.header` rooted and live.
        let mw = unsafe { &(*self.header).mark_word };
        let mut word = mw.load(Ordering::Relaxed);
        loop {
            let next = (word & !(LOCK_MASK | BIAS_OWNER_MASK)) | INFLATED_LOCK_BIT;
            match mw.compare_exchange_weak(word, next, Ordering::Release, Ordering::Relaxed) {
                Ok(_) => return,
                Err(observed) => word = observed,
            }
        }
    }

    /// Returns the JVM class name (`[B`, `[Ljava/lang/Object;`, `java/lang/String`, etc.).
    ///
    /// # Errors
    /// Returns an error if the type descriptor is missing.
    #[inline]
    pub fn class_name(&self) -> Result<String> {
        let type_id = self.type_id();
        if let Some(name) = primitive_array_class_name(type_id) {
            return Ok(name.to_owned());
        }
        // SAFETY: `self` keeps `self.collector` alive and `self.header` rooted.
        let class = unsafe { flat_header_class_ref(&self.collector, self.header) }
            .ok_or_else(|| InvalidValueType(format!("Unknown flat type id {type_id}")))?;
        Ok(class.name().to_owned())
    }

    /// Returns the `Arc<Class>` for a Java class instance or reference array.
    ///
    /// # Errors
    /// Returns an error if this is a primitive array.
    #[inline]
    pub fn object_class(&self) -> Result<Arc<Class>> {
        // SAFETY: `self` keeps `self.collector` alive and `self.header` rooted.
        unsafe { flat_header_class(&self.collector, self.header) }.ok_or_else(|| {
            InvalidValueType("Expected class instance or reference array".to_owned())
        })
    }

    /// Returns `true` if this flat heap object is a reference array (`FlatObjectKind::ReferenceArray`).
    #[inline]
    #[must_use]
    pub fn is_reference_array(&self) -> bool {
        let type_id = self.type_id();
        type_id > TYPE_ID_DOUBLE_ARRAY
            && self
                .collector
                .types()
                .get(type_id)
                .is_some_and(|desc| desc.kind == FlatObjectKind::ReferenceArray)
    }

    /// Lock-free lookup of this object's cached `java.lang.Class` mirror, if already materialized
    /// on its [`Class`]. Returns `None` for primitive arrays or when the mirror has not been
    /// materialized yet.
    #[inline]
    #[must_use]
    pub fn cached_class_mirror(&self) -> Option<Self> {
        if self.type_id() <= TYPE_ID_DOUBLE_ARRAY {
            return None;
        }
        // SAFETY: `self` keeps `self.collector` alive and `self.header` rooted.
        let class = unsafe { flat_header_class_ref(&self.collector, self.header) }?;
        let mirror_hdr = class.cached_object_header();
        (!mirror_hdr.is_null()).then(|| Self::from_live_header_rooted(&self.collector, mirror_hdr))
    }

    /// Lock-free read view classifying this flat object as a [`FlatReference`].
    ///
    /// # Errors
    /// Returns an error if the type ID is unregistered.
    #[inline]
    pub fn as_reference(&self) -> Result<FlatReference<'_>> {
        let type_id = self.type_id();
        let len = self.array_length();
        let payload = ObjectHeader::payload_ptr(self.header);
        match type_id {
            TYPE_ID_BOOLEAN_ARRAY => {
                // SAFETY: flat boolean array stores `len` inline `i8` values at `payload`.
                Ok(FlatReference::BooleanArray(unsafe {
                    std::slice::from_raw_parts(payload.cast::<i8>(), len)
                }))
            }
            TYPE_ID_BYTE_ARRAY => {
                // SAFETY: flat byte array stores `len` inline `i8` values at `payload`.
                Ok(FlatReference::ByteArray(unsafe {
                    std::slice::from_raw_parts(payload.cast::<i8>(), len)
                }))
            }
            TYPE_ID_CHAR_ARRAY => {
                // SAFETY: flat char array stores `len` inline `u16` values at `payload`.
                Ok(FlatReference::CharArray(unsafe {
                    std::slice::from_raw_parts(payload.cast::<u16>(), len)
                }))
            }
            TYPE_ID_SHORT_ARRAY => {
                // SAFETY: flat short array stores `len` inline `i16` values at `payload`.
                Ok(FlatReference::ShortArray(unsafe {
                    std::slice::from_raw_parts(payload.cast::<i16>(), len)
                }))
            }
            TYPE_ID_INT_ARRAY => {
                // SAFETY: flat int array stores `len` inline `i32` values at `payload`.
                Ok(FlatReference::IntArray(unsafe {
                    std::slice::from_raw_parts(payload.cast::<i32>(), len)
                }))
            }
            TYPE_ID_LONG_ARRAY => {
                // SAFETY: flat long array stores `len` inline `i64` values at `payload`.
                Ok(FlatReference::LongArray(unsafe {
                    std::slice::from_raw_parts(payload.cast::<i64>(), len)
                }))
            }
            TYPE_ID_FLOAT_ARRAY => {
                // SAFETY: flat float array stores `len` inline `f32` values at `payload`.
                Ok(FlatReference::FloatArray(unsafe {
                    std::slice::from_raw_parts(payload.cast::<f32>(), len)
                }))
            }
            TYPE_ID_DOUBLE_ARRAY => {
                // SAFETY: flat double array stores `len` inline `f64` values at `payload`.
                Ok(FlatReference::DoubleArray(unsafe {
                    std::slice::from_raw_parts(payload.cast::<f64>(), len)
                }))
            }
            _ => {
                let desc =
                    self.collector.types().get(type_id).ok_or_else(|| {
                        InvalidValueType(format!("Unknown flat type id {type_id}"))
                    })?;
                let class = desc
                    .klass_owner
                    .as_ref()
                    .and_then(|o| o.clone().downcast::<Class>().ok())
                    .ok_or_else(|| InvalidValueType("Missing class metadata".to_owned()))?;
                match desc.kind {
                    FlatObjectKind::Instance => Ok(FlatReference::Object(FlatObjectView {
                        header: self.header,
                        gc: Arc::clone(&self.collector),
                        class,
                        _marker: PhantomData,
                    })),
                    FlatObjectKind::ReferenceArray => Ok(FlatReference::Array(FlatObjectArray {
                        header: self.header,
                        len,
                        gc: Arc::clone(&self.collector),
                        class,
                        _marker: PhantomData,
                    })),
                    FlatObjectKind::PrimitiveArray { .. } => Err(InvalidValueType(
                        "Unexpected dynamic primitive array".to_owned(),
                    )),
                }
            }
        }
    }

    /// Lock-free mutable view classifying this flat object as a [`FlatReferenceMut`].
    ///
    /// # Errors
    /// Returns an error if the type ID is unregistered.
    #[inline]
    pub fn as_reference_mut(&self) -> Result<FlatReferenceMut<'_>> {
        let type_id = self.type_id();
        let len = self.array_length();
        let payload = ObjectHeader::payload_ptr(self.header);
        match type_id {
            TYPE_ID_BOOLEAN_ARRAY => {
                // SAFETY: flat boolean array stores `len` inline `i8` values at `payload`.
                Ok(FlatReferenceMut::BooleanArray(unsafe {
                    std::slice::from_raw_parts_mut(payload.cast::<i8>(), len)
                }))
            }
            TYPE_ID_BYTE_ARRAY => {
                // SAFETY: flat byte array stores `len` inline `i8` values at `payload`.
                Ok(FlatReferenceMut::ByteArray(unsafe {
                    std::slice::from_raw_parts_mut(payload.cast::<i8>(), len)
                }))
            }
            TYPE_ID_CHAR_ARRAY => {
                // SAFETY: flat char array stores `len` inline `u16` values at `payload`.
                Ok(FlatReferenceMut::CharArray(unsafe {
                    std::slice::from_raw_parts_mut(payload.cast::<u16>(), len)
                }))
            }
            TYPE_ID_SHORT_ARRAY => {
                // SAFETY: flat short array stores `len` inline `i16` values at `payload`.
                Ok(FlatReferenceMut::ShortArray(unsafe {
                    std::slice::from_raw_parts_mut(payload.cast::<i16>(), len)
                }))
            }
            TYPE_ID_INT_ARRAY => {
                // SAFETY: flat int array stores `len` inline `i32` values at `payload`.
                Ok(FlatReferenceMut::IntArray(unsafe {
                    std::slice::from_raw_parts_mut(payload.cast::<i32>(), len)
                }))
            }
            TYPE_ID_LONG_ARRAY => {
                // SAFETY: flat long array stores `len` inline `i64` values at `payload`.
                Ok(FlatReferenceMut::LongArray(unsafe {
                    std::slice::from_raw_parts_mut(payload.cast::<i64>(), len)
                }))
            }
            TYPE_ID_FLOAT_ARRAY => {
                // SAFETY: flat float array stores `len` inline `f32` values at `payload`.
                Ok(FlatReferenceMut::FloatArray(unsafe {
                    std::slice::from_raw_parts_mut(payload.cast::<f32>(), len)
                }))
            }
            TYPE_ID_DOUBLE_ARRAY => {
                // SAFETY: flat double array stores `len` inline `f64` values at `payload`.
                Ok(FlatReferenceMut::DoubleArray(unsafe {
                    std::slice::from_raw_parts_mut(payload.cast::<f64>(), len)
                }))
            }
            _ => {
                let desc =
                    self.collector.types().get(type_id).ok_or_else(|| {
                        InvalidValueType(format!("Unknown flat type id {type_id}"))
                    })?;
                let class = desc
                    .klass_owner
                    .as_ref()
                    .and_then(|o| o.clone().downcast::<Class>().ok())
                    .ok_or_else(|| InvalidValueType("Missing class metadata".to_owned()))?;
                match desc.kind {
                    FlatObjectKind::Instance => Ok(FlatReferenceMut::Object(FlatObjectView {
                        header: self.header,
                        gc: Arc::clone(&self.collector),
                        class,
                        _marker: PhantomData,
                    })),
                    FlatObjectKind::ReferenceArray => {
                        Ok(FlatReferenceMut::Array(FlatObjectArray {
                            header: self.header,
                            len,
                            gc: Arc::clone(&self.collector),
                            class,
                            _marker: PhantomData,
                        }))
                    }
                    FlatObjectKind::PrimitiveArray { .. } => Err(InvalidValueType(
                        "Unexpected dynamic primitive array".to_owned(),
                    )),
                }
            }
        }
    }

    /// Direct zero-lock typed primitive array read slice.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if this object does not match `expected_type_id`.
    #[inline]
    pub fn as_prim_slice<T>(
        &self,
        expected_type_id: u32,
        label: &str,
    ) -> Result<FlatSliceRef<'_, T>> {
        if self.type_id() != expected_type_id {
            return Err(InvalidValueType(format!("Expected {label}")));
        }
        let len = self.array_length();
        // SAFETY: `expected_type_id` matches the inline payload element type `T`.
        let slice = unsafe {
            std::slice::from_raw_parts(ObjectHeader::payload_ptr(self.header).cast::<T>(), len)
        };
        Ok(FlatSliceRef(slice))
    }

    /// Direct zero-lock typed primitive array mutable slice.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if this object does not match `expected_type_id`.
    #[inline]
    pub fn as_prim_slice_mut<T>(
        &self,
        expected_type_id: u32,
        label: &str,
    ) -> Result<FlatSliceMut<'_, T>> {
        if self.type_id() != expected_type_id {
            return Err(InvalidValueType(format!("Expected {label}")));
        }
        let len = self.array_length();
        // SAFETY: `expected_type_id` matches the inline payload element type `T`.
        let slice = unsafe {
            std::slice::from_raw_parts_mut(ObjectHeader::payload_ptr(self.header).cast::<T>(), len)
        };
        Ok(FlatSliceMut(slice))
    }

    /// Direct zero-lock raw byte view over any primitive array.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if this is not a primitive array.
    #[inline]
    pub fn as_bytes(&self) -> Result<FlatSliceRef<'_, u8>> {
        let Some(elem_size) = primitive_array_element_size(self.type_id()) else {
            return Err(InvalidValueType("Expected primitive array".to_owned()));
        };
        let byte_len = self.array_length().saturating_mul(elem_size);
        // SAFETY: inline primitive array payload consists of `byte_len` initialized bytes.
        let slice =
            unsafe { std::slice::from_raw_parts(ObjectHeader::payload_ptr(self.header), byte_len) };
        Ok(FlatSliceRef(slice))
    }

    /// Direct zero-lock mutable raw byte view over any primitive array.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if this is not a primitive array.
    #[inline]
    pub fn as_bytes_mut(&self) -> Result<FlatSliceMut<'_, u8>> {
        let Some(elem_size) = primitive_array_element_size(self.type_id()) else {
            return Err(InvalidValueType("Expected primitive array".to_owned()));
        };
        let byte_len = self.array_length().saturating_mul(elem_size);
        // SAFETY: inline primitive array payload consists of `byte_len` initialized bytes.
        let slice = unsafe {
            std::slice::from_raw_parts_mut(ObjectHeader::payload_ptr(self.header), byte_len)
        };
        Ok(FlatSliceMut(slice))
    }

    /// Returns the raw payload pointer and byte length of a primitive array without creating a
    /// Rust `&[u8]` or `&mut [u8]` reference (for JNI `GetPrimitiveArrayCritical` / pinning).
    ///
    /// # Safety Contract for Callers
    /// - The returned pointer is valid only while this array remains GC-rooted.
    /// - Callers must not dereference the pointer concurrently with `&[u8]` / `&mut [u8]` slice
    ///   views (`as_bytes`, `as_bytes_mut`, `as_primitive_slice`, `as_primitive_slice_mut`).
    /// - Rust-side concurrent reads/writes must use element-width `Ordering::Relaxed` atomics
    ///   (prefer [`Self::atomic_read_primitive_bytes`] / [`Self::atomic_write_primitive_bytes`]).
    ///
    /// # Errors
    /// Returns `InvalidValueType` if this is not a primitive array.
    #[inline]
    pub fn primitive_array_raw_bytes(&self) -> Result<(*mut u8, usize)> {
        let Some(elem_size) = primitive_array_element_size(self.type_id()) else {
            return Err(InvalidValueType("Expected primitive array".to_owned()));
        };
        let byte_len = self.array_length().saturating_mul(elem_size);
        Ok((ObjectHeader::payload_ptr(self.header), byte_len))
    }

    /// Direct zero-lock view over a flat Java class instance.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if this is an array.
    #[inline]
    pub fn as_object_view(&self) -> Result<FlatObjectView<'_>> {
        match self.as_reference()? {
            FlatReference::Object(view) => Ok(view),
            _ => Err(InvalidValueType("Expected object".to_owned())),
        }
    }

    /// Direct zero-lock view over a flat Java reference array.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if this is not a reference array.
    #[inline]
    pub fn as_ref_array(&self) -> Result<FlatObjectArray<'_>> {
        match self.as_reference()? {
            FlatReference::Array(array) => Ok(array),
            _ => Err(InvalidValueType("Expected array".to_owned())),
        }
    }

    /// Compatibility read view returning `(Arc<Class>, Vec<Value>)` for cold intrinsic callers.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if this is not a reference array.
    pub fn as_class_vec_ref(&self) -> Result<(Arc<Class>, Vec<Value>)> {
        let array = self.as_ref_array()?;
        let class = array.class.clone();
        let values = array.to_vec();
        Ok((class, values))
    }

    /// Compatibility mutable guard returning `(Arc<Class>, FlatRefArrayWriteGuard)` that
    /// commits modified elements back into flat Immix storage with write barriers on drop.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if this is not a reference array.
    pub fn as_class_vec_mut(&self) -> Result<(Arc<Class>, FlatRefArrayWriteGuard<'_>)> {
        let array = self.as_ref_array()?;
        let class = array.class.clone();
        let original = array.to_vec();
        let values = original.clone();
        Ok((
            class,
            FlatRefArrayWriteGuard {
                array,
                original,
                values,
            },
        ))
    }
}
