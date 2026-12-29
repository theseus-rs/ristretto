//! Low-level raw flat Immix header, field, and array element operations.

use super::GcObject;
use crate::Error::InvalidValueType;
use crate::class::FlatFieldKind;
use crate::{Class, Result, Value};
use portable_atomic::{
    AtomicI8, AtomicI16, AtomicI32, AtomicI64, AtomicU8, AtomicU16, AtomicU32, AtomicU64,
};
use ristretto_classfile::BaseType;
use ristretto_gc::{
    FlatObjectKind, GarbageCollector, HEADER_SIZE, HeapRef, ObjectHeader, TYPE_ID_BOOLEAN_ARRAY,
    TYPE_ID_BYTE_ARRAY, TYPE_ID_CHAR_ARRAY, TYPE_ID_DOUBLE_ARRAY, TYPE_ID_FLOAT_ARRAY,
    TYPE_ID_INT_ARRAY, TYPE_ID_LONG_ARRAY, TYPE_ID_SHORT_ARRAY, align_granule,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicPtr, Ordering};

/// Maps a JVM [`BaseType`] to its fixed `TypeTable` primitive array ID (`1..=8`) and element width.
#[inline]
#[must_use]
pub const fn primitive_array_type_info(base_type: &BaseType) -> (u32, usize) {
    match base_type {
        BaseType::Boolean => (TYPE_ID_BOOLEAN_ARRAY, 1),
        BaseType::Byte => (TYPE_ID_BYTE_ARRAY, 1),
        BaseType::Char => (TYPE_ID_CHAR_ARRAY, 2),
        BaseType::Short => (TYPE_ID_SHORT_ARRAY, 2),
        BaseType::Int => (TYPE_ID_INT_ARRAY, 4),
        BaseType::Long => (TYPE_ID_LONG_ARRAY, 8),
        BaseType::Float => (TYPE_ID_FLOAT_ARRAY, 4),
        BaseType::Double => (TYPE_ID_DOUBLE_ARRAY, 8),
    }
}

/// Returns the JVM binary class name for a fixed primitive array `type_id` (`1..=8`).
#[inline]
#[must_use]
pub const fn primitive_array_class_name(type_id: u32) -> Option<&'static str> {
    match type_id {
        TYPE_ID_BOOLEAN_ARRAY => Some("[Z"),
        TYPE_ID_BYTE_ARRAY => Some("[B"),
        TYPE_ID_CHAR_ARRAY => Some("[C"),
        TYPE_ID_SHORT_ARRAY => Some("[S"),
        TYPE_ID_INT_ARRAY => Some("[I"),
        TYPE_ID_LONG_ARRAY => Some("[J"),
        TYPE_ID_FLOAT_ARRAY => Some("[F"),
        TYPE_ID_DOUBLE_ARRAY => Some("[D"),
        _ => None,
    }
}

/// Returns the element size in bytes for a fixed primitive array `type_id` (`1..=8`).
#[inline]
#[must_use]
pub const fn primitive_array_element_size(type_id: u32) -> Option<usize> {
    match type_id {
        TYPE_ID_BOOLEAN_ARRAY | TYPE_ID_BYTE_ARRAY => Some(1),
        TYPE_ID_CHAR_ARRAY | TYPE_ID_SHORT_ARRAY => Some(2),
        TYPE_ID_INT_ARRAY | TYPE_ID_FLOAT_ARRAY => Some(4),
        TYPE_ID_LONG_ARRAY | TYPE_ID_DOUBLE_ARRAY => Some(8),
        _ => None,
    }
}

/// Maximum array length matching `HotSpot`'s `MAX_ARRAY_LENGTH` (`Integer.MAX_VALUE - 2`).
///
/// Requests above this limit fail immediately with `ArrayLengthExceedsVmLimit` without attempting
/// a multi-gigabyte host allocation.
pub const MAX_ARRAY_LENGTH: usize = (i32::MAX - 2) as usize;

/// Computes the aligned flat allocation size for an array of `len` elements of `elem_size` bytes.
///
/// # Errors
/// Returns an array-length limit or out-of-memory error on length/size overflow.
#[inline]
pub fn flat_array_alloc_size(len: usize, elem_size: usize) -> Result<(usize, u32)> {
    if len > MAX_ARRAY_LENGTH {
        return Err(crate::Error::ArrayLengthExceedsVmLimit);
    }
    let aux = u32::try_from(len).map_err(|_| ristretto_gc::Error::OutOfMemory)?;
    let Some(payload) = len.checked_mul(elem_size) else {
        return Err(ristretto_gc::Error::OutOfMemory.into());
    };
    let Some(raw) = HEADER_SIZE.checked_add(payload) else {
        return Err(ristretto_gc::Error::OutOfMemory.into());
    };
    let aligned = align_granule(raw);
    if aligned < raw {
        return Err(ristretto_gc::Error::OutOfMemory.into());
    }
    Ok((aligned, aux))
}

/// Looks up the pinned [`Arc<Class>`] for any non-primitive flat `ObjectHeader` (lock-free).
///
/// # Safety
/// `header` must be null or point to a live flat JVM object/reference-array belonging to `gc`.
#[inline]
#[must_use]
pub unsafe fn flat_header_class(
    gc: &GarbageCollector,
    header: *mut ObjectHeader,
) -> Option<Arc<Class>> {
    if header.is_null() {
        return None;
    }
    // SAFETY: caller guarantees `header` is live in `gc`.
    let type_id = unsafe { (&*header).type_id };
    let desc = gc.types().get(type_id)?;
    let owner = desc.klass_owner.as_ref()?;
    owner.clone().downcast::<Class>().ok()
}

/// Borrows the pinned [`Class`] for a flat `ObjectHeader` with zero atomic refcount ops.
///
/// # Safety
/// `header` must point to a live flat JVM object/reference-array belonging to `gc`.
#[inline]
#[must_use]
pub unsafe fn flat_header_class_ref(
    gc: &GarbageCollector,
    header: *mut ObjectHeader,
) -> Option<&Class> {
    if header.is_null() {
        return None;
    }
    // SAFETY: caller guarantees `header` is live in `gc`.
    let type_id = unsafe { (&*header).type_id };
    let desc = gc.types().get(type_id)?;
    if desc.klass_token == 0 {
        return None;
    }
    // SAFETY: `desc.klass_owner` keeps the `Class` allocation alive for the lifetime of `gc`.
    Some(unsafe { &*(desc.klass_token as *const Class) })
}

/// Lock-free class name lookup directly from a live [`HeapRef`].
///
/// # Errors
/// Returns an error if the header is null or has an unregistered `type_id`.
///
/// # Safety
/// `href` must point to a live flat JVM object or array in `gc`.
#[inline]
pub unsafe fn flat_heap_ref_class_name(gc: &GarbageCollector, href: HeapRef) -> Result<String> {
    if href.is_null() {
        return Err(InvalidValueType("Null reference".to_owned()));
    }
    // SAFETY: caller guarantees `href` is live in `gc`.
    let type_id = unsafe { (&*href.0).type_id };
    if let Some(name) = primitive_array_class_name(type_id) {
        return Ok(name.to_owned());
    }
    // SAFETY: `href` is live in `gc`.
    let class = unsafe { flat_header_class_ref(gc, href.0) }
        .ok_or_else(|| InvalidValueType(format!("Unknown flat type id {type_id}")))?;
    Ok(class.name().to_owned())
}

