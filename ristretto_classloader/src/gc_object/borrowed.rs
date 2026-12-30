//! Zero-refcount borrowed flat-heap object views for synchronous intrinsic fast paths.

use super::{
    FlatObjectArray, FlatObjectView, FlatReference, FlatReferenceMut, GcObject,
    flat_arraycopy_prim_raw, flat_arraycopy_ref_raw, flat_header_class_ref,
    primitive_array_element_size,
};
use crate::Error::InvalidValueType;
use crate::{Class, FlatFieldKind, Result, Value};
use ristretto_gc::{
    FlatObjectKind, GarbageCollector, HEADER_SIZE, HeapRef, ObjectHeader, ObjectId,
    TYPE_ID_BOOLEAN_ARRAY, TYPE_ID_BYTE_ARRAY, TYPE_ID_CHAR_ARRAY, TYPE_ID_DOUBLE_ARRAY,
    TYPE_ID_FLOAT_ARRAY, TYPE_ID_INT_ARRAY, TYPE_ID_LONG_ARRAY, TYPE_ID_SHORT_ARRAY,
};
use std::fmt::{self, Debug};
use std::marker::PhantomData;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, AtomicPtr, AtomicU8, Ordering};

/// Non-owning, `Copy` view of a live flat Immix object or array already rooted by an active caller
/// frame (`FastShadowFrame`, interpreter `OperandStack`, or owning `GcObject`).
///
/// Avoids `Arc<GarbageCollector>` reference-count updates and `GlobalRoots` registration/removal
/// across synchronous intrinsic calls while tying validity to the caller's borrow lifetime `'a`.
#[derive(Clone, Copy)]
pub struct BorrowedObject<'a> {
    header: *mut ObjectHeader,
    collector: &'a Arc<GarbageCollector>,
}

impl Debug for BorrowedObject<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BorrowedObject({:#x})", self.header.addr())
    }
}

impl<'a> BorrowedObject<'a> {
    /// Borrows a live [`GcObject`] without cloning its `Arc<GarbageCollector>` or root slot.
    #[inline]
    #[must_use]
    pub fn from_gc_object(obj: &'a GcObject) -> Self {
        Self {
            header: obj.header,
            collector: &obj.collector,
        }
    }

    /// Creates a borrowed view from a live, caller-rooted flat `ObjectHeader` pointer.
    ///
    /// # Safety
    /// `header` must be non-null and remain rooted in `collector` for the entire lifetime `'a`.
    #[inline]
    #[must_use]
    pub unsafe fn from_live_header(
        collector: &'a Arc<GarbageCollector>,
        header: *mut ObjectHeader,
    ) -> Self {
        debug_assert!(!header.is_null());
        Self { header, collector }
    }

    /// Creates an optional borrowed view from a live, caller-rooted [`HeapRef`].
    ///
    /// # Safety
    /// If `href` is non-null, its header must remain rooted in `collector` for lifetime `'a`.
    #[inline]
    #[must_use]
    pub unsafe fn from_heap_ref(
        collector: &'a Arc<GarbageCollector>,
        href: HeapRef,
    ) -> Option<Self> {
        if href.is_null() {
            None
        } else {
            // SAFETY: caller upholds non-null liveness for `'a`.
            Some(unsafe { Self::from_live_header(collector, href.0) })
        }
    }

    /// Returns the raw `ObjectHeader` pointer.
    #[inline]
    #[must_use]
    pub const fn header_ptr(self) -> *mut ObjectHeader {
        self.header
    }

    /// Promotes this borrowed reference into an owning rooted [`GcObject`].
    #[inline]
    #[must_use]
    pub fn to_gc_object(self) -> GcObject {
        GcObject::from_live_header_rooted(self.collector, self.header)
    }

    /// Pointer equality check against another borrowed object.
    #[inline]
    #[must_use]
    pub fn ptr_eq(self, other: Self) -> bool {
        self.header == other.header
    }

    /// Flat Immix `type_id` stored in the object header.
    #[inline]
    #[must_use]
    pub fn type_id(self) -> u32 {
        // SAFETY: `self.header` is live for `'a`.
        unsafe { (&*self.header).type_id }
    }

    /// Array length stored in `ObjectHeader::aux`.
    #[inline]
    #[must_use]
    pub fn array_length(self) -> usize {
        // SAFETY: `self.header` is live for `'a`.
        unsafe { (&*self.header).aux as usize }
    }

    /// Returns `true` if this object's monitor header is currently biased to a thread.
    #[inline]
    #[must_use]
    pub fn is_monitor_biased(self) -> bool {
        // SAFETY: `self.header` is live for `'a`.
        unsafe { (&*self.header).is_monitor_biased() }
    }

    /// Returns or lazily initializes the stable 48-bit [`ObjectId`] in `ObjectHeader::mark_word`.
    #[inline]
    #[must_use]
    pub fn identity(self) -> ObjectId {
        // SAFETY: `self.header` is live for `'a`.
        unsafe { self.collector.flat_object_identity(self.header) }
    }

    /// Returns `true` if this flat heap object is a reference array.
    #[inline]
    #[must_use]
    pub fn is_reference_array(self) -> bool {
        let tid = self.type_id();
        tid > TYPE_ID_DOUBLE_ARRAY
            && self
                .collector
                .types()
                .get(tid)
                .is_some_and(|desc| desc.kind == FlatObjectKind::ReferenceArray)
    }

    /// Returns `true` if this object is an instance of `[Ljava/lang/Object;`.
    #[inline]
    #[must_use]
    pub fn is_object_array_class(self) -> bool {
        let tid = self.type_id();
        if tid <= TYPE_ID_DOUBLE_ARRAY {
            return false;
        }
        // SAFETY: `self.header` is live for `'a`.
        unsafe { flat_header_class_ref(self.collector, self.header) }
            .is_some_and(|class| class.name() == "[Ljava/lang/Object;")
    }

    /// Lock-free lookup of this object's permanently-rooted `java.lang.Class` mirror as a
    /// [`BorrowedReturn`] (zero `GlobalRoots` churn). Returns `None` for primitive arrays or
    /// unmaterialized mirrors.
    #[inline]
    #[must_use]
    pub fn cached_class_mirror_return(self) -> Option<BorrowedReturn> {
        let tid = self.type_id();
        if tid <= TYPE_ID_DOUBLE_ARRAY {
            return None;
        }
        // SAFETY: `self.header` is live for `'a`.
        let class = unsafe { flat_header_class_ref(self.collector, self.header) }?;
        let mirror_hdr = class.cached_object_header();
        (!mirror_hdr.is_null()).then_some(BorrowedReturn::PinnedHeader(mirror_hdr))
    }

    /// Lock-free read of `java.lang.ref.Reference.referent` with the SATB read barrier.
    #[inline]
    #[must_use]
    pub fn try_read_referent_fast(self) -> Option<BorrowedReturn> {
        let tid = self.type_id();
        if tid <= TYPE_ID_DOUBLE_ARRAY {
            return None;
        }
        // SAFETY: `self.header` is live for `'a`.
        let class = unsafe { flat_header_class_ref(self.collector, self.header) }?;
        let slot = class
            .java_reference_field_slot(crate::JavaReferenceField::Referent)
            .ok()?;
        let layout = class.instance_layout().ok()?;
        let byte_offset = *layout.slot_offsets.get(slot)?;
        // SAFETY: `byte_offset` is `Reference.referent` inside this live rooted object.
        let raw = unsafe {
            super::flat_read_field_raw(
                self.collector,
                self.header,
                byte_offset,
                FlatFieldKind::Reference,
                false,
                true,
            )
        };
        match raw {
            super::RawFieldValue::Object(href) if href.is_null() => Some(BorrowedReturn::Null),
            super::RawFieldValue::Object(href) => Some(BorrowedReturn::Object(
                GcObject::from_live_header_rooted(self.collector, href.0),
            )),
            _ => None,
        }
    }

    /// Lock-free `java.lang.ref.Reference.refersTo0(Object)` check without resurrecting the referent.
    #[inline]
    #[must_use]
    pub fn try_referent_refers_to_fast(self, target: Option<Self>) -> Option<bool> {
        let tid = self.type_id();
        if tid <= TYPE_ID_DOUBLE_ARRAY {
            return None;
        }
        // SAFETY: `self.header` is live for `'a`.
        let class = unsafe { flat_header_class_ref(self.collector, self.header) }?;
        let slot = class
            .java_reference_field_slot(crate::JavaReferenceField::Referent)
            .ok()?;
        let layout = class.instance_layout().ok()?;
        let byte_offset = *layout.slot_offsets.get(slot)?;
        let candidate = target.map_or(std::ptr::null_mut(), |t| t.header);
        // SAFETY: `byte_offset` is `Reference.referent` inside this live rooted object.
        Some(unsafe {
            self.collector
                .refers_to_barrier(self.header, byte_offset as usize, candidate)
        })
    }

    /// Returns whether this borrowed object's linked class declares a non-empty finalizer, or
    /// `None` if the class layout is not yet linked. Arrays never have finalizers.
    #[inline]
    #[must_use]
    pub fn has_finalizer_fast(self) -> Option<bool> {
        let tid = self.type_id();
        if tid <= TYPE_ID_DOUBLE_ARRAY {
            return Some(false);
        }
        // SAFETY: `self.header` is live for `'a`.
        let class = unsafe { flat_header_class_ref(self.collector, self.header) }?;
        class.has_finalizer_fast()
    }

    /// Non-blocking synchronous shallow clone for arrays and linked non-finalizable `Cloneable`
    /// instances. Returns `None` if `CloneNotSupportedException`, finalizer registration, or async
    /// GC recovery is needed so the caller can fall back to the async `Object.clone()` intrinsic.
    #[inline]
    #[must_use]
    pub fn try_clone_fast(self, finalization_enabled: bool) -> Option<GcObject> {
        let tid = self.type_id();
        if tid > TYPE_ID_DOUBLE_ARRAY {
            let desc = self.collector.types().get(tid)?;
            if desc.kind == FlatObjectKind::Instance {
                // SAFETY: `self.header` is live for `'a`.
                let class = unsafe { flat_header_class_ref(self.collector, self.header) }?;
                if class.is_cloneable_fast() != Some(true) {
                    return None;
                }
                if finalization_enabled && class.has_finalizer_fast() != Some(false) {
                    return None;
                }
            }
        }
        // SAFETY: `self.header` is live and caller-rooted for `'a`.
        let (dst, slot) = unsafe {
            self.collector
                .alloc_flat_clone_try_fast(HeapRef(self.header))
                .ok()?
        };
        Some(GcObject::from_owned_root(self.collector, dst, slot))
    }

