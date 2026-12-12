//! Zero-refcount borrowed flat-heap object views for synchronous intrinsic fast paths.

use super::{
    GcObject, flat_arraycopy_prim_raw, flat_arraycopy_ref_raw, flat_header_class_ref,
    primitive_array_element_size,
};
use crate::Error::InvalidValueType;
use crate::{Result, Value};
use ristretto_gc::{
    FlatObjectKind, GarbageCollector, HeapRef, ObjectHeader, ObjectId, TYPE_ID_DOUBLE_ARRAY,
};
use std::fmt::{self, Debug};
use std::sync::Arc;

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

    /// Promotes this borrowed reference into an owning rooted [`GcObject`].
    #[inline]
    #[must_use]
    pub fn to_rooted(self) -> GcObject {
        GcObject::from_live_header_rooted(self.collector, self.header)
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