// ---------------------------------------------------------------------------
// Direct JMM Atomic Field & Array Element Accessors on Raw `HeapRef`
// (Shared by Interpreter Fast Paths, `FlatObjectView`, and M3 JIT Helpers)
// ---------------------------------------------------------------------------

/// Reads a primitive or reference field directly at `byte_offset` from `header` using `ordering`.
///
/// # Safety
/// `header` must be a valid live flat instance in `gc` with a field of `kind` at `byte_offset`.
#[inline]
pub unsafe fn flat_read_field_ordered(
    gc: &GarbageCollector,
    header: *mut ObjectHeader,
    byte_offset: u32,
    kind: FlatFieldKind,
    ordering: Ordering,
    is_referent: bool,
) -> RawFieldValue {
    // SAFETY: `byte_offset` is a validated naturally-aligned field offset inside `header`.
    let ptr = unsafe { header.cast::<u8>().add(byte_offset as usize) };
    match kind {
        FlatFieldKind::Boolean | FlatFieldKind::Byte => {
            // SAFETY: 1-byte aligned inside live flat object.
            let v = unsafe { (&*ptr.cast::<AtomicI8>()).load(ordering) };
            RawFieldValue::Int(i32::from(v))
        }
        FlatFieldKind::Char => {
            // SAFETY: 2-byte aligned inside live flat object.
            let v = unsafe { (&*ptr.cast::<AtomicU16>()).load(ordering) };
            RawFieldValue::Int(i32::from(v))
        }
        FlatFieldKind::Short => {
            // SAFETY: 2-byte aligned inside live flat object.
            let v = unsafe { (&*ptr.cast::<AtomicI16>()).load(ordering) };
            RawFieldValue::Int(i32::from(v))
        }
        FlatFieldKind::Int => {
            // SAFETY: 4-byte aligned inside live flat object.
            let v = unsafe { (&*ptr.cast::<AtomicI32>()).load(ordering) };
            RawFieldValue::Int(v)
        }
        FlatFieldKind::Float => {
            // SAFETY: 4-byte aligned inside live flat object.
            let bits = unsafe { (&*ptr.cast::<AtomicI32>()).load(ordering) };
            RawFieldValue::Float(f32::from_bits(bits.cast_unsigned()))
        }
        FlatFieldKind::Long => {
            // SAFETY: 8-byte aligned inside live flat object.
            let v = unsafe { (&*ptr.cast::<AtomicI64>()).load(ordering) };
            RawFieldValue::Long(v)
        }
        FlatFieldKind::Double => {
            // SAFETY: 8-byte aligned inside live flat object.
            let bits = unsafe { (&*ptr.cast::<AtomicI64>()).load(ordering) };
            RawFieldValue::Double(f64::from_bits(bits.cast_unsigned()))
        }
        FlatFieldKind::Reference => {
            let raw = if is_referent {
                // SAFETY: caller identified this slot as `Reference.referent`.
                let ptr = unsafe { gc.read_referent_barrier(header, byte_offset as usize) };
                if matches!(ordering, Ordering::SeqCst) {
                    std::sync::atomic::fence(Ordering::SeqCst);
                }
                ptr
            } else {
                // Enforce at least `Ordering::Acquire` on reference loads so any reader observing
                // a newly published object synchronizes with its `ObjectHeader` initialization and
                // the `Ordering::Release` publication store in `flat_write_field_ordered`.
                let ref_ord = if matches!(ordering, Ordering::SeqCst) {
                    Ordering::SeqCst
                } else {
                    Ordering::Acquire
                };
                // SAFETY: pointer-aligned inside live flat object.
                unsafe { (&*ptr.cast::<AtomicPtr<ObjectHeader>>()).load(ref_ord) }
            };
            RawFieldValue::Object(HeapRef::from_header(raw))
        }
    }
}

/// Reads a primitive or reference field directly at `byte_offset` from `header`.
///
/// # Safety
/// `header` must be a valid live flat instance in `gc` with a field of `kind` at `byte_offset`.
#[inline]
pub unsafe fn flat_read_field_raw(
    gc: &GarbageCollector,
    header: *mut ObjectHeader,
    byte_offset: u32,
    kind: FlatFieldKind,
    volatile: bool,
    is_referent: bool,
) -> RawFieldValue {
    let ord = if volatile {
        Ordering::SeqCst
    } else {
        Ordering::Relaxed
    };
    // SAFETY: caller upholds `flat_read_field_ordered` preconditions.
    unsafe { flat_read_field_ordered(gc, header, byte_offset, kind, ord, is_referent) }
}