    /// Copies `length` elements from `self[src_pos..]` into `dst[dst_pos..]` using raw atomic
    /// flat-heap array copy helpers (matching primitive types or verified reference arrays).
    ///
    /// # Errors
    /// Returns an error if bounds are invalid or array kinds do not match.
    #[inline]
    pub fn arraycopy_to(
        self,
        src_pos: usize,
        dst: Self,
        dst_pos: usize,
        length: usize,
    ) -> Result<()> {
        let src_type = self.type_id();
        let dst_type = dst.type_id();
        let src_len = self.array_length();
        let dst_len = dst.array_length();
        if src_pos.checked_add(length).is_none_or(|e| e > src_len) {
            return Err(InvalidValueType(
                "source array index out of bounds".to_owned(),
            ));
        }
        if dst_pos.checked_add(length).is_none_or(|e| e > dst_len) {
            return Err(InvalidValueType(
                "destination array index out of bounds".to_owned(),
            ));
        }

        if let Some(elem_size) = primitive_array_element_size(src_type) {
            if src_type != dst_type {
                return Err(InvalidValueType(
                    "Array types must match for arraycopy".to_owned(),
                ));
            }
            // SAFETY: bounds and matching primitive element sizes verified above; both headers
            // remain rooted for `'a`.
            unsafe {
                flat_arraycopy_prim_raw(
                    self.header,
                    src_pos,
                    dst.header,
                    dst_pos,
                    length,
                    elem_size,
                );
            }
            return Ok(());
        }

        if !(self.is_reference_array() && dst.is_reference_array()) {
            return Err(InvalidValueType(
                "source and destination must be arrays".to_owned(),
            ));
        }
        // SAFETY: bounds and reference-array kinds verified above; both headers stay rooted for `'a`.
        unsafe {
            flat_arraycopy_ref_raw(
                dst.collector,
                self.header,
                src_pos,
                dst.header,
                dst_pos,
                length,
            );
        }
        Ok(())
    }