/// Writes a primitive or reference field directly at `byte_offset` inside `header` using
/// `ordering`, firing the SATB + generational card-mark write barrier for reference stores.
///
/// # Errors
/// Returns `InvalidValueType` if `value` does not match `kind`.
///
/// # Safety
/// `header` must be a valid live flat instance in `gc` with a field of `kind` at `byte_offset`.
#[inline]
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "Java narrowing conversions for boolean/byte/char/short fields"
)]
pub unsafe fn flat_write_field_ordered(
    gc: &GarbageCollector,
    header: *mut ObjectHeader,
    byte_offset: u32,
    kind: FlatFieldKind,
    value: RawFieldValue,
    ordering: Ordering,
    is_referent: bool,
) -> Result<()> {
    // SAFETY: `byte_offset` is a validated naturally-aligned field offset inside `header`.
    let ptr = unsafe { header.cast::<u8>().add(byte_offset as usize) };
    match (kind, value) {
        (FlatFieldKind::Boolean, RawFieldValue::Int(v)) => {
            let b = i8::from(v != 0);
            // SAFETY: 1-byte aligned inside live flat object.
            unsafe {
                (&*ptr.cast::<AtomicI8>()).store(b, ordering);
            }
            Ok(())
        }
        (FlatFieldKind::Byte, RawFieldValue::Int(v)) => {
            // SAFETY: 1-byte aligned inside live flat object.
            unsafe {
                (&*ptr.cast::<AtomicI8>()).store(v as i8, ordering);
            }
            Ok(())
        }
        (FlatFieldKind::Char, RawFieldValue::Int(v)) => {
            // SAFETY: 2-byte aligned inside live flat object.
            unsafe {
                (&*ptr.cast::<AtomicU16>()).store(v as u16, ordering);
            }
            Ok(())
        }
        (FlatFieldKind::Short, RawFieldValue::Int(v)) => {
            // SAFETY: 2-byte aligned inside live flat object.
            unsafe {
                (&*ptr.cast::<AtomicI16>()).store(v as i16, ordering);
            }
            Ok(())
        }
        (FlatFieldKind::Int, RawFieldValue::Int(v)) => {
            // SAFETY: 4-byte aligned inside live flat object.
            unsafe {
                (&*ptr.cast::<AtomicI32>()).store(v, ordering);
            }
            Ok(())
        }
        (FlatFieldKind::Float, RawFieldValue::Float(v)) => {
            // SAFETY: 4-byte aligned inside live flat object.
            unsafe {
                (&*ptr.cast::<AtomicI32>()).store(v.to_bits().cast_signed(), ordering);
            }
            Ok(())
        }
        (FlatFieldKind::Long, RawFieldValue::Long(v)) => {
            // SAFETY: 8-byte aligned inside live flat object.
            unsafe {
                (&*ptr.cast::<AtomicI64>()).store(v, ordering);
            }
            Ok(())
        }
        (FlatFieldKind::Double, RawFieldValue::Double(v)) => {
            // SAFETY: 8-byte aligned inside live flat object.
            unsafe {
                (&*ptr.cast::<AtomicI64>()).store(v.to_bits().cast_signed(), ordering);
            }
            Ok(())
        }
        (FlatFieldKind::Reference, RawFieldValue::Object(new_ref)) => {
            if is_referent {
                // SAFETY: caller identified this slot as `Reference.referent`.
                unsafe {
                    gc.write_referent_barrier(header, byte_offset as usize, new_ref.0);
                }
                if matches!(ordering, Ordering::SeqCst) {
                    std::sync::atomic::fence(Ordering::SeqCst);
                }
                return Ok(());
            }
            let seq_cst = matches!(ordering, Ordering::SeqCst);
            // SAFETY: pointer-aligned inside live flat object.
            let slot = unsafe { &*ptr.cast::<AtomicPtr<ObjectHeader>>() };
            let old = if gc.satb_is_active() {
                slot.swap(
                    new_ref.0,
                    if seq_cst {
                        Ordering::SeqCst
                    } else {
                        Ordering::AcqRel
                    },
                )
            } else {
                slot.store(
                    new_ref.0,
                    if seq_cst {
                        Ordering::SeqCst
                    } else {
                        Ordering::Release
                    },
                );
                std::ptr::null_mut()
            };
            if !old.is_null() || !new_ref.is_null() {
                let slot_addr = (header as usize).saturating_add(byte_offset as usize);
                // `write_barrier_ref` issues a `SeqCst` fence before checking/dirtying the card,
                // closing the Dekker store-load race against concurrent card clearing.
                gc.write_barrier_ref(HeapRef(header), slot_addr, HeapRef(old));
            }
            Ok(())
        }
        _ => Err(InvalidValueType(format!(
            "Incompatible value for flat field kind {kind:?}"
        ))),
    }
}

/// Writes a primitive or reference field directly at `byte_offset` inside `header`,
/// firing the SATB + generational card-mark write barrier for reference stores.
///
/// # Errors
/// Returns `InvalidValueType` if `value` does not match `kind`.
///
/// # Safety
/// `header` must be a valid live flat instance in `gc` with a field of `kind` at `byte_offset`.
#[inline]
pub unsafe fn flat_write_field_raw(
    gc: &GarbageCollector,
    header: *mut ObjectHeader,
    byte_offset: u32,
    kind: FlatFieldKind,
    value: RawFieldValue,
    volatile: bool,
    is_referent: bool,
) -> Result<()> {
    let ord = if volatile {
        Ordering::SeqCst
    } else {
        Ordering::Relaxed
    };
    // SAFETY: caller upholds `flat_write_field_ordered` preconditions.
    unsafe { flat_write_field_ordered(gc, header, byte_offset, kind, value, ord, is_referent) }
}

/// Reads element `index` from a flat reference array (`AtomicPtr<ObjectHeader>`) with at least
/// `ordering` memory ordering (minimum `Ordering::Acquire`).
///
/// # Safety
/// `header` must point to a live flat reference array and `index < (*header).aux as usize`.
#[inline]
#[must_use]
pub unsafe fn flat_read_ref_elem_ordered(
    header: *mut ObjectHeader,
    index: usize,
    ordering: Ordering,
) -> HeapRef {
    let ref_ord = if matches!(ordering, Ordering::SeqCst) {
        Ordering::SeqCst
    } else {
        Ordering::Acquire
    };
    // SAFETY: inline payload starts at `header + HEADER_SIZE` and `index < len`.
    let slot = unsafe {
        &*ObjectHeader::payload_ptr(header)
            .cast::<AtomicPtr<ObjectHeader>>()
            .add(index)
    };
    HeapRef::from_header(slot.load(ref_ord))
}

/// Reads element `index` from a flat reference array (`AtomicPtr<ObjectHeader>`).
///
/// # Safety
/// `header` must point to a live flat reference array and `index < (*header).aux as usize`.
#[inline]
#[must_use]
pub unsafe fn flat_read_ref_elem(header: *mut ObjectHeader, index: usize) -> HeapRef {
    // SAFETY: caller upholds `flat_read_ref_elem_ordered` preconditions.
    unsafe { flat_read_ref_elem_ordered(header, index, Ordering::Acquire) }
}

/// Writes element `index` in a flat reference array with SATB + generational card barrier and
/// at least `ordering` memory ordering (upgraded to `SeqCst` when requested, minimum `Release`).
///
/// # Safety
/// `header` must point to a live flat reference array in `gc` and `index < (*header).aux as usize`.
#[inline]
pub unsafe fn flat_write_ref_elem_ordered(
    gc: &GarbageCollector,
    header: *mut ObjectHeader,
    index: usize,
    new_ref: HeapRef,
    ordering: Ordering,
) {
    let seq_cst = matches!(ordering, Ordering::SeqCst);
    // SAFETY: inline payload starts at `header + HEADER_SIZE` and `index < len`.
    let slot = unsafe {
        &*ObjectHeader::payload_ptr(header)
            .cast::<AtomicPtr<ObjectHeader>>()
            .add(index)
    };
    let old = if gc.satb_is_active() {
        slot.swap(
            new_ref.0,
            if seq_cst {
                Ordering::SeqCst
            } else {
                Ordering::AcqRel
            },
        )
    } else {
        slot.store(
            new_ref.0,
            if seq_cst {
                Ordering::SeqCst
            } else {
                Ordering::Release
            },
        );
        std::ptr::null_mut()
    };
    if !old.is_null() || !new_ref.is_null() {
        let slot_addr =
            (header as usize).saturating_add(HEADER_SIZE + index * size_of::<HeapRef>());
        // `write_barrier_ref` issues a `SeqCst` fence before checking/dirtying the card,
        // closing the Dekker store-load race against concurrent card clearing.
        gc.write_barrier_ref(HeapRef(header), slot_addr, HeapRef(old));
    }
}

/// Writes element `index` in a flat reference array with SATB + generational card barrier.
///
/// # Safety
/// `header` must point to a live flat reference array in `gc` and `index < (*header).aux as usize`.
#[inline]
pub unsafe fn flat_write_ref_elem(
    gc: &GarbageCollector,
    header: *mut ObjectHeader,
    index: usize,
    new_ref: HeapRef,
) {
    // SAFETY: caller upholds `flat_write_ref_elem_ordered` preconditions.
    unsafe { flat_write_ref_elem_ordered(gc, header, index, new_ref, Ordering::Release) }
}

/// Outcome of a lock-free direct flat array access on an unrooted [`HeapRef`].
#[derive(Clone, Copy, Debug)]
pub enum FastArrayAccess<T> {
    /// Element read or written successfully.
    Ok(T),
    /// Index was negative or `>= length`.
    OutOfBounds { index: i32, length: usize },
    /// Object was not the expected array type (caller formats the error message).
    WrongType,
}

/// Outcome of a lock-free fast-path `aastore` on an unrooted [`HeapRef`].
#[derive(Clone, Copy, Debug)]
pub enum FastRefStore {
    /// Store succeeded with SATB + generational card write barrier.
    Stored,
    /// Array index was negative or `>= length`.
    OutOfBounds { index: i32, length: usize },
    /// Needs full subtype checking or error formatting on the async slow path.
    SlowPath,
}

/// Returns the length of any flat primitive or reference array, or `None` for a non-array instance.
///
/// # Safety
/// `href` must be non-null and point to a live flat JVM object in `gc`.
#[inline]
#[must_use]
pub unsafe fn flat_array_length_raw(gc: &GarbageCollector, href: HeapRef) -> Option<usize> {
    // SAFETY: caller guarantees `href` is live in `gc`.
    let hdr = unsafe { &*href.0 };
    let type_id = hdr.type_id;
    if (TYPE_ID_BOOLEAN_ARRAY..=TYPE_ID_DOUBLE_ARRAY).contains(&type_id) {
        return Some(hdr.aux as usize);
    }
    let desc = gc.types().get(type_id)?;
    matches!(desc.kind, FlatObjectKind::ReferenceArray).then(|| hdr.aux as usize)
}

/// JVM primitive array element types supporting `Ordering::Relaxed` atomic loads and stores on
/// shared Immix heap memory (eliminating Rust data-race UB across concurrent JVM threads).
pub trait AtomicPrimitiveElement: Copy {
    /// Atomically loads one naturally aligned element from `ptr` with `Ordering::Relaxed`.
    ///
    /// # Safety
    /// `ptr` must be non-null, naturally aligned for `Self`, and point to valid initialized
    /// shared heap storage.
    unsafe fn atomic_load_relaxed(ptr: *const Self) -> Self;

    /// Atomically stores `value` to `ptr` with `Ordering::Relaxed`.
    ///
    /// # Safety
    /// `ptr` must be non-null, naturally aligned for `Self`, and point to valid shared heap
    /// storage.
    unsafe fn atomic_store_relaxed(ptr: *mut Self, value: Self);
}

impl AtomicPrimitiveElement for i8 {
    #[inline]
    unsafe fn atomic_load_relaxed(ptr: *const Self) -> Self {
        // SAFETY: caller guarantees `ptr` is valid and 1-byte aligned inside live heap memory.
        unsafe { (&*ptr.cast::<AtomicI8>()).load(Ordering::Relaxed) }
    }

    #[inline]
    unsafe fn atomic_store_relaxed(ptr: *mut Self, value: Self) {
        // SAFETY: caller guarantees `ptr` is valid and 1-byte aligned inside live heap memory.
        unsafe { (&*ptr.cast::<AtomicI8>()).store(value, Ordering::Relaxed) }
    }
}

impl AtomicPrimitiveElement for u8 {
    #[inline]
    unsafe fn atomic_load_relaxed(ptr: *const Self) -> Self {
        // SAFETY: caller guarantees `ptr` is valid and 1-byte aligned inside live heap memory.
        unsafe { (&*ptr.cast::<AtomicU8>()).load(Ordering::Relaxed) }
    }

    #[inline]
    unsafe fn atomic_store_relaxed(ptr: *mut Self, value: Self) {
        // SAFETY: caller guarantees `ptr` is valid and 1-byte aligned inside live heap memory.
        unsafe { (&*ptr.cast::<AtomicU8>()).store(value, Ordering::Relaxed) }
    }
}

impl AtomicPrimitiveElement for i16 {
    #[inline]
    unsafe fn atomic_load_relaxed(ptr: *const Self) -> Self {
        // SAFETY: caller guarantees `ptr` is valid and 2-byte aligned inside live heap memory.
        unsafe { (&*ptr.cast::<AtomicI16>()).load(Ordering::Relaxed) }
    }

    #[inline]
    unsafe fn atomic_store_relaxed(ptr: *mut Self, value: Self) {
        // SAFETY: caller guarantees `ptr` is valid and 2-byte aligned inside live heap memory.
        unsafe { (&*ptr.cast::<AtomicI16>()).store(value, Ordering::Relaxed) }
    }
}

impl AtomicPrimitiveElement for u16 {
    #[inline]
    unsafe fn atomic_load_relaxed(ptr: *const Self) -> Self {
        // SAFETY: caller guarantees `ptr` is valid and 2-byte aligned inside live heap memory.
        unsafe { (&*ptr.cast::<AtomicU16>()).load(Ordering::Relaxed) }
    }

    #[inline]
    unsafe fn atomic_store_relaxed(ptr: *mut Self, value: Self) {
        // SAFETY: caller guarantees `ptr` is valid and 2-byte aligned inside live heap memory.
        unsafe { (&*ptr.cast::<AtomicU16>()).store(value, Ordering::Relaxed) }
    }
}

impl AtomicPrimitiveElement for i32 {
    #[inline]
    unsafe fn atomic_load_relaxed(ptr: *const Self) -> Self {
        // SAFETY: caller guarantees `ptr` is valid and 4-byte aligned inside live heap memory.
        unsafe { (&*ptr.cast::<AtomicI32>()).load(Ordering::Relaxed) }
    }

    #[inline]
    unsafe fn atomic_store_relaxed(ptr: *mut Self, value: Self) {
        // SAFETY: caller guarantees `ptr` is valid and 4-byte aligned inside live heap memory.
        unsafe { (&*ptr.cast::<AtomicI32>()).store(value, Ordering::Relaxed) }
    }
}

impl AtomicPrimitiveElement for u32 {
    #[inline]
    unsafe fn atomic_load_relaxed(ptr: *const Self) -> Self {
        // SAFETY: caller guarantees `ptr` is valid and 4-byte aligned inside live heap memory.
        unsafe { (&*ptr.cast::<AtomicU32>()).load(Ordering::Relaxed) }
    }

    #[inline]
    unsafe fn atomic_store_relaxed(ptr: *mut Self, value: Self) {
        // SAFETY: caller guarantees `ptr` is valid and 4-byte aligned inside live heap memory.
        unsafe { (&*ptr.cast::<AtomicU32>()).store(value, Ordering::Relaxed) }
    }
}