    /// Returns a borrowed [`Class`] for non-primitive-array flat heap objects with zero
    /// `Arc` refcount or `GlobalRoots` churn. Returns `None` for primitive arrays.
    #[inline]
    #[must_use]
    pub fn class_ref_fast(self) -> Option<&'a Class> {
        let tid = self.type_id();
        if tid <= TYPE_ID_DOUBLE_ARRAY {
            return None;
        }
        // SAFETY: `self.header` is live for `'a`.
        unsafe { flat_header_class_ref(self.collector, self.header) }
    }

    /// Reads an inline `int` instance field by name from a linked flat heap object without
    /// allocating or updating `GlobalRoots`. Returns `None` for arrays, unlinked classes, or
    /// missing/non-`int` fields.
    #[inline]
    #[must_use]
    pub fn field_i32_fast(self, name: &str) -> Option<i32> {
        let tid = self.type_id();
        if tid <= TYPE_ID_DOUBLE_ARRAY {
            return None;
        }
        // SAFETY: `self.header` is live for `'a`.
        let class = unsafe { flat_header_class_ref(self.collector, self.header) }?;
        let (byte_offset, kind) = class.instance_field_offset_fast(name)?;
        if kind != FlatFieldKind::Int {
            return None;
        }
        // SAFETY: `byte_offset` is a verified 4-byte-aligned `i32` slot within `self.header`'s
        // flat layout.
        let val = unsafe {
            let ptr = self
                .header
                .cast::<u8>()
                .add(byte_offset as usize)
                .cast::<AtomicI32>();
            (*ptr).load(Ordering::Acquire)
        };
        Some(val)
    }

    /// Writes an inline `int` instance field by name on a linked flat heap object without
    /// allocating or updating `GlobalRoots`. Returns `None` for arrays, unlinked classes, or
    /// missing/non-`int` fields.
    #[inline]
    #[must_use]
    pub fn set_field_i32_fast(self, name: &str, value: i32) -> Option<()> {
        let tid = self.type_id();
        if tid <= TYPE_ID_DOUBLE_ARRAY {
            return None;
        }
        // SAFETY: `self.header` is live for `'a`.
        let class = unsafe { flat_header_class_ref(self.collector, self.header) }?;
        let (byte_offset, kind) = class.instance_field_offset_fast(name)?;
        if kind != FlatFieldKind::Int {
            return None;
        }
        // SAFETY: `byte_offset` is a verified 4-byte-aligned `i32` slot within `self.header`'s
        // flat layout.
        unsafe {
            let ptr = self
                .header
                .cast::<u8>()
                .add(byte_offset as usize)
                .cast::<AtomicI32>();
            (*ptr).store(value, Ordering::Release);
        }
        Some(())
    }

    /// Writes an inline reference instance field by name on a linked flat heap object with full
    /// GC SATB and card-table write barriers. Returns `None` for arrays, unlinked classes, or
    /// missing/non-reference fields.
    #[inline]
    #[must_use]
    pub fn set_field_object_fast(self, name: &str, value: Option<&GcObject>) -> Option<()> {
        let tid = self.type_id();
        if tid <= TYPE_ID_DOUBLE_ARRAY {
            return None;
        }
        // SAFETY: `self.header` is live for `'a`.
        let class = unsafe { flat_header_class_ref(self.collector, self.header) }?;
        let (byte_offset, kind) = class.instance_field_offset_fast(name)?;
        if kind != FlatFieldKind::Reference {
            return None;
        }
        let href = match value {
            Some(obj) => {
                if !obj.belongs_to(self.collector) {
                    return None;
                }
                obj.heap_ref()
            }
            None => HeapRef(std::ptr::null_mut()),
        };
        // SAFETY: `byte_offset` is a verified pointer-aligned reference slot within `self.header`'s
        // flat layout and `href` belongs to `self.collector`.
        unsafe {
            super::flat_write_field_raw(
                self.collector,
                self.header,
                byte_offset,
                FlatFieldKind::Reference,
                super::RawFieldValue::Object(href),
                false,
                false,
            )
            .ok()?;
        }
        Some(())
    }

    /// Reads an inline reference instance field by name from a linked flat heap object without
    /// allocating or updating `GlobalRoots`. Returns `Some(None)` for a null field, `Some(Some(obj))`
    /// for a non-null target (valid while `self` remains rooted with no safepoints), or `None` if
    /// the class/field is unlinked or not a reference field.
    #[inline]
    #[must_use]
    pub fn field_object_fast(self, name: &str) -> Option<Option<Self>> {
        let tid = self.type_id();
        if tid <= TYPE_ID_DOUBLE_ARRAY {
            return None;
        }
        // SAFETY: `self.header` is live for `'a`.
        let class = unsafe { flat_header_class_ref(self.collector, self.header) }?;
        let (byte_offset, kind) = class.instance_field_offset_fast(name)?;
        if kind != FlatFieldKind::Reference {
            return None;
        }
        // SAFETY: `byte_offset` is a verified pointer-aligned reference slot within `self.header`'s
        // flat layout.
        let ptr = unsafe {
            let slot_ptr = self
                .header
                .cast::<u8>()
                .add(byte_offset as usize)
                .cast::<AtomicPtr<ObjectHeader>>();
            (*slot_ptr).load(Ordering::Acquire)
        };
        if ptr.is_null() {
            Some(None)
        } else {
            Some(Some(Self {
                header: ptr,
                collector: self.collector,
            }))
        }
    }

    /// Returns the element length if this object is a flat `byte[]` array, or `None` otherwise.
    #[inline]
    #[must_use]
    pub fn byte_array_len_fast(self) -> Option<usize> {
        (self.type_id() == TYPE_ID_BYTE_ARRAY).then(|| self.array_length())
    }

    /// Copies `dst.len()` bytes starting at `offset` from a flat `byte[]` array into `dst` using
    /// atomic byte loads. Returns `None` if `self` is not a `byte[]` or out of bounds.
    #[inline]
    #[must_use]
    pub fn read_byte_array_slice(self, offset: usize, dst: &mut [u8]) -> Option<()> {
        let len = self.byte_array_len_fast()?;
        let end = offset.checked_add(dst.len())?;
        if end > len {
            return None;
        }
        let base = ObjectHeader::payload_ptr(self.header);
        for (i, slot) in dst.iter_mut().enumerate() {
            // SAFETY: `offset + i < len` within this live `byte[]` payload.
            *slot = unsafe { (*base.add(offset + i).cast::<AtomicU8>()).load(Ordering::Relaxed) };
        }
        Some(())
    }

    /// Reads an inline `byte` instance field by name from a linked flat heap object without
    /// allocating or updating `GlobalRoots`. Returns `None` for arrays, unlinked classes, or
    /// missing/non-`byte` fields.
    #[inline]
    #[must_use]
    pub fn field_byte_fast(self, name: &str) -> Option<i8> {
        let tid = self.type_id();
        if tid <= TYPE_ID_DOUBLE_ARRAY {
            return None;
        }
        // SAFETY: `self.header` is live for `'a`.
        let class = unsafe { flat_header_class_ref(self.collector, self.header) }?;
        let (byte_offset, kind) = class.instance_field_offset_fast(name)?;
        if kind != FlatFieldKind::Byte {
            return None;
        }
        // SAFETY: `byte_offset` is a verified byte slot within `self.header`'s flat layout.
        let val = unsafe {
            let ptr = self
                .header
                .cast::<u8>()
                .add(byte_offset as usize)
                .cast::<AtomicU8>();
            (*ptr).load(Ordering::Acquire).cast_signed()
        };
        Some(val)
    }

    /// Reads a flat compact Latin-1 `java.lang.String` instance and invokes `f` with its borrowed
    /// MUTF-8 [`ristretto_classfile::JavaStr`] view. Uses a stack buffer with zero heap allocation
    /// for ASCII Latin-1 strings up to 256 bytes, falling back to `None` for UTF-16 or Java 8
    /// `char[]` strings so the caller can use the full async decoder.
    #[inline]
    pub fn with_java_str_fast<R>(
        self,
        f: impl FnOnce(&ristretto_classfile::JavaStr) -> R,
    ) -> Option<R> {
        let backing = self.field_object_fast("value")??;
        if backing.type_id() != TYPE_ID_BYTE_ARRAY {
            return None;
        }
        let coder = self.field_byte_fast("coder")?;
        if coder != 0 {
            return None;
        }
        let len = backing.array_length();
        if len <= 256 {
            let mut buf = [0u8; 256];
            let slice = buf.get_mut(..len)?;
            backing.read_byte_array_slice(0, slice)?;
            if slice.iter().all(|&b| b.wrapping_sub(1) < 0x7f) {
                let jstr = ristretto_classfile::JavaStr::from_mutf8(slice).ok()?;
                return Some(f(jstr));
            }
            let s: String = slice.iter().map(|&b| char::from(b)).collect();
            let js = ristretto_classfile::JavaString::from(s.as_str());
            return Some(f(js.as_java_str()));
        }
        let mut bytes = vec![0u8; len];
        backing.read_byte_array_slice(0, &mut bytes)?;
        if bytes.iter().all(|&b| b.wrapping_sub(1) < 0x7f) {
            let jstr = ristretto_classfile::JavaStr::from_mutf8(&bytes).ok()?;
            return Some(f(jstr));
        }
        let s: String = bytes.iter().map(|&b| char::from(b)).collect();
        let js = ristretto_classfile::JavaString::from(s.as_str());
        Some(f(js.as_java_str()))
    }

    /// Copies `src` into a flat `byte[]` array starting at `offset` using atomic byte stores.
    /// Returns `None` if `self` is not a `byte[]` or out of bounds.
    #[inline]
    #[must_use]
    pub fn write_byte_array_slice(self, offset: usize, src: &[u8]) -> Option<()> {
        let len = self.byte_array_len_fast()?;
        let end = offset.checked_add(src.len())?;
        if end > len {
            return None;
        }
        let base = ObjectHeader::payload_ptr(self.header);
        for (i, &byte) in src.iter().enumerate() {
            // SAFETY: `offset + i < len` within this live `byte[]` payload.
            unsafe {
                (*base.add(offset + i).cast::<AtomicU8>()).store(byte, Ordering::Relaxed);
            }
        }
        Some(())
    }

    /// Copies `dst.len()` `int` elements starting at `offset` from a flat `int[]` array into
    /// `dst` using atomic 32-bit loads. Returns `None` if `self` is not an `int[]` or out of bounds.
    #[inline]
    #[must_use]
    pub fn read_int_array_slice(self, offset: usize, dst: &mut [i32]) -> Option<()> {
        if self.type_id() != TYPE_ID_INT_ARRAY {
            return None;
        }
        let len = self.array_length();
        let end = offset.checked_add(dst.len())?;
        if end > len {
            return None;
        }
        let base = ObjectHeader::payload_ptr(self.header).cast::<AtomicI32>();
        for (i, slot) in dst.iter_mut().enumerate() {
            // SAFETY: `offset + i < len` within this live 4-byte-aligned `int[]` payload.
            *slot = unsafe { (*base.add(offset + i)).load(Ordering::Relaxed) };
        }
        Some(())
    }

    /// Copies `src` into a flat `int[]` array starting at `offset` using atomic 32-bit stores.
    /// Returns `None` if `self` is not an `int[]` or out of bounds.
    #[inline]
    #[must_use]
    pub fn write_int_array_slice(self, offset: usize, src: &[i32]) -> Option<()> {
        if self.type_id() != TYPE_ID_INT_ARRAY {
            return None;
        }
        let len = self.array_length();
        let end = offset.checked_add(src.len())?;
        if end > len {
            return None;
        }
        let base = ObjectHeader::payload_ptr(self.header).cast::<AtomicI32>();
        for (i, &val) in src.iter().enumerate() {
            // SAFETY: `offset + i < len` within this live 4-byte-aligned `int[]` payload.
            unsafe {
                (*base.add(offset + i)).store(val, Ordering::Relaxed);
            }
        }
        Some(())
    }

    /// Reads an inline `long` instance field by name from a linked flat heap object without
    /// allocating or updating `GlobalRoots`. Returns `None` for arrays, unlinked classes, or
    /// missing/non-`long` fields.
    #[inline]
    #[must_use]
    pub fn field_i64_fast(self, name: &str) -> Option<i64> {
        let tid = self.type_id();
        if tid <= TYPE_ID_DOUBLE_ARRAY {
            return None;
        }
        // SAFETY: `self.header` is live for `'a`.
        let class = unsafe { flat_header_class_ref(self.collector, self.header) }?;
        let (byte_offset, kind) = class.instance_field_offset_fast(name)?;
        if kind != FlatFieldKind::Long {
            return None;
        }
        // SAFETY: `byte_offset` is a verified 8-byte-aligned `i64` slot within `self.header`'s
        // flat layout. Use `AtomicI64::load(Acquire)` so concurrent `AtomicI64::store` (e.g.,
        // `volatile long Thread.eetop`) has no data-race UB, preserves JMM Acquire ordering on
        // ARM64, and never tears on 32-bit targets.
        let val = unsafe {
            let ptr = self
                .header
                .cast::<u8>()
                .add(byte_offset as usize)
                .cast::<portable_atomic::AtomicI64>();
            (*ptr).load(Ordering::Acquire)
        };
        Some(val)
    }

    /// Returns the total payload byte length if this object is a flat primitive array, or `None`
    /// for instances and reference arrays.
    #[inline]
    #[must_use]
    pub fn primitive_array_byte_len(self) -> Option<usize> {
        let elem_size = primitive_array_element_size(self.type_id())?;
        Some(self.array_length().saturating_mul(elem_size))
    }

    /// Compares `total_bytes` starting at `self_offset` in `self` and `other_offset` in `other`
    /// (both flat primitive arrays), returning:
    /// - `None` if either object is not a primitive array or the slice exceeds bounds,
    /// - `Some(None)` if all `total_bytes` are equal,
    /// - `Some(Some(byte_idx))` for the first differing byte index in `0..total_bytes`.
    #[inline]
    #[must_use]
    pub fn compare_primitive_bytes_mismatch(
        self,
        self_offset: usize,
        other: Self,
        other_offset: usize,
        total_bytes: usize,
    ) -> Option<Option<usize>> {
        let a_len = self.primitive_array_byte_len()?;
        let b_len = other.primitive_array_byte_len()?;
        if self_offset.checked_add(total_bytes)? > a_len
            || other_offset.checked_add(total_bytes)? > b_len
        {
            return None;
        }
        if total_bytes == 0 || (self.header == other.header && self_offset == other_offset) {
            return Some(None);
        }
        // SAFETY: bounds verified above against both live rooted primitive array payloads.
        let (a_base, b_base) = unsafe {
            (
                ObjectHeader::payload_ptr(self.header).add(self_offset),
                ObjectHeader::payload_ptr(other.header).add(other_offset),
            )
        };
        let mut i = 0usize;
        while i + 8 <= total_bytes {
            // SAFETY: `i + 8 <= total_bytes` within both verified payload ranges.
            let wa = u64::from_ne_bytes(std::array::from_fn(|k| unsafe {
                (*a_base.add(i + k).cast::<AtomicU8>()).load(Ordering::Relaxed)
            }));
            // SAFETY: `i + 8 <= total_bytes` within both verified payload ranges.
            let wb = u64::from_ne_bytes(std::array::from_fn(|k| unsafe {
                (*b_base.add(i + k).cast::<AtomicU8>()).load(Ordering::Relaxed)
            }));
            if wa != wb {
                let diff = wa ^ wb;
                let byte_delta = if cfg!(target_endian = "big") {
                    (diff.leading_zeros() / 8) as usize
                } else {
                    (diff.trailing_zeros() / 8) as usize
                };
                return Some(Some(i + byte_delta));
            }
            i += 8;
        }
        while i < total_bytes {
            // SAFETY: `i < total_bytes` within both verified payload ranges.
            let ba = unsafe { (*a_base.add(i).cast::<AtomicU8>()).load(Ordering::Relaxed) };
            // SAFETY: `i < total_bytes` within both verified payload ranges.
            let bb = unsafe { (*b_base.add(i).cast::<AtomicU8>()).load(Ordering::Relaxed) };
            if ba != bb {
                return Some(Some(i));
            }
            i += 1;
        }
        Some(None)
    }

    /// Reads `total_bytes` starting at `offset` from a flat primitive array into a `Vec<u8>`.
    /// Returns `None` if `self` is not a primitive array or `[offset, offset + total_bytes)` is
    /// out of bounds.
    #[inline]
    #[must_use]
    pub fn read_primitive_bytes_vec(self, offset: usize, total_bytes: usize) -> Option<Vec<u8>> {
        let len = self.primitive_array_byte_len()?;
        if offset.checked_add(total_bytes)? > len {
            return None;
        }
        let mut out = vec![0u8; total_bytes];
        // SAFETY: bounds verified above against this live rooted primitive array payload.
        let base = unsafe { ObjectHeader::payload_ptr(self.header).add(offset) };
        for (i, slot) in out.iter_mut().enumerate() {
            // SAFETY: `i < total_bytes` within verified payload bounds.
            *slot = unsafe { (*base.add(i).cast::<AtomicU8>()).load(Ordering::Relaxed) };
        }
        Some(out)
    }

    /// Lock-free hardware atomic byte-range CAS on a flat primitive array (`offset` relative to
    /// payload start) OR a flat Java class instance (`offset >= HEADER_SIZE`, verified in bounds
    /// and non-overlapping with GC reference slots). Returns `Ok(None)` only for reference arrays.
    ///
    /// # Errors
    /// Returns an error if `start` is outside bounds or overlaps a GC reference field on an instance.
    #[inline]
    pub fn compare_exchange_bytes<const N: usize>(
        self,
        start: usize,
        expected: [u8; N],
        replacement: [u8; N],
    ) -> Result<Option<[u8; N]>> {
        let tid = self.type_id();
        if tid <= TYPE_ID_DOUBLE_ARRAY {
            return super::array_ops::compare_exchange_bytes_raw(
                self.header,
                start,
                expected,
                replacement,
            );
        }
        let Some(inst_size) = self
            .collector
            .types()
            .instance_primitive_payload_size(tid, start, N, true)
        else {
            if self.is_reference_array() {
                return Ok(None);
            }
            return Err(InvalidValueType(format!(
                "Unsafe atomic instance access out of bounds or overlapping reference slot at offset {start}"
            )));
        };
        let payload_len = inst_size - HEADER_SIZE;
        let payload_off = start - HEADER_SIZE;
        let base = ObjectHeader::payload_ptr(self.header);
        // SAFETY: verified `FlatObjectKind::Instance`, in-bounds `[start, start + N) <= inst_size`,
        // and non-overlapping with any GC reference slot.
        Ok(Some(unsafe {
            super::array_ops::compare_exchange_payload_bytes(
                self.header,
                base,
                payload_off,
                payload_len,
                expected,
                replacement,
            )
        }))
    }

    /// Atomically reads `N` bytes starting at flat byte offset `byte_offset` (`>= HEADER_SIZE`)
    /// inside a flat Java class instance (zero `Class` lookup, zero `GlobalRoots` churn).
    ///
    /// # Errors
    /// Returns an error if `self` is not an instance or `[byte_offset, byte_offset + N)` is out of bounds.
    #[inline]
    pub fn read_instance_primitive_bytes_ordered<const N: usize>(
        self,
        byte_offset: usize,
        ordering: Ordering,
        atomic_unaligned: bool,
    ) -> Result<[u8; N]> {
        let tid = self.type_id();
        let inst_size = self
            .collector
            .types()
            .instance_primitive_payload_size(tid, byte_offset, N, false)
            .ok_or_else(|| {
                InvalidValueType(format!(
                    "Unsafe instance read out of bounds at offset {byte_offset}"
                ))
            })?;
        let payload_len = inst_size - HEADER_SIZE;
        let payload_off = byte_offset - HEADER_SIZE;
        let base = ObjectHeader::payload_ptr(self.header);
        // SAFETY: verified `FlatObjectKind::Instance` and `[byte_offset, byte_offset + N) <= inst_size`.
        Ok(unsafe {
            super::array_ops::read_payload_bytes_ordered(
                self.header,
                base,
                payload_off,
                payload_len,
                ordering,
                atomic_unaligned,
            )
        })
    }

    /// Atomically writes `N` bytes starting at flat byte offset `byte_offset` (`>= HEADER_SIZE`)
    /// inside a flat Java class instance (verifying non-overlap with GC reference slots).
    ///
    /// # Errors
    /// Returns an error if `self` is not an instance, out of bounds, or overlaps a GC reference slot.
    #[inline]
    pub fn write_instance_primitive_bytes_ordered<const N: usize>(
        self,
        byte_offset: usize,
        bytes: [u8; N],
        ordering: Ordering,
        atomic_unaligned: bool,
    ) -> Result<()> {
        let tid = self.type_id();
        let inst_size = self
            .collector
            .types()
            .instance_primitive_payload_size(tid, byte_offset, N, true)
            .ok_or_else(|| {
                InvalidValueType(format!(
                    "Unsafe instance write out of bounds or overlapping reference slot at offset {byte_offset}"
                ))
            })?;
        let payload_len = inst_size - HEADER_SIZE;
        let payload_off = byte_offset - HEADER_SIZE;
        let base = ObjectHeader::payload_ptr(self.header);
        // SAFETY: verified `FlatObjectKind::Instance`, in bounds, and non-overlapping with GC refs.
        unsafe {
            super::array_ops::write_payload_bytes_ordered(
                self.header,
                base,
                payload_off,
                payload_len,
                bytes,
                ordering,
                atomic_unaligned,
            );
        }
        Ok(())
    }

    /// Zero-allocation ordered read of a reference field at flat byte offset `byte_offset`
    /// (`>= HEADER_SIZE`) inside a flat Java class instance, applying the SATB referent read
    /// barrier when reading `java.lang.ref.Reference.referent`.
    ///
    /// # Errors
    /// Returns an error if `self` is not an instance or `byte_offset` is not a reference field.
    #[inline]
    pub fn read_instance_ref_ordered(
        self,
        byte_offset: usize,
        ordering: Ordering,
    ) -> Result<BorrowedReturn> {
        let tid = self.type_id();
        let is_referent = self
            .collector
            .types()
            .instance_ref_field_check(tid, byte_offset)
            .ok_or_else(|| {
                InvalidValueType(format!(
                    "Expected reference field at byte offset {byte_offset}"
                ))
            })?;
        let ptr = if is_referent {
            // SAFETY: `byte_offset` is `Reference.referent` inside live `self.header`.
            let raw = unsafe {
                self.collector
                    .read_referent_barrier(self.header, byte_offset)
            };
            if matches!(ordering, Ordering::SeqCst) {
                std::sync::atomic::fence(Ordering::SeqCst);
            }
            raw
        } else {
            let load_ord = if matches!(ordering, Ordering::SeqCst) {
                Ordering::SeqCst
            } else {
                Ordering::Acquire
            };
            // SAFETY: `byte_offset` is a verified pointer-aligned reference slot inside live `self.header`.
            unsafe {
                (&*self
                    .header
                    .cast::<u8>()
                    .add(byte_offset)
                    .cast::<AtomicPtr<ObjectHeader>>())
                    .load(load_ord)
            }
        };
        if ptr.is_null() {
            Ok(BorrowedReturn::Null)
        } else {
            Ok(BorrowedReturn::Object(GcObject::from_live_header_rooted(
                self.collector,
                ptr,
            )))
        }
    }

    /// Zero-allocation ordered write of a reference field at flat byte offset `byte_offset`
    /// (`>= HEADER_SIZE`) inside a flat Java class instance with full SATB + card write barriers.
    ///
    /// # Errors
    /// Returns an error if `self` is not an instance or `byte_offset` is not a reference field.
    #[inline]
    pub fn write_instance_ref_ordered(
        self,
        byte_offset: usize,
        value: Option<Self>,
        ordering: Ordering,
    ) -> Result<()> {
        let tid = self.type_id();
        let is_referent = self
            .collector
            .types()
            .instance_ref_field_check(tid, byte_offset)
            .ok_or_else(|| {
                InvalidValueType(format!(
                    "Expected reference field at byte offset {byte_offset}"
                ))
            })?;
        let new_ptr = value.map_or(std::ptr::null_mut(), |v| v.header);
        if is_referent {
            // SAFETY: `byte_offset` is `Reference.referent` inside live `self.header`.
            unsafe {
                self.collector
                    .write_referent_barrier(self.header, byte_offset, new_ptr);
            }
            if matches!(ordering, Ordering::SeqCst) {
                std::sync::atomic::fence(Ordering::SeqCst);
            }
            return Ok(());
        }
        let store_ord = if matches!(ordering, Ordering::SeqCst) {
            Ordering::SeqCst
        } else {
            Ordering::Release
        };
        // SAFETY: `byte_offset` is a verified pointer-aligned reference slot inside live `self.header`.
        let atom = unsafe {
            &*self
                .header
                .cast::<u8>()
                .add(byte_offset)
                .cast::<AtomicPtr<ObjectHeader>>()
        };
        let old_ptr = if store_ord == Ordering::SeqCst || self.collector.satb_is_active() {
            let swap_ord = if store_ord == Ordering::SeqCst {
                Ordering::SeqCst
            } else {
                Ordering::AcqRel
            };
            atom.swap(new_ptr, swap_ord)
        } else {
            let prev = atom.load(Ordering::Relaxed);
            atom.store(new_ptr, store_ord);
            prev
        };
        if !old_ptr.is_null() || !new_ptr.is_null() {
            let slot_addr = (self.header as usize).saturating_add(byte_offset);
            self.collector
                .write_barrier_ref(HeapRef(self.header), slot_addr, HeapRef(old_ptr));
        }
        Ok(())
    }

    /// Atomically reads `N` bytes starting at byte offset `start` of a flat primitive array.
    ///
    /// # Errors
    /// Returns an error if `start` is outside the primitive array byte bounds.
    #[inline]
    pub fn read_primitive_bytes_ordered<const N: usize>(
        self,
        start: usize,
        ordering: Ordering,
        atomic_unaligned: bool,
    ) -> Result<Option<[u8; N]>> {
        super::array_ops::read_primitive_bytes_ordered_raw(
            self.header,
            start,
            ordering,
            atomic_unaligned,
        )
    }

    /// Atomically writes `N` bytes starting at byte offset `start` of a flat primitive array.
    ///
    /// # Errors
    /// Returns an error if `[start, start + N)` exceeds the primitive array byte bounds.
    #[inline]
    pub fn write_primitive_bytes_ordered<const N: usize>(
        self,
        start: usize,
        bytes: [u8; N],
        ordering: Ordering,
        atomic_unaligned: bool,
    ) -> Result<Option<()>> {
        super::array_ops::write_primitive_bytes_ordered_raw(
            self.header,
            start,
            bytes,
            ordering,
            atomic_unaligned,
        )
    }

    /// Lock-free view classifying this borrowed flat object as a [`FlatReference`].
    ///
    /// # Errors
    /// Returns an error if the type ID is unregistered.
    #[inline]
    pub fn as_reference(self) -> Result<FlatReference<'a>> {
        let type_id = self.type_id();
        let payload = ObjectHeader::payload_ptr(self.header);
        match type_id {
            TYPE_ID_BOOLEAN_ARRAY => {
                let len = self.array_length();
                // SAFETY: flat boolean array stores `len` inline `i8` values at `payload`.
                Ok(FlatReference::BooleanArray(unsafe {
                    std::slice::from_raw_parts(payload.cast::<i8>(), len)
                }))
            }
            TYPE_ID_BYTE_ARRAY => {
                let len = self.array_length();
                // SAFETY: flat byte array stores `len` inline `i8` values at `payload`.
                Ok(FlatReference::ByteArray(unsafe {
                    std::slice::from_raw_parts(payload.cast::<i8>(), len)
                }))
            }
            TYPE_ID_CHAR_ARRAY => {
                let len = self.array_length();
                // SAFETY: flat char array stores `len` inline `u16` values at `payload`.
                Ok(FlatReference::CharArray(unsafe {
                    std::slice::from_raw_parts(payload.cast::<u16>(), len)
                }))
            }
            TYPE_ID_SHORT_ARRAY => {
                let len = self.array_length();
                // SAFETY: flat short array stores `len` inline `i16` values at `payload`.
                Ok(FlatReference::ShortArray(unsafe {
                    std::slice::from_raw_parts(payload.cast::<i16>(), len)
                }))
            }
            TYPE_ID_INT_ARRAY => {
                let len = self.array_length();
                // SAFETY: flat int array stores `len` inline `i32` values at `payload`.
                Ok(FlatReference::IntArray(unsafe {
                    std::slice::from_raw_parts(payload.cast::<i32>(), len)
                }))
            }
            TYPE_ID_LONG_ARRAY => {
                let len = self.array_length();
                // SAFETY: flat long array stores `len` inline `i64` values at `payload`.
                Ok(FlatReference::LongArray(unsafe {
                    std::slice::from_raw_parts(payload.cast::<i64>(), len)
                }))
            }
            TYPE_ID_FLOAT_ARRAY => {
                let len = self.array_length();
                // SAFETY: flat float array stores `len` inline `f32` values at `payload`.
                Ok(FlatReference::FloatArray(unsafe {
                    std::slice::from_raw_parts(payload.cast::<f32>(), len)
                }))
            }
            TYPE_ID_DOUBLE_ARRAY => {
                let len = self.array_length();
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
                        gc: Arc::clone(self.collector),
                        class,
                        _marker: PhantomData,
                    })),
                    FlatObjectKind::ReferenceArray => Ok(FlatReference::Array(FlatObjectArray {
                        header: self.header,
                        len: self.array_length(),
                        gc: Arc::clone(self.collector),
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

    /// Lock-free mutable view classifying this borrowed flat object as a [`FlatReferenceMut`].
    ///
    /// # Errors
    /// Returns an error if the type ID is unregistered.
    #[inline]
    pub fn as_reference_mut(self) -> Result<FlatReferenceMut<'a>> {
        let type_id = self.type_id();
        let payload = ObjectHeader::payload_ptr(self.header);
        match type_id {
            TYPE_ID_BOOLEAN_ARRAY => {
                let len = self.array_length();
                // SAFETY: flat boolean array stores `len` inline `i8` values at `payload`.
                Ok(FlatReferenceMut::BooleanArray(unsafe {
                    std::slice::from_raw_parts_mut(payload.cast::<i8>(), len)
                }))
            }
            TYPE_ID_BYTE_ARRAY => {
                let len = self.array_length();
                // SAFETY: flat byte array stores `len` inline `i8` values at `payload`.
                Ok(FlatReferenceMut::ByteArray(unsafe {
                    std::slice::from_raw_parts_mut(payload.cast::<i8>(), len)
                }))
            }
            TYPE_ID_CHAR_ARRAY => {
                let len = self.array_length();
                // SAFETY: flat char array stores `len` inline `u16` values at `payload`.
                Ok(FlatReferenceMut::CharArray(unsafe {
                    std::slice::from_raw_parts_mut(payload.cast::<u16>(), len)
                }))
            }
            TYPE_ID_SHORT_ARRAY => {
                let len = self.array_length();
                // SAFETY: flat short array stores `len` inline `i16` values at `payload`.
                Ok(FlatReferenceMut::ShortArray(unsafe {
                    std::slice::from_raw_parts_mut(payload.cast::<i16>(), len)
                }))
            }
            TYPE_ID_INT_ARRAY => {
                let len = self.array_length();
                // SAFETY: flat int array stores `len` inline `i32` values at `payload`.
                Ok(FlatReferenceMut::IntArray(unsafe {
                    std::slice::from_raw_parts_mut(payload.cast::<i32>(), len)
                }))
            }
            TYPE_ID_LONG_ARRAY => {
                let len = self.array_length();
                // SAFETY: flat long array stores `len` inline `i64` values at `payload`.
                Ok(FlatReferenceMut::LongArray(unsafe {
                    std::slice::from_raw_parts_mut(payload.cast::<i64>(), len)
                }))
            }
            TYPE_ID_FLOAT_ARRAY => {
                let len = self.array_length();
                // SAFETY: flat float array stores `len` inline `f32` values at `payload`.
                Ok(FlatReferenceMut::FloatArray(unsafe {
                    std::slice::from_raw_parts_mut(payload.cast::<f32>(), len)
                }))
            }
            TYPE_ID_DOUBLE_ARRAY => {
                let len = self.array_length();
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
                        gc: Arc::clone(self.collector),
                        class,
                        _marker: PhantomData,
                    })),
                    FlatObjectKind::ReferenceArray => {
                        Ok(FlatReferenceMut::Array(FlatObjectArray {
                            header: self.header,
                            len: self.array_length(),
                            gc: Arc::clone(self.collector),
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

    /// Direct zero-lock view over a borrowed flat Java class instance.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if this is an array.
    #[inline]
    pub fn as_object_view(self) -> Result<FlatObjectView<'a>> {
        match self.as_reference()? {
            FlatReference::Object(view) => Ok(view),
            _ => Err(InvalidValueType("Expected object".to_owned())),
        }
    }

    /// Zero-rooting hardware atomic CAS on a reference instance field slot or reference array
    /// element (`slot / ref_size`), avoiding `GlobalRoots` churn for `base`, `expected`,
    /// `replacement`, and (when `!need_witness`) the previous value.
    ///
    /// # Errors
    /// Returns an error if `self` is a primitive array, the slot/index is invalid, or the slot
    /// is not a reference field.
    pub fn compare_exchange_ref_borrowed(
        self,
        slot: usize,
        expected: Option<Self>,
        replacement: Option<Self>,
        ref_size: usize,
        need_witness: bool,
    ) -> Result<(BorrowedReturn, bool)> {
        let tid = self.type_id();
        if tid <= TYPE_ID_DOUBLE_ARRAY {
            return Err(InvalidValueType("Invalid reference type".to_owned()));
        }
        let desc = self
            .collector
            .types()
            .get(tid)
            .ok_or_else(|| InvalidValueType(format!("Unknown flat type id {tid}")))?;
        let expected_ptr = expected.map_or(std::ptr::null_mut(), |o| o.header);
        let new_ptr = replacement.map_or(std::ptr::null_mut(), |o| o.header);
        let (byte_offset, is_referent) = match desc.kind {
            FlatObjectKind::Instance => {
                let Some(is_referent) = self.collector.types().instance_ref_field_check(tid, slot)
                else {
                    return Err(InvalidValueType(format!(
                        "Expected reference field at byte offset {slot}"
                    )));
                };
                (slot, is_referent)
            }
            FlatObjectKind::ReferenceArray => {
                let index = slot / ref_size;
                let len = self.array_length();
                if index >= len {
                    return Err(InvalidValueType("Invalid reference array index".to_owned()));
                }
                (HEADER_SIZE + index * size_of::<HeapRef>(), false)
            }
            FlatObjectKind::PrimitiveArray { .. } => {
                return Err(InvalidValueType("Invalid reference type".to_owned()));
            }
        };
        let (witness_ptr, updated) = if is_referent {
            // SAFETY: `byte_offset` is `Reference.referent` inside live `self.header`.
            match unsafe {
                self.collector.compare_exchange_referent_barrier(
                    self.header,
                    byte_offset,
                    expected_ptr,
                    new_ptr,
                    need_witness,
                )
            } {
                Ok(old_ptr) => (old_ptr, true),
                Err(actual_ptr) => (actual_ptr, false),
            }
        } else {
            // SAFETY: `byte_offset` is a verified pointer-aligned reference slot inside live `self.header`.
            let atom = unsafe {
                &*self
                    .header
                    .cast::<u8>()
                    .add(byte_offset)
                    .cast::<AtomicPtr<ObjectHeader>>()
            };
            match atom.compare_exchange(expected_ptr, new_ptr, Ordering::SeqCst, Ordering::Acquire)
            {
                Ok(old_ptr) => {
                    if !old_ptr.is_null() || !new_ptr.is_null() {
                        let slot_addr = (self.header as usize).saturating_add(byte_offset);
                        self.collector.write_barrier_ref(
                            HeapRef(self.header),
                            slot_addr,
                            HeapRef(old_ptr),
                        );
                    }
                    (old_ptr, true)
                }
                Err(actual_ptr) => (actual_ptr, false),
            }
        };
        let witness = if !need_witness || witness_ptr.is_null() {
            BorrowedReturn::Null
        } else {
            BorrowedReturn::Object(GcObject::from_live_header_rooted(
                self.collector,
                witness_ptr,
            ))
        };
        Ok((witness, updated))
    }

    /// Zero-rooting ordered read of a reference array element (`offset / ref_size`) or reference
    /// instance field slot (`offset`), returning `Ok(None)` when `self` is a non-reference slot so
    /// callers can handle primitive fields via `as_reference`.
    ///
    /// # Errors
    /// Returns an error if a reference array index is out of bounds (`Err(index)` is not returned
    /// directly — callers needing exact `ArrayIndexOutOfBoundsException` should check
    /// `array_length()` or handle the returned error).
    #[inline]
    #[must_use]
    pub fn read_ref_array_elem_ordered(
        self,
        index: usize,
        ordering: Ordering,
    ) -> Option<BorrowedReturn> {
        if !self.is_reference_array() || index >= self.array_length() {
            return None;
        }
        let load_ord = match ordering {
            Ordering::SeqCst => Ordering::SeqCst,
            Ordering::Acquire | Ordering::AcqRel => Ordering::Acquire,
            _ => Ordering::Relaxed,
        };
        // SAFETY: `index < self.array_length()` inside live rooted reference array payload.
        let ptr = unsafe {
            (&*ObjectHeader::payload_ptr(self.header)
                .cast::<AtomicPtr<ObjectHeader>>()
                .add(index))
                .load(load_ord)
        };
        if ptr.is_null() {
            Some(BorrowedReturn::Null)
        } else {
            Some(BorrowedReturn::Object(GcObject::from_live_header_rooted(
                self.collector,
                ptr,
            )))
        }
    }

    /// Zero-rooting ordered write of a reference array element (`index`) with full SATB + card
    /// write barriers. Returns `false` if `self` is not a reference array or `index` is out of
    /// bounds.
    #[inline]
    #[must_use]
    pub fn write_ref_array_elem_ordered(
        self,
        index: usize,
        value: Option<Self>,
        ordering: Ordering,
    ) -> bool {
        if !self.is_reference_array() || index >= self.array_length() {
            return false;
        }
        let store_ord = match ordering {
            Ordering::SeqCst => Ordering::SeqCst,
            Ordering::Release | Ordering::AcqRel => Ordering::Release,
            _ => Ordering::Relaxed,
        };
        let new_ptr = value.map_or(std::ptr::null_mut(), |v| v.header);
        let byte_offset = HEADER_SIZE + index * size_of::<HeapRef>();
        // SAFETY: `index < self.array_length()` inside live rooted reference array payload.
        let atom = unsafe {
            &*self
                .header
                .cast::<u8>()
                .add(byte_offset)
                .cast::<AtomicPtr<ObjectHeader>>()
        };
        let old_ptr = if store_ord == Ordering::SeqCst || self.collector.satb_is_active() {
            let swap_ord = if store_ord == Ordering::SeqCst {
                Ordering::SeqCst
            } else {
                Ordering::AcqRel
            };
            atom.swap(new_ptr, swap_ord)
        } else {
            let prev = atom.load(Ordering::Relaxed);
            atom.store(new_ptr, store_ord);
            prev
        };
        if !old_ptr.is_null() || !new_ptr.is_null() {
            let slot_addr = (self.header as usize).saturating_add(byte_offset);
            self.collector
                .write_barrier_ref(HeapRef(self.header), slot_addr, HeapRef(old_ptr));
        }
        true
    }

    /// Promotes this borrowed reference into an owning rooted [`GcObject`].
    #[inline]
    #[must_use]
    pub fn to_rooted(self) -> GcObject {
        GcObject::from_live_header_rooted(self.collector, self.header)
    }

    /// Returns a zero-refcount reference to the [`Class`] of a class instance or reference array,
    /// or `None` for primitive arrays.
    #[inline]
    #[must_use]
    pub fn object_class_ref(&self) -> Option<&'a Class> {
        // SAFETY: `self.header` is a live flat heap object rooted by the caller for lifetime `'a`.
        unsafe { flat_header_class_ref(self.collector, self.header) }
    }

    /// Lock-free O(1) resolution of the represented [`Class`] from a live `java.lang.Class` mirror
    /// via its inline `ObjectHeader::aux` back-pointer (`0` for primitives / primitive arrays /
    /// unlinked classes), bypassing `ResourceManager`, `ClassRegistry`, `ObjectId` hashing, and
    /// `Arc<Class>` refcount updates completely.
    #[inline]
    #[must_use]
    pub fn mirror_class_ref_fast(self) -> Option<&'a Class> {
        // SAFETY: caller guarantees `self` is a live `java.lang.Class` mirror (`FlatObjectKind::Instance`).
        let target_tid = unsafe { ObjectHeader::mirror_target_type_id(self.header) };
        if target_tid < ristretto_gc::FIRST_DYNAMIC_TYPE_ID {
            return None;
        }
        let desc = self.collector.types().get(target_tid)?;
        if desc.klass_token == 0 {
            return None;
        }
        // SAFETY: `desc.klass_token` is kept alive by `TypeTable`'s `klass_owner` for at least as
        // long as this mirror object remains live (JLS §12.7).
        Some(unsafe { &*(desc.klass_token as *const Class) })
    }
}

/// Borrowed JVM argument cell passed to fast synchronous intrinsics with zero allocation or
/// global-root churn.
#[derive(Clone, Copy, Debug)]
pub enum BorrowedValue<'a> {
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    Object(Option<BorrowedObject<'a>>),
}

impl<'a> BorrowedValue<'a> {
    /// Borrows an owning [`Value`] without cloning `GcObject`.
    #[inline]
    #[must_use]
    pub fn from_value(value: &'a Value) -> Self {
        match value {
            Value::Int(v) => Self::Int(*v),
            Value::Long(v) => Self::Long(*v),
            Value::Float(v) => Self::Float(*v),
            Value::Double(v) => Self::Double(*v),
            Value::Object(obj) => Self::Object(obj.as_ref().map(BorrowedObject::from_gc_object)),
            Value::Unused => Self::Int(0),
        }
    }

    /// Extracts an `int` argument if this cell holds `Int`.
    #[inline]
    #[must_use]
    pub const fn as_int(self) -> Option<i32> {
        match self {
            Self::Int(v) => Some(v),
            _ => None,
        }
    }

    /// Extracts a `long` argument if this cell holds `Long`.
    #[inline]
    #[must_use]
    pub const fn as_long(self) -> Option<i64> {
        match self {
            Self::Long(v) => Some(v),
            _ => None,
        }
    }

    /// Extracts a `float` argument if this cell holds `Float`.
    #[inline]
    #[must_use]
    pub const fn as_float(self) -> Option<f32> {
        match self {
            Self::Float(v) => Some(v),
            _ => None,
        }
    }

    /// Extracts a `double` argument if this cell holds `Double`.
    #[inline]
    #[must_use]
    pub const fn as_double(self) -> Option<f64> {
        match self {
            Self::Double(v) => Some(v),
            _ => None,
        }
    }

    /// Extracts an optional borrowed object reference if this cell holds `Object`.
    #[inline]
    #[must_use]
    pub const fn as_object(self) -> Option<Option<BorrowedObject<'a>>> {
        match self {
            Self::Object(obj) => Some(obj),
            _ => None,
        }
    }
}

/// Permanently VM-rooted [`GcObject`] wrapper (e.g., cached primitive-array `java.lang.Class`
/// mirrors) that can be returned as a zero-overhead [`BorrowedReturn`] without re-rooting.
#[derive(Debug)]
pub struct PinnedGcObject(GcObject);

impl PinnedGcObject {
    /// Wraps a rooted [`GcObject`] destined to stay pinned in a VM-lifetime slot (e.g. `OnceLock`).
    #[inline]
    #[must_use]
    pub const fn new(object: GcObject) -> Self {
        Self(object)
    }

    /// Returns a zero-refcount [`BorrowedReturn`] pointing to this pinned object's header.
    #[inline]
    #[must_use]
    pub fn as_borrowed_return(&self) -> BorrowedReturn {
        BorrowedReturn::PinnedHeader(self.0.header)
    }

    /// Returns a rooted clone for callers requiring an owning [`GcObject`].
    #[inline]
    #[must_use]
    pub fn to_gc_object(&self) -> GcObject {
        self.0.clone()
    }
}

/// Return payload of a fast borrowed-reference synchronous intrinsic.
#[derive(Debug)]
pub enum BorrowedReturn {
    Void,
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    Null,
    /// Freshly allocated or owning rooted [`GcObject`].
    Object(GcObject),
    /// Header pointer kept permanently rooted by a `Class` or `VM` structure (e.g., `Class` mirror).
    PinnedHeader(*mut ObjectHeader),
}

impl BorrowedReturn {
    /// Encodes this return payload directly into the 64-bit Fast-JIT ABI return word.
    #[inline]
    #[must_use]
    #[expect(
        clippy::cast_sign_loss,
        reason = "JVM fast ABI carries signed int/long bits as raw u64 register values"
    )]
    pub fn into_raw_bits(self) -> u64 {
        match self {
            Self::Void | Self::Null => 0,
            Self::Int(v) => i64::from(v) as u64,
            Self::Long(v) => v as u64,
            Self::Float(v) => u64::from(v.to_bits()),
            Self::Double(v) => v.to_bits(),
            Self::Object(obj) => obj.header_ptr() as usize as u64,
            Self::PinnedHeader(hdr) => hdr as usize as u64,
        }
    }

    /// Converts this return payload into an owning `Option<Value>` for interpreter dispatch.
    #[inline]
    #[must_use]
    pub fn into_opt_value(self, gc: &Arc<GarbageCollector>) -> Option<Value> {
        match self {
            Self::Void => None,
            Self::Int(v) => Some(Value::Int(v)),
            Self::Long(v) => Some(Value::Long(v)),
            Self::Float(v) => Some(Value::Float(v)),
            Self::Double(v) => Some(Value::Double(v)),
            Self::Null => Some(Value::Object(None)),
            Self::Object(obj) => Some(Value::Object(Some(obj))),
            Self::PinnedHeader(hdr) => Some(Value::Object(Some(
                GcObject::from_live_header_rooted(gc, hdr),
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Class;
    use ristretto_classfile::{BaseType, ClassFile, ConstantPool};
    use ristretto_gc::TYPE_ID_INT_ARRAY;

    fn make_class(name: &str) -> Result<Arc<Class>> {
        let mut constant_pool = ConstantPool::default();
        let this_class = constant_pool.add_class(name)?;
        let class_file = ClassFile {
            constant_pool,
            this_class,
            ..Default::default()
        };
        Class::from(None, class_file)
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "single comprehensive test exercises every BorrowedObject/Value/Return variant"
    )]
    fn borrowed_object_value_and_return_roundtrips() -> Result<()> {
        let gc = GarbageCollector::new();

        // Primitive arrays + arraycopy success & error paths.
        let src_int = GcObject::try_from_primitive_slice(&gc, TYPE_ID_INT_ARRAY, &[10i32, 20, 30])?;
        let dst_int = GcObject::try_new_primitive_array(&gc, &BaseType::Int, 3)?;
        let long_arr = GcObject::try_new_primitive_array(&gc, &BaseType::Long, 3)?;

        let b_src = BorrowedObject::from_gc_object(&src_int);
        let b_dst = BorrowedObject::from_gc_object(&dst_int);
        let b_long = BorrowedObject::from_gc_object(&long_arr);

        assert!(format!("{b_src:?}").starts_with("BorrowedObject("));
        assert_eq!(b_src.header_ptr(), src_int.header_ptr());
        assert!(b_src.ptr_eq(b_src));
        assert!(!b_src.ptr_eq(b_dst));
        assert_eq!(b_src.type_id(), TYPE_ID_INT_ARRAY);
        assert_eq!(b_src.array_length(), 3);
        let id = b_src.identity();
        assert_eq!(b_src.identity(), id);
        assert!(!b_src.is_reference_array());
        assert!(!b_src.is_object_array_class());
        assert!(b_src.cached_class_mirror_return().is_none());

        // from_heap_ref null & non-null + to_rooted.
        // SAFETY: `src_int` remains rooted for the entire test.
        unsafe {
            assert!(BorrowedObject::from_heap_ref(&gc, HeapRef::NULL).is_none());
            let from_href =
                BorrowedObject::from_heap_ref(&gc, src_int.heap_ref()).expect("non-null heap ref");
            assert!(from_href.ptr_eq(b_src));
            let rooted = from_href.to_rooted();
            assert_eq!(rooted.header_ptr(), src_int.header_ptr());
        }

        // arraycopy_to primitive success & errors (src OOB, dst OOB, mismatched primitive type).
        b_src.arraycopy_to(0, b_dst, 0, 3)?;
        assert_eq!(
            &*dst_int.as_prim_slice::<i32>(TYPE_ID_INT_ARRAY, "int[]")?,
            &[10, 20, 30]
        );
        assert!(b_src.arraycopy_to(2, b_dst, 0, 2).is_err());
        assert!(b_src.arraycopy_to(0, b_dst, 2, 2).is_err());
        assert!(b_src.arraycopy_to(0, b_long, 0, 2).is_err());

        // Reference arrays & plain instance.
        let obj_class = make_class("java/lang/Object")?;
        let obj_arr_class = make_class("[Ljava/lang/Object;")?;
        let str_arr_class = make_class("[Ljava/lang/String;")?;
        let inst = GcObject::try_new_instance(&gc, &obj_class)?;
        let ref_src = GcObject::try_new_reference_array(&gc, &obj_arr_class, 2)?;
        let ref_dst = GcObject::try_new_reference_array(&gc, &obj_arr_class, 2)?;
        let str_arr = GcObject::try_new_reference_array(&gc, &str_arr_class, 2)?;

        let b_inst = BorrowedObject::from_gc_object(&inst);
        let b_ref_src = BorrowedObject::from_gc_object(&ref_src);
        let b_ref_dst = BorrowedObject::from_gc_object(&ref_dst);
        let b_str_arr = BorrowedObject::from_gc_object(&str_arr);

        assert!(!b_inst.is_reference_array());
        assert!(!b_inst.is_object_array_class());
        assert!(b_ref_src.is_reference_array());
        assert!(b_ref_src.is_object_array_class());
        assert!(b_str_arr.is_reference_array());
        assert!(!b_str_arr.is_object_array_class());
        assert!(b_inst.cached_class_mirror_return().is_none());

        // Reference arraycopy success & non-array error.
        b_ref_src.arraycopy_to(0, b_ref_dst, 0, 2)?;
        assert!(b_inst.arraycopy_to(0, b_ref_dst, 0, 0).is_err());

        // BorrowedValue conversions & accessors.
        let v_int = Value::Int(7);
        let v_long = Value::Long(9);
        let v_float = Value::Float(1.5);
        let v_double = Value::Double(2.5);
        let v_obj = Value::Object(Some(inst.clone()));
        let v_null = Value::Object(None);
        let v_unused = Value::Unused;

        let bi = BorrowedValue::from_value(&v_int);
        let bl = BorrowedValue::from_value(&v_long);
        let bf = BorrowedValue::from_value(&v_float);
        let bd = BorrowedValue::from_value(&v_double);
        let bo = BorrowedValue::from_value(&v_obj);
        let bn = BorrowedValue::from_value(&v_null);
        let bu = BorrowedValue::from_value(&v_unused);

        assert_eq!(bi.as_int(), Some(7));
        assert_eq!(bi.as_long(), None);
        assert_eq!(bl.as_long(), Some(9));
        assert_eq!(bl.as_float(), None);
        assert_eq!(bf.as_float(), Some(1.5));
        assert_eq!(bf.as_double(), None);
        assert_eq!(bd.as_double(), Some(2.5));
        assert_eq!(bd.as_int(), None);
        assert!(bo.as_object().flatten().is_some_and(|o| o.ptr_eq(b_inst)));
        assert!(bo.as_int().is_none());
        assert!(matches!(bn.as_object(), Some(None)));
        assert!(bi.as_object().is_none());
        assert_eq!(bu.as_int(), Some(0));

        // PinnedGcObject + BorrowedReturn conversions.
        let pinned = PinnedGcObject::new(inst.clone());
        assert_eq!(pinned.to_gc_object().header_ptr(), inst.header_ptr());
        let pinned_ret = pinned.as_borrowed_return();
        assert_eq!(
            pinned_ret.into_raw_bits(),
            inst.header_ptr() as usize as u64
        );

        assert_eq!(BorrowedReturn::Void.into_raw_bits(), 0);
        assert_eq!(BorrowedReturn::Null.into_raw_bits(), 0);
        assert_eq!(BorrowedReturn::Int(-1).into_raw_bits(), u64::MAX);
        assert_eq!(BorrowedReturn::Long(42).into_raw_bits(), 42);
        assert_eq!(
            BorrowedReturn::Float(1.5).into_raw_bits(),
            u64::from(1.5f32.to_bits())
        );
        assert_eq!(
            BorrowedReturn::Double(2.5).into_raw_bits(),
            2.5f64.to_bits()
        );
        assert_eq!(
            BorrowedReturn::Object(inst.clone()).into_raw_bits(),
            inst.header_ptr() as usize as u64
        );

        assert!(BorrowedReturn::Void.into_opt_value(&gc).is_none());
        assert_eq!(
            BorrowedReturn::Int(5).into_opt_value(&gc),
            Some(Value::Int(5))
        );
        assert_eq!(
            BorrowedReturn::Long(6).into_opt_value(&gc),
            Some(Value::Long(6))
        );
        assert_eq!(
            BorrowedReturn::Float(1.25).into_opt_value(&gc),
            Some(Value::Float(1.25))
        );
        assert_eq!(
            BorrowedReturn::Double(2.25).into_opt_value(&gc),
            Some(Value::Double(2.25))
        );
        assert_eq!(
            BorrowedReturn::Null.into_opt_value(&gc),
            Some(Value::Object(None))
        );
        assert!(matches!(
            BorrowedReturn::Object(inst.clone()).into_opt_value(&gc),
            Some(Value::Object(Some(_)))
        ));
        assert!(matches!(
            pinned.as_borrowed_return().into_opt_value(&gc),
            Some(Value::Object(Some(_)))
        ));

        Ok(())
    }

    #[test]
    fn compare_exchange_ref_borrowed_handles_referent_and_array_satb() -> Result<()> {
        let gc = GarbageCollector::new();
        let header_u32 = u32::try_from(HEADER_SIZE).unwrap_or(16);
        let ref_tid = gc.register_type(ristretto_gc::TypeDescriptor {
            kind: FlatObjectKind::Instance,
            instance_size: 24,
            ref_offsets: Box::new([header_u32]),
            reference_kind: Some(ristretto_gc::ReferenceKind::Weak),
            referent_offset: header_u32,
            klass_token: 0,
            klass_owner: None,
        });
        let leaf_tid = gc.register_type(ristretto_gc::TypeDescriptor {
            kind: FlatObjectKind::Instance,
            instance_size: 16,
            ref_offsets: Box::new([]),
            reference_kind: None,
            referent_offset: 0,
            klass_token: 0,
            klass_owner: None,
        });
        let arr_tid = gc.register_type(ristretto_gc::TypeDescriptor {
            kind: FlatObjectKind::ReferenceArray,
            instance_size: header_u32,
            ref_offsets: Box::new([]),
            reference_kind: None,
            referent_offset: 0,
            klass_token: 0,
            klass_owner: None,
        });

        let (ref_hdr, ref_slot) =
            gc.alloc_flat_zeroed_rooted(24, ref_tid, 0, ristretto_gc::IS_REFERENCE_BIT)?;
        let ref_obj = GcObject::from_owned_root(&gc, ref_hdr, ref_slot);
        let (a_hdr, a_slot) = gc.alloc_flat_zeroed_rooted(16, leaf_tid, 0, 0)?;
        let target_a = GcObject::from_owned_root(&gc, a_hdr, a_slot);
        let (b_hdr, b_slot) = gc.alloc_flat_zeroed_rooted(16, leaf_tid, 0, 0)?;
        let target_b = GcObject::from_owned_root(&gc, b_hdr, b_slot);

        let b_ref = BorrowedObject::from_gc_object(&ref_obj);
        let b_a = BorrowedObject::from_gc_object(&target_a);
        let b_b = BorrowedObject::from_gc_object(&target_b);

        // CAS on `Reference.referent` succeeds via `compare_exchange_referent_barrier`.
        let (w1, ok1) =
            b_ref.compare_exchange_ref_borrowed(HEADER_SIZE, None, Some(b_a), 8, true)?;
        assert!(ok1);
        assert!(matches!(w1, BorrowedReturn::Null));

        // Mismatched CAS returns the live referent witness without overwriting it.
        let (w2, ok2) =
            b_ref.compare_exchange_ref_borrowed(HEADER_SIZE, None, Some(b_b), 8, true)?;
        assert!(!ok2);
        assert_eq!(w2.into_raw_bits(), target_a.header_ptr() as usize as u64);

        // Matching CAS replaces referent cleanly.
        let (w3, ok3) =
            b_ref.compare_exchange_ref_borrowed(HEADER_SIZE, Some(b_a), Some(b_b), 8, true)?;
        assert!(ok3);
        assert_eq!(w3.into_raw_bits(), target_a.header_ptr() as usize as u64);

        // Reference array ordered write with Release ordering succeeds both with SATB off and on.
        let (arr_hdr, arr_slot) =
            gc.alloc_flat_zeroed_rooted(HEADER_SIZE + size_of::<HeapRef>(), arr_tid, 1, 0)?;
        let arr_obj = GcObject::from_owned_root(&gc, arr_hdr, arr_slot);
        let b_arr = BorrowedObject::from_gc_object(&arr_obj);
        assert!(b_arr.write_ref_array_elem_ordered(0, Some(b_a), Ordering::Release));
        assert!(b_arr.write_ref_array_elem_ordered(0, Some(b_b), Ordering::Release));
        let Some(read_back) = b_arr.read_ref_array_elem_ordered(0, Ordering::Acquire) else {
            return Err(InvalidValueType("expected elem 0".to_owned()));
        };
        assert_eq!(
            read_back.into_raw_bits(),
            target_b.header_ptr() as usize as u64
        );

        Ok(())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "exercises borrowed object primitive array, unsafe access, and reference edge cases"
    )]
    fn test_borrowed_object_primitive_array_unsafe_and_ref_edges() -> Result<()> {
        use ristretto_classfile::{ClassAccessFlags, Field, FieldAccessFlags, FieldType};

        let gc = GarbageCollector::new();
        let mut cp = ConstantPool::new();
        let cls_idx = cp.add_class("BorrowedEdgeCls")?;
        let i_name = cp.add_utf8("i")?;
        let i_desc = cp.add_utf8("I")?;
        let r_name = cp.add_utf8("r")?;
        let r_desc = cp.add_utf8("Ljava/lang/Object;")?;
        let cls = Class::from(
            None,
            ClassFile {
                access_flags: ClassAccessFlags::PUBLIC,
                constant_pool: cp,
                this_class: cls_idx,
                fields: vec![
                    Field {
                        access_flags: FieldAccessFlags::PUBLIC,
                        name_index: i_name,
                        descriptor_index: i_desc,
                        field_type: FieldType::parse("I")?,
                        attributes: Vec::new(),
                    },
                    Field {
                        access_flags: FieldAccessFlags::PUBLIC,
                        name_index: r_name,
                        descriptor_index: r_desc,
                        field_type: FieldType::parse("Ljava/lang/Object;")?,
                        attributes: Vec::new(),
                    },
                ],
                ..Default::default()
            },
        )?;
        cls.finalize_field_layout()?;
        let mut rcp = ConstantPool::new();
        let r_idx = rcp.add_class("[LBorrowedEdgeCls;")?;
        let arr_cls = Class::from(
            None,
            ClassFile {
                constant_pool: rcp,
                this_class: r_idx,
                ..Default::default()
            },
        )?;

        let byte_arr = GcObject::try_new_primitive_array(&gc, &BaseType::Byte, 8)?;
        let inst = GcObject::try_new_instance(&gc, &cls)?;
        let ref_arr = GcObject::try_new_reference_array(&gc, &arr_cls, 2)?;

        let b_prim = BorrowedObject::from_gc_object(&byte_arr);
        let b_inst = BorrowedObject::from_gc_object(&inst);
        let b_rarr = BorrowedObject::from_gc_object(&ref_arr);

        // is_monitor_biased on fresh object is false.
        assert!(!b_inst.is_monitor_biased());

        // Primitive array fast guards: as_object_view Err, compare_exchange_bytes Some,
        // compare_exchange_ref_borrowed Err, read/write_ref_array_elem_ordered None/false, mirror_class_ref_fast None.
        assert!(b_prim.as_object_view().is_err());
        assert_eq!(
            b_prim.compare_exchange_bytes(0, [0, 0], [1, 2])?,
            Some([0, 0])
        );
        assert!(
            b_prim
                .compare_exchange_ref_borrowed(0, None, None, 8, false)
                .is_err()
        );
        assert!(
            b_prim
                .read_ref_array_elem_ordered(0, Ordering::Relaxed)
                .is_none()
        );
        assert!(!b_prim.write_ref_array_elem_ordered(0, None, Ordering::Relaxed));
        assert!(b_prim.mirror_class_ref_fast().is_none());

        // Reference array: OOB get/set, Relaxed ordering, compare_exchange_bytes -> Ok(None),
        // compare_exchange_ref_borrowed OOB -> Err.
        assert!(
            b_rarr
                .read_ref_array_elem_ordered(99, Ordering::Relaxed)
                .is_none()
        );
        assert!(!b_rarr.write_ref_array_elem_ordered(99, None, Ordering::Relaxed));
        assert!(b_rarr.write_ref_array_elem_ordered(0, Some(b_inst), Ordering::Relaxed));
        assert!(
            b_rarr
                .read_ref_array_elem_ordered(0, Ordering::Relaxed)
                .is_some()
        );
        assert_eq!(b_rarr.compare_exchange_bytes(0, [0, 0], [1, 1])?, None);
        assert!(
            b_rarr
                .compare_exchange_ref_borrowed(99 * 8, None, None, 8, false)
                .is_err()
        );

        // Instance: as_object_view Ok, OOB unsafe byte reads/writes/CAS errors, SeqCst ref store.
        assert!(b_inst.as_object_view().is_ok());
        assert!(
            b_inst
                .read_instance_primitive_bytes_ordered::<4>(999, Ordering::Relaxed, false)
                .is_err()
        );
        assert!(
            b_inst
                .write_instance_primitive_bytes_ordered(999, [0u8; 4], Ordering::Relaxed, false)
                .is_err()
        );
        assert!(b_inst.compare_exchange_bytes(999, [0, 0], [1, 1]).is_err());

        let (ref_off, _) = cls.field_byte_offset(1)?;
        b_inst.write_instance_ref_ordered(ref_off as usize, Some(b_inst), Ordering::SeqCst)?;
        let got = b_inst.read_instance_ref_ordered(ref_off as usize, Ordering::SeqCst)?;
        assert!(matches!(got, BorrowedReturn::Object(_)));
        // Relaxed ref read/write + non-ref offset errors + valid primitive instance byte read/write/CAS.
        let (prim_off, _) = cls.field_byte_offset(0)?;
        assert!(
            b_inst
                .read_instance_ref_ordered(prim_off as usize, Ordering::Relaxed)
                .is_err()
        );
        assert!(
            b_inst
                .write_instance_ref_ordered(prim_off as usize, None, Ordering::Relaxed)
                .is_err()
        );
        b_inst.write_instance_primitive_bytes_ordered(
            prim_off as usize,
            42i32.to_ne_bytes(),
            Ordering::Relaxed,
            false,
        )?;
        assert_eq!(
            b_inst.read_instance_primitive_bytes_ordered::<4>(
                prim_off as usize,
                Ordering::Relaxed,
                false
            )?,
            42i32.to_ne_bytes()
        );
        assert_eq!(
            b_inst.compare_exchange_bytes(
                prim_off as usize,
                42i32.to_ne_bytes(),
                99i32.to_ne_bytes()
            )?,
            Some(42i32.to_ne_bytes())
        );

        // compare_exchange_ref_borrowed: instance non-ref Err, instance hit/miss (witness true/false), ref array hit/miss.
        assert!(
            b_inst
                .compare_exchange_ref_borrowed(prim_off as usize, None, None, 8, true)
                .is_err()
        );
        let (w_hit, ok_hit) =
            b_inst.compare_exchange_ref_borrowed(ref_off as usize, Some(b_inst), None, 8, true)?;
        assert!(ok_hit && matches!(w_hit, BorrowedReturn::Object(_)));
        let (w_miss, ok_miss) =
            b_inst.compare_exchange_ref_borrowed(ref_off as usize, Some(b_inst), None, 8, false)?;
        assert!(!ok_miss && matches!(w_miss, BorrowedReturn::Null));
        let (_, r_hit) = b_rarr.compare_exchange_ref_borrowed(0, Some(b_inst), None, 8, true)?;
        assert!(r_hit);
        let (_, r_miss) = b_rarr.compare_exchange_ref_borrowed(0, Some(b_inst), None, 8, false)?;
        assert!(!r_miss);

        // class_ref_fast, has_finalizer_fast, field_i64_fast, try_clone_fast, arraycopy_to.
        assert!(b_prim.class_ref_fast().is_none());
        assert!(b_inst.class_ref_fast().is_some());
        assert_eq!(b_prim.has_finalizer_fast(), Some(false));
        assert_eq!(b_inst.has_finalizer_fast(), Some(false));
        assert!(b_prim.field_i64_fast("x").is_none());
        assert!(b_inst.field_i64_fast("x").is_none());
        assert!(b_inst.try_clone_fast(false).is_none());
        assert!(b_prim.try_clone_fast(false).is_some());

        let byte_arr2 = GcObject::try_new_primitive_array(&gc, &BaseType::Byte, 8)?;
        let int_arr = GcObject::try_new_primitive_array(&gc, &BaseType::Int, 4)?;
        let b_prim2 = BorrowedObject::from_gc_object(&byte_arr2);
        let b_int_arr = BorrowedObject::from_gc_object(&int_arr);
        assert!(b_prim.arraycopy_to(10, b_prim2, 0, 1).is_err());
        assert!(b_prim.arraycopy_to(0, b_prim2, 10, 1).is_err());
        assert!(b_prim.arraycopy_to(0, b_int_arr, 0, 1).is_err());
        assert!(b_inst.arraycopy_to(0, b_inst, 0, 0).is_err());
        b_prim.arraycopy_to(0, b_prim2, 0, 4)?;
        b_rarr.arraycopy_to(0, b_rarr, 1, 1)?;

        // try_read_referent_fast & try_referent_refers_to_fast + referent read/write_instance_ref_ordered.
        assert!(b_prim.try_read_referent_fast().is_none());
        assert!(b_inst.try_read_referent_fast().is_none());
        assert!(b_prim.try_referent_refers_to_fast(None).is_none());
        let mut ref_cp = ConstantPool::new();
        let ref_cidx = ref_cp.add_class("java/lang/ref/Reference")?;
        let rfn = ref_cp.add_utf8("referent")?;
        let rfd = ref_cp.add_utf8("Ljava/lang/Object;")?;
        let ref_cls = Class::from(
            None,
            ClassFile {
                access_flags: ClassAccessFlags::PUBLIC,
                constant_pool: ref_cp,
                this_class: ref_cidx,
                fields: vec![Field {
                    access_flags: FieldAccessFlags::PUBLIC,
                    name_index: rfn,
                    descriptor_index: rfd,
                    field_type: FieldType::parse("Ljava/lang/Object;")?,
                    attributes: Vec::new(),
                }],
                ..Default::default()
            },
        )?;
        ref_cls.finalize_field_layout()?;
        let ref_obj = GcObject::try_new_instance(&gc, &ref_cls)?;
        let b_ref = BorrowedObject::from_gc_object(&ref_obj);
        let (r_off, _) = ref_cls.field_byte_offset(0)?;
        assert!(matches!(
            b_ref.try_read_referent_fast(),
            Some(BorrowedReturn::Null)
        ));
        assert_eq!(b_ref.try_referent_refers_to_fast(None), Some(true));
        b_ref.write_instance_ref_ordered(r_off as usize, Some(b_inst), Ordering::SeqCst)?;
        assert!(matches!(
            b_ref.try_read_referent_fast(),
            Some(BorrowedReturn::Object(_))
        ));
        assert!(matches!(
            b_ref.read_instance_ref_ordered(r_off as usize, Ordering::SeqCst)?,
            BorrowedReturn::Object(_)
        ));
        assert_eq!(b_ref.try_referent_refers_to_fast(Some(b_inst)), Some(true));

        // as_reference and as_reference_mut across ALL 8 primitive array types + ref array + instance.
        for base in [
            BaseType::Boolean,
            BaseType::Byte,
            BaseType::Char,
            BaseType::Short,
            BaseType::Int,
            BaseType::Long,
            BaseType::Float,
            BaseType::Double,
        ] {
            let a = GcObject::try_new_primitive_array(&gc, &base, 2)?;
            let b = BorrowedObject::from_gc_object(&a);
            assert!(b.as_reference().is_ok());
            assert!(b.as_reference_mut().is_ok());
        }
        assert!(b_inst.as_reference().is_ok());
        assert!(b_inst.as_reference_mut().is_ok());
        assert!(b_rarr.as_reference().is_ok());
        assert!(b_rarr.as_reference_mut().is_ok());
        Ok(())
    }
}