impl AtomicPrimitiveElement for i64 {
    #[inline]
    unsafe fn atomic_load_relaxed(ptr: *const Self) -> Self {
        // SAFETY: caller guarantees `ptr` is valid and 8-byte aligned inside live heap memory.
        unsafe { (&*ptr.cast::<AtomicI64>()).load(Ordering::Relaxed) }
    }

    #[inline]
    unsafe fn atomic_store_relaxed(ptr: *mut Self, value: Self) {
        // SAFETY: caller guarantees `ptr` is valid and 8-byte aligned inside live heap memory.
        unsafe { (&*ptr.cast::<AtomicI64>()).store(value, Ordering::Relaxed) }
    }
}

impl AtomicPrimitiveElement for u64 {
    #[inline]
    unsafe fn atomic_load_relaxed(ptr: *const Self) -> Self {
        // SAFETY: caller guarantees `ptr` is valid and 8-byte aligned inside live heap memory.
        unsafe { (&*ptr.cast::<AtomicU64>()).load(Ordering::Relaxed) }
    }

    #[inline]
    unsafe fn atomic_store_relaxed(ptr: *mut Self, value: Self) {
        // SAFETY: caller guarantees `ptr` is valid and 8-byte aligned inside live heap memory.
        unsafe { (&*ptr.cast::<AtomicU64>()).store(value, Ordering::Relaxed) }
    }
}

impl AtomicPrimitiveElement for f32 {
    #[inline]
    unsafe fn atomic_load_relaxed(ptr: *const Self) -> Self {
        // SAFETY: caller guarantees `ptr` is valid and 4-byte aligned inside live heap memory.
        let bits = unsafe { (&*ptr.cast::<AtomicU32>()).load(Ordering::Relaxed) };
        Self::from_bits(bits)
    }

    #[inline]
    unsafe fn atomic_store_relaxed(ptr: *mut Self, value: Self) {
        // SAFETY: caller guarantees `ptr` is valid and 4-byte aligned inside live heap memory.
        unsafe { (&*ptr.cast::<AtomicU32>()).store(value.to_bits(), Ordering::Relaxed) }
    }
}

impl AtomicPrimitiveElement for f64 {
    #[inline]
    unsafe fn atomic_load_relaxed(ptr: *const Self) -> Self {
        // SAFETY: caller guarantees `ptr` is valid and 8-byte aligned inside live heap memory.
        let bits = unsafe { (&*ptr.cast::<AtomicU64>()).load(Ordering::Relaxed) };
        Self::from_bits(bits)
    }

    #[inline]
    unsafe fn atomic_store_relaxed(ptr: *mut Self, value: Self) {
        // SAFETY: caller guarantees `ptr` is valid and 8-byte aligned inside live heap memory.
        unsafe { (&*ptr.cast::<AtomicU64>()).store(value.to_bits(), Ordering::Relaxed) }
    }
}

/// Lock-free direct primitive array element read on an unrooted [`HeapRef`] using `Relaxed`
/// hardware atomics.
///
/// # Safety
/// `href` must be non-null and point to a live flat JVM object.
#[inline]
#[must_use]
pub unsafe fn flat_read_prim_elem_raw<T: AtomicPrimitiveElement>(
    href: HeapRef,
    expected_type_id: u32,
    index: i32,
) -> FastArrayAccess<T> {
    // SAFETY: caller guarantees `href` is live.
    let hdr = unsafe { &*href.0 };
    if hdr.type_id != expected_type_id {
        return FastArrayAccess::WrongType;
    }
    let length = hdr.aux as usize;
    let Ok(idx) = usize::try_from(index) else {
        return FastArrayAccess::OutOfBounds { index, length };
    };
    if idx >= length {
        return FastArrayAccess::OutOfBounds { index, length };
    }
    // SAFETY: `idx < length` inside live primitive array of naturally aligned `T`.
    let val =
        unsafe { T::atomic_load_relaxed(ObjectHeader::payload_ptr(href.0).cast::<T>().add(idx)) };
    FastArrayAccess::Ok(val)
}

/// Lock-free direct primitive array element write on an unrooted [`HeapRef`] using `Relaxed`
/// hardware atomics.
///
/// # Safety
/// `href` must be non-null and point to a live flat JVM object.
#[inline]
#[must_use]
pub unsafe fn flat_write_prim_elem_raw<T: AtomicPrimitiveElement>(
    href: HeapRef,
    expected_type_id: u32,
    index: i32,
    value: T,
) -> FastArrayAccess<()> {
    // SAFETY: caller guarantees `href` is live.
    let hdr = unsafe { &*href.0 };
    if hdr.type_id != expected_type_id {
        return FastArrayAccess::WrongType;
    }
    let length = hdr.aux as usize;
    let Ok(idx) = usize::try_from(index) else {
        return FastArrayAccess::OutOfBounds { index, length };
    };
    if idx >= length {
        return FastArrayAccess::OutOfBounds { index, length };
    }
    // SAFETY: `idx < length` inside live primitive array of naturally aligned `T`.
    unsafe {
        T::atomic_store_relaxed(
            ObjectHeader::payload_ptr(href.0).cast::<T>().add(idx),
            value,
        );
    }
    FastArrayAccess::Ok(())
}

/// Lock-free direct `baload` on a flat `byte[]` or `boolean[]` [`HeapRef`] using `Relaxed`
/// hardware atomics.
///
/// # Safety
/// `href` must be non-null and point to a live flat JVM object.
#[inline]
#[must_use]
pub unsafe fn flat_read_byte_elem_raw(href: HeapRef, index: i32) -> FastArrayAccess<i8> {
    // SAFETY: caller guarantees `href` is live.
    let hdr = unsafe { &*href.0 };
    if hdr.type_id != TYPE_ID_BYTE_ARRAY && hdr.type_id != TYPE_ID_BOOLEAN_ARRAY {
        return FastArrayAccess::WrongType;
    }
    let length = hdr.aux as usize;
    let Ok(idx) = usize::try_from(index) else {
        return FastArrayAccess::OutOfBounds { index, length };
    };
    if idx >= length {
        return FastArrayAccess::OutOfBounds { index, length };
    }
    // SAFETY: `idx < length` inside live byte/boolean array.
    let val = unsafe {
        (&*ObjectHeader::payload_ptr(href.0)
            .cast::<AtomicI8>()
            .add(idx))
            .load(Ordering::Relaxed)
    };
    FastArrayAccess::Ok(val)
}

/// Lock-free direct `bastore` on a flat `byte[]` or `boolean[]` [`HeapRef`] using `Relaxed`
/// hardware atomics.
///
/// # Safety
/// `href` must be non-null and point to a live flat JVM object.
#[inline]
#[must_use]
#[expect(
    clippy::cast_possible_truncation,
    reason = "JVM bastore truncates i32 to i8"
)]
pub unsafe fn flat_write_byte_elem_raw(
    href: HeapRef,
    index: i32,
    value: i32,
) -> FastArrayAccess<()> {
    // SAFETY: caller guarantees `href` is live.
    let hdr = unsafe { &*href.0 };
    let masked = match hdr.type_id {
        TYPE_ID_BOOLEAN_ARRAY => (value & 1) as i8,
        TYPE_ID_BYTE_ARRAY => value as i8,
        _ => return FastArrayAccess::WrongType,
    };
    let length = hdr.aux as usize;
    let Ok(idx) = usize::try_from(index) else {
        return FastArrayAccess::OutOfBounds { index, length };
    };
    if idx >= length {
        return FastArrayAccess::OutOfBounds { index, length };
    }
    // SAFETY: `idx < length` inside live byte/boolean array.
    unsafe {
        (&*ObjectHeader::payload_ptr(href.0)
            .cast::<AtomicI8>()
            .add(idx))
            .store(masked, Ordering::Relaxed);
    }
    FastArrayAccess::Ok(())
}

/// Lock-free direct `aaload` on a flat reference array [`HeapRef`].
///
/// # Safety
/// `href` must be non-null and point to a live flat JVM object in `gc`.
#[inline]
#[must_use]
pub unsafe fn flat_read_ref_elem_checked(
    gc: &GarbageCollector,
    href: HeapRef,
    index: i32,
) -> FastArrayAccess<HeapRef> {
    // SAFETY: caller guarantees `href` is live in `gc`.
    let hdr = unsafe { &*href.0 };
    let type_id = hdr.type_id;
    if type_id <= TYPE_ID_DOUBLE_ARRAY {
        return FastArrayAccess::WrongType;
    }
    let Some(desc) = gc.types().get(type_id) else {
        return FastArrayAccess::WrongType;
    };
    if !matches!(desc.kind, FlatObjectKind::ReferenceArray) {
        return FastArrayAccess::WrongType;
    }
    let length = hdr.aux as usize;
    let Ok(idx) = usize::try_from(index) else {
        return FastArrayAccess::OutOfBounds { index, length };
    };
    if idx >= length {
        return FastArrayAccess::OutOfBounds { index, length };
    }
    // SAFETY: `idx < length` inside live flat reference array.
    FastArrayAccess::Ok(unsafe { flat_read_ref_elem(href.0, idx) })
}

/// Lock-free synchronous fast-path `aastore` when the store is trivially type-safe
/// (`null`, `Object[]`, `Object[][]` with any non-primitive-1D array, or exact 1D/N-D component
/// class identity match).
///
/// # Safety
/// `arr` must be non-null and live in `gc`; `val` must be null or live in `gc`.
#[inline]
#[must_use]
pub unsafe fn flat_try_write_ref_elem_fast(
    gc: &GarbageCollector,
    arr: HeapRef,
    index: i32,
    val: HeapRef,
) -> FastRefStore {
    // SAFETY: caller guarantees `arr` is live in `gc`.
    let hdr = unsafe { &*arr.0 };
    let arr_type_id = hdr.type_id;
    if arr_type_id <= TYPE_ID_DOUBLE_ARRAY {
        return FastRefStore::SlowPath;
    }
    let Some(desc) = gc.types().get(arr_type_id) else {
        return FastRefStore::SlowPath;
    };
    if !matches!(desc.kind, FlatObjectKind::ReferenceArray) || desc.klass_token == 0 {
        return FastRefStore::SlowPath;
    }
    let length = hdr.aux as usize;
    let Ok(idx) = usize::try_from(index) else {
        return FastRefStore::OutOfBounds { index, length };
    };
    if idx >= length {
        return FastRefStore::OutOfBounds { index, length };
    }
    if !val.is_null() {
        // SAFETY: `desc.klass_owner` keeps the array `Class` alive for `gc`.
        let arr_class = unsafe { &*(desc.klass_token as *const Class) };
        let arr_name = arr_class.name();
        if arr_name != "[Ljava/lang/Object;" {
            let arr_dims = arr_class.array_dimensions();
            if arr_dims == 1 {
                let Some(base_class) = arr_class.array_base_class() else {
                    return FastRefStore::SlowPath;
                };
                // SAFETY: caller guarantees `val` is live in `gc`.
                let Some(val_class) = (unsafe { flat_header_class_ref(gc, val.0) }) else {
                    return FastRefStore::SlowPath;
                };
                if !std::ptr::eq(Arc::as_ptr(base_class), std::ptr::from_ref(val_class)) {
                    return FastRefStore::SlowPath;
                }
            } else if arr_dims >= 2 {
                // SAFETY: caller guarantees `val` is live in `gc`.
                if !unsafe {
                    fast_nd_array_store_compatible(gc, arr_class, arr_name, arr_dims, val)
                } {
                    return FastRefStore::SlowPath;
                }
            } else {
                return FastRefStore::SlowPath;
            }
        }
    }
    // SAFETY: `idx < length` and type check passed.
    unsafe {
        flat_write_ref_elem(gc, arr.0, idx, val);
    }
    FastRefStore::Stored
}

/// Fast-path assignability check for storing non-null `val` into an `arr_dims`-dimensional
/// (`arr_dims >= 2`) reference array `arr_class`.
///
/// # Safety
/// `val` must be non-null and live in `gc`.
#[inline]
unsafe fn fast_nd_array_store_compatible(
    gc: &GarbageCollector,
    arr_class: &Class,
    arr_name: &str,
    arr_dims: usize,
    val: HeapRef,
) -> bool {
    // SAFETY: caller guarantees `val` is non-null and live in `gc`.
    let val_type_id = unsafe { (&*val.0).type_id };
    if val_type_id <= TYPE_ID_DOUBLE_ARRAY {
        // 1D primitive array (`[Z..[D`) is only assignable to its exact 2D primitive array (`[[Z..[[D`).
        return arr_dims == 2
            && primitive_array_class_name(val_type_id).is_some_and(|prim_name| {
                arr_name.as_bytes().get(1..) == Some(prim_name.as_bytes())
            });
    }
    // SAFETY: `val` is live in `gc` with `val_type_id > TYPE_ID_DOUBLE_ARRAY`.
    let Some(val_class) = (unsafe { flat_header_class_ref(gc, val.0) }) else {
        return false;
    };
    if arr_dims == 2 && arr_name == "[[Ljava/lang/Object;" {
        // Every non-1D-primitive array (`[LFoo;`, `[[I`, `[[LFoo;`, ...) is assignable to `Object[]`.
        return val_class.is_array();
    }
    if val_class.array_dimensions() != arr_dims - 1 {
        return false;
    }
    let val_name = val_class.name();
    let arr_is_ref = arr_name.ends_with(';');
    let val_is_ref = val_name.ends_with(';');
    if arr_is_ref && val_is_ref {
        if let (Some(arr_base), Some(val_base)) =
            (arr_class.array_base_class(), val_class.array_base_class())
        {
            return Arc::ptr_eq(arr_base, val_base);
        }
        return false;
    }
    !arr_is_ref && !val_is_ref && arr_name.as_bytes().get(1..) == Some(val_name.as_bytes())
}

/// Lightweight unrooted `Copy` value used for direct flat field reads/writes on raw `HeapRef`s.
#[derive(Clone, Copy, Debug)]
pub enum RawFieldValue {
    Int(i32),
    Long(i64),
    Float(f32),
    Double(f64),
    Object(HeapRef),
}

impl RawFieldValue {
    /// Converts a [`RawFieldValue`] into a rooted [`Value`].
    #[inline]
    #[must_use]
    pub fn into_value(self, gc: &Arc<GarbageCollector>) -> Value {
        match self {
            Self::Int(v) => Value::Int(v),
            Self::Long(v) => Value::Long(v),
            Self::Float(v) => Value::Float(v),
            Self::Double(v) => Value::Double(v),
            Self::Object(href) => Value::Object(GcObject::from_heap_ref_rooted(gc, href)),
        }
    }

    /// Borrows a [`Value`] as an unrooted [`RawFieldValue`].
    ///
    /// # Errors
    /// Returns an error for `Value::Unused`.
    #[inline]
    pub fn from_value(value: &Value) -> Result<Self> {
        match value {
            Value::Int(v) => Ok(Self::Int(*v)),
            Value::Long(v) => Ok(Self::Long(*v)),
            Value::Float(v) => Ok(Self::Float(*v)),
            Value::Double(v) => Ok(Self::Double(*v)),
            Value::Object(opt) => Ok(Self::Object(
                opt.as_ref().map_or(HeapRef::NULL, GcObject::heap_ref),
            )),
            Value::Unused => Err(InvalidValueType("Unexpected unused slot value".to_owned())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Class;
    use ristretto_classfile::{BaseType, ClassAccessFlags, ClassFile, ConstantPool};
    use ristretto_gc::GarbageCollector;

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "exercises raw field/array ops, overflow guards, atomics, and fast ref store"
    )]
    fn test_raw_ops_overflow_nulls_atomics_and_fast_ref_store() -> Result<()> {
        let gc = GarbageCollector::new();

        // flat_array_alloc_size overflow guards.
        assert!(flat_array_alloc_size(usize::MAX, 4).is_err());
        assert!(flat_array_alloc_size(usize::MAX - 4, 1).is_err());

        // RawFieldValue::from_value rejects Value::Unused.
        assert!(RawFieldValue::from_value(&Value::Unused).is_err());

        // Null header helpers.
        // SAFETY: null header is explicitly checked and returns None / Err.
        unsafe {
            assert!(flat_header_class_ref(&gc, std::ptr::null_mut()).is_none());
            assert!(flat_heap_ref_class_name(&gc, HeapRef::NULL).is_err());
        }

        // AtomicPrimitiveElement for i8 and u8.
        let mut signed_byte = 12i8;
        let mut unsigned_byte = 34u8;
        // SAFETY: stack locals are valid and 1-byte aligned.
        unsafe {
            i8::atomic_store_relaxed(&raw mut signed_byte, -5);
            assert_eq!(i8::atomic_load_relaxed(&raw const signed_byte), -5);
            u8::atomic_store_relaxed(&raw mut unsigned_byte, 99);
            assert_eq!(u8::atomic_load_relaxed(&raw const unsigned_byte), 99);
        }

        // flat_heap_ref_class_name on primitive array and instance.
        let byte_arr = GcObject::try_new_primitive_array(&gc, &BaseType::Byte, 4)?;
        let mut cp = ConstantPool::new();
        let obj_idx = cp.add_class("RawOpObj")?;
        let obj_cls = Class::from(
            None,
            ClassFile {
                access_flags: ClassAccessFlags::PUBLIC,
                constant_pool: cp,
                this_class: obj_idx,
                ..Default::default()
            },
        )?;
        obj_cls.finalize_field_layout()?;
        let inst = GcObject::try_new_instance(&gc, &obj_cls)?;
        // SAFETY: `byte_arr` and `inst` are live rooted objects in `gc`.
        unsafe {
            assert_eq!(flat_heap_ref_class_name(&gc, byte_arr.heap_ref())?, "[B");
            assert_eq!(flat_heap_ref_class_name(&gc, inst.heap_ref())?, "RawOpObj");
        }

        // fast_ref_array_store rejection & OOB paths.
        let mut rcp = ConstantPool::new();
        let r_idx = rcp.add_class("[LRawOpObj;")?;
        let arr_cls = Class::from(
            None,
            ClassFile {
                constant_pool: rcp,
                this_class: r_idx,
                ..Default::default()
            },
        )?;
        let ref_arr = GcObject::try_new_reference_array(&gc, &arr_cls, 2)?;
        // SAFETY: `byte_arr`, `inst`, and `ref_arr` are live rooted objects in `gc`.
        unsafe {
            assert!(matches!(
                flat_try_write_ref_elem_fast(&gc, byte_arr.heap_ref(), 0, HeapRef::NULL),
                FastRefStore::SlowPath
            ));
            assert!(matches!(
                flat_try_write_ref_elem_fast(&gc, inst.heap_ref(), 0, HeapRef::NULL),
                FastRefStore::SlowPath
            ));
            assert!(matches!(
                flat_try_write_ref_elem_fast(&gc, ref_arr.heap_ref(), -1, HeapRef::NULL),
                FastRefStore::OutOfBounds { .. }
            ));
            assert!(matches!(
                flat_try_write_ref_elem_fast(&gc, ref_arr.heap_ref(), 5, HeapRef::NULL),
                FastRefStore::OutOfBounds { .. }
            ));
        }

        // flat_read_field_raw / flat_write_field_raw with volatile (SeqCst) + incompatible value type.
        let mut fcp = ConstantPool::new();
        let f_cls_idx = fcp.add_class("SeqCstObj")?;
        let field_name_idx = fcp.add_utf8("v")?;
        let field_desc_idx = fcp.add_utf8("I")?;
        let f_cls = Class::from(
            None,
            ClassFile {
                access_flags: ClassAccessFlags::PUBLIC,
                constant_pool: fcp,
                this_class: f_cls_idx,
                fields: vec![ristretto_classfile::Field {
                    access_flags: ristretto_classfile::FieldAccessFlags::PUBLIC,
                    name_index: field_name_idx,
                    descriptor_index: field_desc_idx,
                    field_type: ristretto_classfile::FieldType::parse("I")?,
                    attributes: Vec::new(),
                }],
                ..Default::default()
            },
        )?;
        f_cls.finalize_field_layout()?;
        let f_inst = GcObject::try_new_instance(&gc, &f_cls)?;
        let (off, kind) = f_cls.field_byte_offset(0)?;
        // SAFETY: `f_inst` is rooted and `off` is a valid `Int` field offset.
        unsafe {
            flat_write_field_raw(
                &gc,
                f_inst.header_ptr(),
                off,
                kind,
                RawFieldValue::Int(77),
                true,
                false,
            )?;
            let read_back = flat_read_field_raw(&gc, f_inst.header_ptr(), off, kind, true, false);
            assert!(matches!(read_back, RawFieldValue::Int(77)));
            assert!(
                flat_write_field_raw(
                    &gc,
                    f_inst.header_ptr(),
                    off,
                    kind,
                    RawFieldValue::Long(1),
                    false,
                    false,
                )
                .is_err()
            );
        }

        // flat_array_alloc_size overflow/limit guards + null header helpers + SeqCst ref elem helpers.
        assert!(flat_array_alloc_size(MAX_ARRAY_LENGTH + 1, 1).is_err());
        assert!(flat_array_alloc_size(usize::MAX, 8).is_err());
        // SAFETY: null pointers are explicitly checked and handled.
        unsafe {
            assert!(flat_header_class(&gc, std::ptr::null_mut()).is_none());
            assert!(flat_header_class_ref(&gc, std::ptr::null_mut()).is_none());
            assert!(flat_heap_ref_class_name(&gc, HeapRef::NULL).is_err());

            flat_write_ref_elem_ordered(
                &gc,
                ref_arr.header_ptr(),
                0,
                inst.heap_ref(),
                Ordering::SeqCst,
            );
            assert_eq!(
                flat_read_ref_elem_ordered(ref_arr.header_ptr(), 0, Ordering::SeqCst),
                inst.heap_ref()
            );

            // flat_read_ref_elem_checked: WrongType (prim array, instance), OutOfBounds, Ok.
            assert!(matches!(
                flat_read_ref_elem_checked(&gc, byte_arr.heap_ref(), 0),
                FastArrayAccess::WrongType
            ));
            assert!(matches!(
                flat_read_ref_elem_checked(&gc, inst.heap_ref(), 0),
                FastArrayAccess::WrongType
            ));
            assert!(matches!(
                flat_read_ref_elem_checked(&gc, ref_arr.heap_ref(), -1),
                FastArrayAccess::OutOfBounds { .. }
            ));
            assert!(matches!(
                flat_read_ref_elem_checked(&gc, ref_arr.heap_ref(), 5),
                FastArrayAccess::OutOfBounds { .. }
            ));
            assert!(matches!(
                flat_read_ref_elem_checked(&gc, ref_arr.heap_ref(), 0),
                FastArrayAccess::Ok(_)
            ));
        }

        // flat_try_write_ref_elem_fast: Object[], Object[][], [[I, [[LRawOpObj; (compatible & incompatible).
        let make_arr_cls = |name: &str, base: Option<Arc<Class>>| -> Result<Arc<Class>> {
            let mut cp = ConstantPool::new();
            let idx = cp.add_class(name)?;
            Class::from_array(
                None,
                ClassFile {
                    constant_pool: cp,
                    this_class: idx,
                    ..Default::default()
                },
                base,
            )
        };
        let obj_arr_cls = make_arr_cls("[Ljava/lang/Object;", None)?;
        let obj_2d_cls = make_arr_cls("[[Ljava/lang/Object;", None)?;
        let int_2d_cls = make_arr_cls("[[I", None)?;
        let ref_1d_cls = make_arr_cls("[LRawOpObj;", Some(Arc::clone(&f_cls)))?;
        let ref_2d_cls = make_arr_cls("[[LRawOpObj;", Some(Arc::clone(&f_cls)))?;

        let obj_arr = GcObject::try_new_reference_array(&gc, &obj_arr_cls, 2)?;
        let obj_2d = GcObject::try_new_reference_array(&gc, &obj_2d_cls, 2)?;
        let int_2d = GcObject::try_new_reference_array(&gc, &int_2d_cls, 2)?;
        let ref_1d = GcObject::try_new_reference_array(&gc, &ref_1d_cls, 2)?;
        let ref_2d = GcObject::try_new_reference_array(&gc, &ref_2d_cls, 2)?;
        let int_1d = GcObject::try_new_primitive_array(&gc, &BaseType::Int, 2)?;

        // SAFETY: all arrays and elements are live rooted objects in `gc`.
        unsafe {
            assert!(matches!(
                flat_try_write_ref_elem_fast(&gc, obj_arr.heap_ref(), 0, f_inst.heap_ref()),
                FastRefStore::Stored
            ));
            assert!(matches!(
                flat_try_write_ref_elem_fast(&gc, ref_1d.heap_ref(), 0, f_inst.heap_ref()),
                FastRefStore::Stored
            ));
            assert!(matches!(
                flat_try_write_ref_elem_fast(&gc, ref_1d.heap_ref(), 0, inst.heap_ref()),
                FastRefStore::SlowPath
            ));
            assert!(matches!(
                flat_try_write_ref_elem_fast(&gc, obj_2d.heap_ref(), 0, ref_1d.heap_ref()),
                FastRefStore::Stored
            ));
            assert!(matches!(
                flat_try_write_ref_elem_fast(&gc, obj_2d.heap_ref(), 0, byte_arr.heap_ref()),
                FastRefStore::SlowPath
            ));
            assert!(matches!(
                flat_try_write_ref_elem_fast(&gc, int_2d.heap_ref(), 0, int_1d.heap_ref()),
                FastRefStore::Stored
            ));
            assert!(matches!(
                flat_try_write_ref_elem_fast(&gc, int_2d.heap_ref(), 0, byte_arr.heap_ref()),
                FastRefStore::SlowPath
            ));
            assert!(matches!(
                flat_try_write_ref_elem_fast(&gc, ref_2d.heap_ref(), 0, ref_1d.heap_ref()),
                FastRefStore::Stored
            ));
            assert!(matches!(
                flat_try_write_ref_elem_fast(&gc, ref_2d.heap_ref(), 0, f_inst.heap_ref()),
                FastRefStore::SlowPath
            ));
        }

        // flat_read_field_ordered / flat_write_field_ordered with `is_referent = true` and SeqCst.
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
                fields: vec![ristretto_classfile::Field {
                    access_flags: ristretto_classfile::FieldAccessFlags::PUBLIC,
                    name_index: rfn,
                    descriptor_index: rfd,
                    field_type: ristretto_classfile::FieldType::parse("Ljava/lang/Object;")?,
                    attributes: Vec::new(),
                }],
                ..Default::default()
            },
        )?;
        ref_cls.finalize_field_layout()?;
        let ref_inst = GcObject::try_new_instance(&gc, &ref_cls)?;
        let (r_off, r_kind) = ref_cls.field_byte_offset(0)?;
        // SAFETY: `ref_inst` is rooted and `r_off` is its referent field.
        unsafe {
            flat_write_field_ordered(
                &gc,
                ref_inst.header_ptr(),
                r_off,
                r_kind,
                RawFieldValue::Object(f_inst.heap_ref()),
                Ordering::SeqCst,
                true,
            )?;
            let got = flat_read_field_ordered(
                &gc,
                ref_inst.header_ptr(),
                r_off,
                r_kind,
                Ordering::SeqCst,
                true,
            );
            assert!(matches!(got, RawFieldValue::Object(h) if h == f_inst.heap_ref()));
        }
        Ok(())
    }
}
