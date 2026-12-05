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

use crate::Error::{FieldNotFound, InvalidValueType, ParseError};
use crate::class::FlatFieldKind;
use crate::field::FieldKey;
use crate::{Class, Field, Result, Value};
use ahash::AHashSet;
use portable_atomic::{
    AtomicI8, AtomicI16, AtomicI32, AtomicI64, AtomicU8, AtomicU16, AtomicU32, AtomicU64,
};
use ristretto_classfile::{BaseType, JAVA_8};
use ristretto_gc::{
    FlatObjectKind, GarbageCollector, GlobalRootSlot, HEADER_SIZE, HeapRef, IS_REFERENCE_BIT,
    ObjectHeader, ObjectId, TYPE_ID_BOOLEAN_ARRAY, TYPE_ID_BYTE_ARRAY, TYPE_ID_CHAR_ARRAY,
    TYPE_ID_DOUBLE_ARRAY, TYPE_ID_FLOAT_ARRAY, TYPE_ID_INT_ARRAY, TYPE_ID_LONG_ARRAY,
    TYPE_ID_SHORT_ARRAY, align_granule,
};
use std::fmt::{self, Debug, Display};
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::mem::ManuallyDrop;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Arc, Weak};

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

/// Computes the aligned flat allocation size for an array of `len` elements of `elem_size` bytes.
///
/// # Errors
/// Returns an out-of-memory error on length/size overflow.
#[inline]
pub fn flat_array_alloc_size(len: usize, elem_size: usize) -> Result<(usize, u32)> {
    let aux = u32::try_from(len).map_err(|_| ristretto_gc::Error::OutOfMemory)?;
    let payload = len
        .checked_mul(elem_size)
        .ok_or(ristretto_gc::Error::OutOfMemory)?;
    let raw = HEADER_SIZE
        .checked_add(payload)
        .ok_or(ristretto_gc::Error::OutOfMemory)?;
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
                unsafe { gc.read_referent_barrier(header, byte_offset as usize) }
            } else {
                // SAFETY: pointer-aligned inside live flat object.
                unsafe { (&*ptr.cast::<AtomicPtr<ObjectHeader>>()).load(ordering) }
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

/// Reads element `index` from a flat reference array (`AtomicPtr<ObjectHeader>`).
///
/// # Safety
/// `header` must point to a live flat reference array and `index < (*header).aux as usize`.
#[inline]
#[must_use]
pub unsafe fn flat_read_ref_elem(header: *mut ObjectHeader, index: usize) -> HeapRef {
    // SAFETY: inline payload starts at `header + HEADER_SIZE` and `index < len`.
    let slot = unsafe {
        &*ObjectHeader::payload_ptr(header)
            .cast::<AtomicPtr<ObjectHeader>>()
            .add(index)
    };
    HeapRef::from_header(slot.load(Ordering::Acquire))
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
    // SAFETY: inline payload starts at `header + HEADER_SIZE` and `index < len`.
    let slot = unsafe {
        &*ObjectHeader::payload_ptr(header)
            .cast::<AtomicPtr<ObjectHeader>>()
            .add(index)
    };
    let old = if gc.satb_is_active() {
        slot.swap(new_ref.0, Ordering::AcqRel)
    } else {
        slot.store(new_ref.0, Ordering::Release);
        std::ptr::null_mut()
    };
    if !old.is_null() || !new_ref.is_null() {
        let slot_addr =
            (header as usize).saturating_add(HEADER_SIZE + index * size_of::<HeapRef>());
        gc.write_barrier_ref(HeapRef(header), slot_addr, HeapRef(old));
    }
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
    matches!(desc.kind, FlatObjectKind::ReferenceArray).then_some(hdr.aux as usize)
}

/// Lock-free direct primitive array element read on an unrooted [`HeapRef`].
///
/// # Safety
/// `href` must be non-null and point to a live flat JVM object.
#[inline]
#[must_use]
pub unsafe fn flat_read_prim_elem_raw<T: Copy>(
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
    // SAFETY: `idx < length` inside live primitive array of `T`.
    let val = unsafe { *ObjectHeader::payload_ptr(href.0).cast::<T>().add(idx) };
    FastArrayAccess::Ok(val)
}

/// Lock-free direct primitive array element write on an unrooted [`HeapRef`].
///
/// # Safety
/// `href` must be non-null and point to a live flat JVM object.
#[inline]
#[must_use]
pub unsafe fn flat_write_prim_elem_raw<T: Copy>(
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
    // SAFETY: `idx < length` inside live primitive array of `T`.
    unsafe {
        ObjectHeader::payload_ptr(href.0)
            .cast::<T>()
            .add(idx)
            .write(value);
    }
    FastArrayAccess::Ok(())
}

/// Lock-free direct `baload` on a flat `byte[]` or `boolean[]` [`HeapRef`].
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
    let val = unsafe { *ObjectHeader::payload_ptr(href.0).cast::<i8>().add(idx) };
    FastArrayAccess::Ok(val)
}

/// Lock-free direct `bastore` on a flat `byte[]` or `boolean[]` [`HeapRef`].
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
        ObjectHeader::payload_ptr(href.0)
            .cast::<i8>()
            .add(idx)
            .write(masked);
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
/// (`null`, `Object[]`, or exact 1D component class identity match).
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
        if arr_class.name() != "[Ljava/lang/Object;" {
            if arr_class.array_dimensions() != 1 {
                return FastRefStore::SlowPath;
            }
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
        }
    }
    // SAFETY: `idx < length` and type check passed.
    unsafe {
        flat_write_ref_elem(gc, arr.0, idx, val);
    }
    FastRefStore::Stored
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

// ---------------------------------------------------------------------------
// `GcObject` — Rooted Handle to a Flat Immix Java Instance or Array
// ---------------------------------------------------------------------------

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

    /// Performs a lock-free `System.arraycopy` directly on flat Immix array memory.
    ///
    /// # Errors
    /// Returns an error on non-arrays, type mismatch, or out-of-bounds indices.
    pub fn arraycopy_to(
        &self,
        src_pos: usize,
        dst: &Self,
        dst_pos: usize,
        length: usize,
    ) -> Result<()> {
        let src_type = self.type_id();
        let dst_type = dst.type_id();
        let src_len = self.array_length();
        let dst_len = dst.array_length();
        let src_end = src_pos
            .checked_add(length)
            .filter(|&e| e <= src_len)
            .ok_or_else(|| InvalidValueType("source array index out of bounds".to_owned()))?;
        let dst_end = dst_pos
            .checked_add(length)
            .filter(|&e| e <= dst_len)
            .ok_or_else(|| InvalidValueType("destination array index out of bounds".to_owned()))?;
        let _ = (src_end, dst_end);

        if let Some(elem_size) = primitive_array_element_size(src_type) {
            if src_type != dst_type {
                return Err(InvalidValueType(
                    "Array types must match for arraycopy".to_owned(),
                ));
            }
            if length == 0 {
                return Ok(());
            }
            let byte_len = length.saturating_mul(elem_size);
            // SAFETY: bounds verified above; `ptr::copy` handles overlapping same-array copies!
            unsafe {
                let src_ptr = ObjectHeader::payload_ptr(self.header).add(src_pos * elem_size);
                let dst_ptr = ObjectHeader::payload_ptr(dst.header).add(dst_pos * elem_size);
                std::ptr::copy(src_ptr, dst_ptr, byte_len);
            }
            return Ok(());
        }

        // Reference arrays (`FlatObjectKind::ReferenceArray`).
        let gc = &dst.collector;
        let src_desc = self.collector.types().get(src_type);
        let dst_desc = gc.types().get(dst_type);
        if !matches!(
            (src_desc.map(|d| d.kind), dst_desc.map(|d| d.kind)),
            (
                Some(FlatObjectKind::ReferenceArray),
                Some(FlatObjectKind::ReferenceArray)
            )
        ) {
            return Err(InvalidValueType(
                "source and destination must be arrays".to_owned(),
            ));
        }
        if length == 0 {
            return Ok(());
        }
        let satb = gc.satb_is_active();
        let src_base = ObjectHeader::payload_ptr(self.header).cast::<AtomicPtr<ObjectHeader>>();
        let dst_base = ObjectHeader::payload_ptr(dst.header).cast::<AtomicPtr<ObjectHeader>>();
        let copy_backward = self.header == dst.header && dst_pos > src_pos;
        if copy_backward {
            for offset in (0..length).rev() {
                // SAFETY: bounds checked above.
                let val = unsafe { (&*src_base.add(src_pos + offset)).load(Ordering::Acquire) };
                // SAFETY: bounds checked above.
                let dst_slot = unsafe { &*dst_base.add(dst_pos + offset) };
                if satb {
                    let old = dst_slot.swap(val, Ordering::AcqRel);
                    if !old.is_null() {
                        gc.write_barrier_ref(HeapRef(dst.header), 0, HeapRef(old));
                    }
                } else {
                    dst_slot.store(val, Ordering::Release);
                }
            }
        } else {
            for offset in 0..length {
                // SAFETY: bounds checked above.
                let val = unsafe { (&*src_base.add(src_pos + offset)).load(Ordering::Acquire) };
                // SAFETY: bounds checked above.
                let dst_slot = unsafe { &*dst_base.add(dst_pos + offset) };
                if satb {
                    let old = dst_slot.swap(val, Ordering::AcqRel);
                    if !old.is_null() {
                        gc.write_barrier_ref(HeapRef(dst.header), 0, HeapRef(old));
                    }
                } else {
                    dst_slot.store(val, Ordering::Release);
                }
            }
        }
        let start_off = HEADER_SIZE + dst_pos * size_of::<HeapRef>();
        let end_off = HEADER_SIZE + (dst_pos + length) * size_of::<HeapRef>();
        // SAFETY: `dst` is rooted and live.
        unsafe {
            gc.write_barrier_range(dst.header, start_off, end_off);
        }
        Ok(())
    }

    /// Lock-free hardware atomic CAS of `N` bytes at byte offset `start` in a flat primitive array.
    ///
    /// Returns `Ok(None)` if this object is not a primitive array. For naturally aligned 1/2/4/8-byte
    /// accesses fully within the array, uses hardware `AtomicU{8,16,32,64}::compare_exchange`;
    /// unaligned or padded tail accesses fall back to a striped lock.
    ///
    /// # Errors
    /// Returns an error if `start` is outside the primitive array byte bounds.
    #[expect(
        clippy::indexing_slicing,
        reason = "fixed-width N branches and masked stripe index 0..64 are statically in-bounds"
    )]
    #[expect(
        clippy::too_many_lines,
        reason = "handles atomic CAS for 1/2/4/8-byte aligned and striped fallback widths inline"
    )]
    pub fn compare_exchange_bytes<const N: usize>(
        &self,
        start: usize,
        expected: [u8; N],
        replacement: [u8; N],
    ) -> Result<Option<[u8; N]>> {
        static STRIPED: std::sync::OnceLock<[std::sync::Mutex<()>; 64]> =
            std::sync::OnceLock::new();
        let Some(elem_size) = primitive_array_element_size(self.type_id()) else {
            return Ok(None);
        };
        let byte_len = self.array_length().saturating_mul(elem_size);
        if start >= byte_len {
            return Err(InvalidValueType(
                "Unsafe atomic access outside array".to_owned(),
            ));
        }
        let base = ObjectHeader::payload_ptr(self.header);
        if start.saturating_add(N) <= byte_len && N.is_power_of_two() && start.is_multiple_of(N) {
            // SAFETY: `start + N <= byte_len` and naturally aligned inside live rooted payload.
            let ptr = unsafe { base.add(start) };
            let mut old = [0u8; N];
            match N {
                1 => {
                    // SAFETY: 1-byte aligned inside payload.
                    let atom = unsafe { &*ptr.cast::<AtomicU8>() };
                    let exp = expected[0];
                    let rep = replacement[0];
                    let prev =
                        match atom.compare_exchange(exp, rep, Ordering::SeqCst, Ordering::SeqCst) {
                            Ok(v) | Err(v) => v,
                        };
                    old[0] = prev;
                    return Ok(Some(old));
                }
                2 => {
                    // SAFETY: 2-byte aligned inside payload.
                    let atom = unsafe { &*ptr.cast::<AtomicU16>() };
                    let exp = u16::from_ne_bytes([expected[0], expected[1]]);
                    let rep = u16::from_ne_bytes([replacement[0], replacement[1]]);
                    let prev =
                        match atom.compare_exchange(exp, rep, Ordering::SeqCst, Ordering::SeqCst) {
                            Ok(v) | Err(v) => v,
                        };
                    let bytes = prev.to_ne_bytes();
                    old[0] = bytes[0];
                    old[1] = bytes[1];
                    return Ok(Some(old));
                }
                4 => {
                    // SAFETY: 4-byte aligned inside payload.
                    let atom = unsafe { &*ptr.cast::<AtomicU32>() };
                    let exp =
                        u32::from_ne_bytes([expected[0], expected[1], expected[2], expected[3]]);
                    let rep = u32::from_ne_bytes([
                        replacement[0],
                        replacement[1],
                        replacement[2],
                        replacement[3],
                    ]);
                    let prev =
                        match atom.compare_exchange(exp, rep, Ordering::SeqCst, Ordering::SeqCst) {
                            Ok(v) | Err(v) => v,
                        };
                    let bytes = prev.to_ne_bytes();
                    old[..4].copy_from_slice(&bytes);
                    return Ok(Some(old));
                }
                8 => {
                    // SAFETY: 8-byte aligned inside payload.
                    let atom = unsafe { &*ptr.cast::<AtomicU64>() };
                    let exp = u64::from_ne_bytes([
                        expected[0],
                        expected[1],
                        expected[2],
                        expected[3],
                        expected[4],
                        expected[5],
                        expected[6],
                        expected[7],
                    ]);
                    let rep = u64::from_ne_bytes([
                        replacement[0],
                        replacement[1],
                        replacement[2],
                        replacement[3],
                        replacement[4],
                        replacement[5],
                        replacement[6],
                        replacement[7],
                    ]);
                    let prev =
                        match atom.compare_exchange(exp, rep, Ordering::SeqCst, Ordering::SeqCst) {
                            Ok(v) | Err(v) => v,
                        };
                    let bytes = prev.to_ne_bytes();
                    old[..8].copy_from_slice(&bytes);
                    return Ok(Some(old));
                }
                _ => {}
            }
        }
        let locks = STRIPED.get_or_init(|| std::array::from_fn(|_| std::sync::Mutex::new(())));
        let stripe = ((self.header as usize) >> 4) & 63;
        let _guard = locks[stripe]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let count = N.min(byte_len - start);
        let mut old = [0u8; N];
        // SAFETY: `start + count <= byte_len`, synchronized by stripe lock.
        unsafe {
            std::ptr::copy_nonoverlapping(base.add(start), old.as_mut_ptr(), count);
            if old == expected {
                std::ptr::copy_nonoverlapping(replacement.as_ptr(), base.add(start), count);
            }
        }
        Ok(Some(old))
    }

    /// Returns the element count if this object is a primitive or reference array, or `None` for
    /// non-array object instances.
    #[inline]
    #[must_use]
    pub fn array_len(&self) -> Option<usize> {
        let type_id = self.type_id();
        if (TYPE_ID_BOOLEAN_ARRAY..=TYPE_ID_DOUBLE_ARRAY).contains(&type_id) {
            return Some(self.array_length());
        }
        let desc = self.collector.types().get(type_id)?;
        matches!(desc.kind, FlatObjectKind::ReferenceArray).then(|| self.array_length())
    }

    /// Hardware atomic element load for any flat primitive or reference array using `ordering`.
    ///
    /// # Errors
    /// Returns an error if this object is not an array or `index` is out of bounds.
    pub fn array_get_ordered(&self, index: usize, ordering: Ordering) -> Result<Value> {
        let Some(len) = self.array_len() else {
            return Err(InvalidValueType("Expected array".to_owned()));
        };
        if index >= len {
            return Err(InvalidValueType(format!(
                "Array index {index} out of bounds for length {len}"
            )));
        }
        let base = ObjectHeader::payload_ptr(self.header);
        match self.type_id() {
            TYPE_ID_BOOLEAN_ARRAY | TYPE_ID_BYTE_ARRAY => {
                // SAFETY: 1-byte aligned inside live rooted array payload.
                let v = unsafe { (&*base.cast::<AtomicI8>().add(index)).load(ordering) };
                Ok(Value::Int(i32::from(v)))
            }
            TYPE_ID_CHAR_ARRAY => {
                // SAFETY: 2-byte aligned inside live rooted array payload.
                let v = unsafe { (&*base.cast::<AtomicU16>().add(index)).load(ordering) };
                Ok(Value::Int(i32::from(v)))
            }
            TYPE_ID_SHORT_ARRAY => {
                // SAFETY: 2-byte aligned inside live rooted array payload.
                let v = unsafe { (&*base.cast::<AtomicI16>().add(index)).load(ordering) };
                Ok(Value::Int(i32::from(v)))
            }
            TYPE_ID_INT_ARRAY => {
                // SAFETY: 4-byte aligned inside live rooted array payload.
                let v = unsafe { (&*base.cast::<AtomicI32>().add(index)).load(ordering) };
                Ok(Value::Int(v))
            }
            TYPE_ID_FLOAT_ARRAY => {
                // SAFETY: 4-byte aligned inside live rooted array payload.
                let bits = unsafe { (&*base.cast::<AtomicI32>().add(index)).load(ordering) };
                Ok(Value::Float(f32::from_bits(bits.cast_unsigned())))
            }
            TYPE_ID_LONG_ARRAY => {
                // SAFETY: 8-byte aligned inside live rooted array payload.
                let v = unsafe { (&*base.cast::<AtomicI64>().add(index)).load(ordering) };
                Ok(Value::Long(v))
            }
            TYPE_ID_DOUBLE_ARRAY => {
                // SAFETY: 8-byte aligned inside live rooted array payload.
                let bits = unsafe { (&*base.cast::<AtomicI64>().add(index)).load(ordering) };
                Ok(Value::Double(f64::from_bits(bits.cast_unsigned())))
            }
            _ => {
                let ref_ord = if matches!(ordering, Ordering::SeqCst) {
                    Ordering::SeqCst
                } else {
                    Ordering::Acquire
                };
                // SAFETY: pointer-aligned inside live rooted reference array payload.
                let raw =
                    unsafe { (&*base.cast::<AtomicPtr<ObjectHeader>>().add(index)).load(ref_ord) };
                if raw.is_null() && self.collector.has_foreign_slots() {
                    let byte_offset = HEADER_SIZE + index * size_of::<HeapRef>();
                    if let Some(any) = self.collector.get_foreign_slot(self.header, byte_offset)
                        && let Some(obj) = any.downcast_ref::<Self>()
                    {
                        return Ok(Value::Object(Some(obj.rooted_clone())));
                    }
                }
                Ok(Value::Object(Self::from_heap_ref_rooted(
                    &self.collector,
                    HeapRef::from_header(raw),
                )))
            }
        }
    }

    /// Hardware atomic element store for any flat primitive or reference array using `ordering`.
    ///
    /// # Errors
    /// Returns an error if this object is not an array, `index` is out of bounds, or `value`
    /// has an incompatible type.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "Java narrowing conversions for boolean/byte/char/short array elements"
    )]
    pub fn array_set_ordered(&self, index: usize, value: Value, ordering: Ordering) -> Result<()> {
        let Some(len) = self.array_len() else {
            return Err(InvalidValueType("Expected array".to_owned()));
        };
        if index >= len {
            return Err(InvalidValueType(format!(
                "Array index {index} out of bounds for length {len}"
            )));
        }
        let base = ObjectHeader::payload_ptr(self.header);
        match self.type_id() {
            TYPE_ID_BOOLEAN_ARRAY => {
                let b = (value.as_i32()? & 1) as i8;
                // SAFETY: 1-byte aligned inside live rooted array payload.
                unsafe {
                    (&*base.cast::<AtomicI8>().add(index)).store(b, ordering);
                }
                Ok(())
            }
            TYPE_ID_BYTE_ARRAY => {
                let b = value.as_i32()? as i8;
                // SAFETY: 1-byte aligned inside live rooted array payload.
                unsafe {
                    (&*base.cast::<AtomicI8>().add(index)).store(b, ordering);
                }
                Ok(())
            }
            TYPE_ID_CHAR_ARRAY => {
                let c = value.as_i32()? as u16;
                // SAFETY: 2-byte aligned inside live rooted array payload.
                unsafe {
                    (&*base.cast::<AtomicU16>().add(index)).store(c, ordering);
                }
                Ok(())
            }
            TYPE_ID_SHORT_ARRAY => {
                let s = value.as_i32()? as i16;
                // SAFETY: 2-byte aligned inside live rooted array payload.
                unsafe {
                    (&*base.cast::<AtomicI16>().add(index)).store(s, ordering);
                }
                Ok(())
            }
            TYPE_ID_INT_ARRAY => {
                let v = value.as_i32()?;
                // SAFETY: 4-byte aligned inside live rooted array payload.
                unsafe {
                    (&*base.cast::<AtomicI32>().add(index)).store(v, ordering);
                }
                Ok(())
            }
            TYPE_ID_FLOAT_ARRAY => {
                let bits = value.as_f32()?.to_bits().cast_signed();
                // SAFETY: 4-byte aligned inside live rooted array payload.
                unsafe {
                    (&*base.cast::<AtomicI32>().add(index)).store(bits, ordering);
                }
                Ok(())
            }
            TYPE_ID_LONG_ARRAY => {
                let v = value.as_i64()?;
                // SAFETY: 8-byte aligned inside live rooted array payload.
                unsafe {
                    (&*base.cast::<AtomicI64>().add(index)).store(v, ordering);
                }
                Ok(())
            }
            TYPE_ID_DOUBLE_ARRAY => {
                let bits = value.as_f64()?.to_bits().cast_signed();
                // SAFETY: 8-byte aligned inside live rooted array payload.
                unsafe {
                    (&*base.cast::<AtomicI64>().add(index)).store(bits, ordering);
                }
                Ok(())
            }
            _ => {
                let Value::Object(opt) = value else {
                    return Err(InvalidValueType(
                        "Reference array element must be an object".to_owned(),
                    ));
                };
                // SAFETY: `index < len` inside live rooted reference array.
                unsafe {
                    write_ref_elem_with_foreign(&self.collector, self.header, index, opt.as_ref());
                }
                if matches!(ordering, Ordering::SeqCst) {
                    std::sync::atomic::fence(Ordering::SeqCst);
                }
                Ok(())
            }
        }
    }

    /// Lock-free hardware atomic CAS on element `index` of any flat primitive or reference array.
    ///
    /// Uses `Ordering::SeqCst` for both success and failure and compares floating-point values
    /// by raw IEEE-754 bit pattern.
    ///
    /// # Errors
    /// Returns an error if this object is not an array, `index` is out of bounds, or
    /// `replacement` has an incompatible type.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::too_many_lines,
        reason = "handles hardware CAS for all 9 JVM flat array element types"
    )]
    pub fn array_compare_exchange(
        &self,
        index: usize,
        expected: &Value,
        replacement: Value,
    ) -> Result<(Value, bool)> {
        let Some(len) = self.array_len() else {
            return Err(InvalidValueType("Expected array".to_owned()));
        };
        if index >= len {
            return Err(InvalidValueType(format!(
                "Array index {index} out of bounds for length {len}"
            )));
        }
        let base = ObjectHeader::payload_ptr(self.header);
        match self.type_id() {
            TYPE_ID_BOOLEAN_ARRAY => {
                // SAFETY: 1-byte aligned inside live rooted array payload.
                let atom = unsafe { &*base.cast::<AtomicI8>().add(index) };
                let new_val = (replacement.as_i32()? & 1) as i8;
                let Value::Int(exp_i32) = *expected else {
                    return Ok((Value::Int(i32::from(atom.load(Ordering::SeqCst))), false));
                };
                if exp_i32 != 0 && exp_i32 != 1 {
                    return Ok((Value::Int(i32::from(atom.load(Ordering::SeqCst))), false));
                }
                match atom.compare_exchange(
                    exp_i32 as i8,
                    new_val,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                ) {
                    Ok(old) => Ok((Value::Int(i32::from(old)), true)),
                    Err(old) => Ok((Value::Int(i32::from(old)), false)),
                }
            }
            TYPE_ID_BYTE_ARRAY => {
                // SAFETY: 1-byte aligned inside live rooted array payload.
                let atom = unsafe { &*base.cast::<AtomicI8>().add(index) };
                let new_val = replacement.as_i32()? as i8;
                let Value::Int(exp_i32) = *expected else {
                    return Ok((Value::Int(i32::from(atom.load(Ordering::SeqCst))), false));
                };
                let Ok(exp_val) = i8::try_from(exp_i32) else {
                    return Ok((Value::Int(i32::from(atom.load(Ordering::SeqCst))), false));
                };
                match atom.compare_exchange(exp_val, new_val, Ordering::SeqCst, Ordering::SeqCst) {
                    Ok(old) => Ok((Value::Int(i32::from(old)), true)),
                    Err(old) => Ok((Value::Int(i32::from(old)), false)),
                }
            }
            TYPE_ID_CHAR_ARRAY => {
                // SAFETY: 2-byte aligned inside live rooted array payload.
                let atom = unsafe { &*base.cast::<AtomicU16>().add(index) };
                let new_val = replacement.as_i32()? as u16;
                let Value::Int(exp_i32) = *expected else {
                    return Ok((Value::Int(i32::from(atom.load(Ordering::SeqCst))), false));
                };
                let Ok(exp_val) = u16::try_from(exp_i32) else {
                    return Ok((Value::Int(i32::from(atom.load(Ordering::SeqCst))), false));
                };
                match atom.compare_exchange(exp_val, new_val, Ordering::SeqCst, Ordering::SeqCst) {
                    Ok(old) => Ok((Value::Int(i32::from(old)), true)),
                    Err(old) => Ok((Value::Int(i32::from(old)), false)),
                }
            }
            TYPE_ID_SHORT_ARRAY => {
                // SAFETY: 2-byte aligned inside live rooted array payload.
                let atom = unsafe { &*base.cast::<AtomicI16>().add(index) };
                let new_val = replacement.as_i32()? as i16;
                let Value::Int(exp_i32) = *expected else {
                    return Ok((Value::Int(i32::from(atom.load(Ordering::SeqCst))), false));
                };
                let Ok(exp_val) = i16::try_from(exp_i32) else {
                    return Ok((Value::Int(i32::from(atom.load(Ordering::SeqCst))), false));
                };
                match atom.compare_exchange(exp_val, new_val, Ordering::SeqCst, Ordering::SeqCst) {
                    Ok(old) => Ok((Value::Int(i32::from(old)), true)),
                    Err(old) => Ok((Value::Int(i32::from(old)), false)),
                }
            }
            TYPE_ID_INT_ARRAY => {
                // SAFETY: 4-byte aligned inside live rooted array payload.
                let atom = unsafe { &*base.cast::<AtomicI32>().add(index) };
                let new_val = replacement.as_i32()?;
                let Value::Int(exp_val) = *expected else {
                    return Ok((Value::Int(atom.load(Ordering::SeqCst)), false));
                };
                match atom.compare_exchange(exp_val, new_val, Ordering::SeqCst, Ordering::SeqCst) {
                    Ok(old) => Ok((Value::Int(old), true)),
                    Err(old) => Ok((Value::Int(old), false)),
                }
            }
            TYPE_ID_FLOAT_ARRAY => {
                // SAFETY: 4-byte aligned inside live rooted array payload.
                let atom = unsafe { &*base.cast::<AtomicI32>().add(index) };
                let new_bits = replacement.as_f32()?.to_bits().cast_signed();
                let Value::Float(exp_val) = *expected else {
                    let cur = f32::from_bits(atom.load(Ordering::SeqCst).cast_unsigned());
                    return Ok((Value::Float(cur), false));
                };
                let exp_bits = exp_val.to_bits().cast_signed();
                match atom.compare_exchange(exp_bits, new_bits, Ordering::SeqCst, Ordering::SeqCst)
                {
                    Ok(old) => Ok((Value::Float(f32::from_bits(old.cast_unsigned())), true)),
                    Err(old) => Ok((Value::Float(f32::from_bits(old.cast_unsigned())), false)),
                }
            }
            TYPE_ID_LONG_ARRAY => {
                // SAFETY: 8-byte aligned inside live rooted array payload.
                let atom = unsafe { &*base.cast::<AtomicI64>().add(index) };
                let new_val = replacement.as_i64()?;
                let Value::Long(exp_val) = *expected else {
                    return Ok((Value::Long(atom.load(Ordering::SeqCst)), false));
                };
                match atom.compare_exchange(exp_val, new_val, Ordering::SeqCst, Ordering::SeqCst) {
                    Ok(old) => Ok((Value::Long(old), true)),
                    Err(old) => Ok((Value::Long(old), false)),
                }
            }
            TYPE_ID_DOUBLE_ARRAY => {
                // SAFETY: 8-byte aligned inside live rooted array payload.
                let atom = unsafe { &*base.cast::<AtomicI64>().add(index) };
                let new_bits = replacement.as_f64()?.to_bits().cast_signed();
                let Value::Double(exp_val) = *expected else {
                    let cur = f64::from_bits(atom.load(Ordering::SeqCst).cast_unsigned());
                    return Ok((Value::Double(cur), false));
                };
                let exp_bits = exp_val.to_bits().cast_signed();
                match atom.compare_exchange(exp_bits, new_bits, Ordering::SeqCst, Ordering::SeqCst)
                {
                    Ok(old) => Ok((Value::Double(f64::from_bits(old.cast_unsigned())), true)),
                    Err(old) => Ok((Value::Double(f64::from_bits(old.cast_unsigned())), false)),
                }
            }
            _ => match self.as_reference()? {
                FlatReference::Array(array) => array.compare_exchange(index, expected, replacement),
                _ => Err(InvalidValueType("Expected array".to_owned())),
            },
        }
    }
}

// ---------------------------------------------------------------------------
// Zero-Lock Slice & View Wrappers (API-compatible with previous Guard projections)
// ---------------------------------------------------------------------------

/// Host-side conditional weak handle to a flat Immix-allocated [`GcObject`].
#[derive(Clone, Debug)]
pub struct GcObjectWeak {
    inner: ristretto_gc::FlatWeak,
}

impl GcObjectWeak {
    /// Creates a conditional weak handle with the requested [`ristretto_gc::ReferenceKind`].
    #[must_use]
    pub fn new(target: &GcObject, kind: ristretto_gc::ReferenceKind) -> Self {
        // SAFETY: `target` keeps `target.header` rooted and live in `target.collector`.
        let inner = unsafe {
            ristretto_gc::FlatWeak::new(Arc::downgrade(&target.collector), target.header, kind)
        };
        Self { inner }
    }

    /// Returns true if this weak handle still refers to `target`.
    #[must_use]
    pub fn refers_to(&self, target: &GcObject) -> bool {
        self.inner.refers_to(target.header)
    }

    /// Returns true if this weak handle has been cleared (explicitly or by GC).
    #[must_use]
    pub fn is_cleared(&self) -> bool {
        self.inner.is_cleared()
    }

    /// Upgrades to a rooted [`GcObject`] if the target is still live.
    #[must_use]
    pub fn upgrade(&self) -> Option<GcObject> {
        let (gc, header, root_slot) = self.inner.upgrade_rooted()?;
        Some(GcObject::from_owned_root(&gc, header, root_slot))
    }

    /// Permanently clears this weak handle.
    pub fn clear(&self) {
        self.inner.clear();
    }
}

/// Zero-cost guard wrapper providing `Deref<Target = T>` and `DerefMut` without
/// self-referential deref recursion (drop-in replacement for `RwLockReadGuard`/`WriteGuard`).
#[derive(Debug)]
pub struct FlatGuard<T>(pub T);

impl<T> Deref for FlatGuard<T> {
    type Target = T;
    #[inline]
    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T> DerefMut for FlatGuard<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

impl<T: Display> Display for FlatGuard<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Display::fmt(&self.0, f)
    }
}

/// Zero-lock immutable slice view directly into inline Immix array payload memory.
#[derive(Clone, Copy, Debug)]
pub struct FlatSliceRef<'a, T>(&'a [T]);

impl<T> Deref for FlatSliceRef<'_, T> {
    type Target = [T];
    #[inline]
    fn deref(&self) -> &[T] {
        self.0
    }
}

/// Zero-lock mutable slice view directly into inline Immix array payload memory.
#[derive(Debug)]
pub struct FlatSliceMut<'a, T>(&'a mut [T]);

impl<T> Deref for FlatSliceMut<'_, T> {
    type Target = [T];
    #[inline]
    fn deref(&self) -> &[T] {
        self.0
    }
}

impl<T> DerefMut for FlatSliceMut<'_, T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [T] {
        self.0
    }
}

/// Zero-lock view over a flat Immix reference array (`Object[]`).
pub struct FlatObjectArray<'a> {
    header: *mut ObjectHeader,
    len: usize,
    gc: Arc<GarbageCollector>,
    pub class: Arc<Class>,
    _marker: PhantomData<&'a GcObject>,
}

impl Debug for FlatObjectArray<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FlatObjectArray")
            .field("class", &self.class.name())
            .field("len", &self.len)
            .finish()
    }
}

#[inline]
unsafe fn write_ref_elem_with_foreign(
    gc: &Arc<GarbageCollector>,
    owner: *mut ObjectHeader,
    index: usize,
    value: Option<&GcObject>,
) {
    let byte_offset = HEADER_SIZE + index * size_of::<HeapRef>();
    if let Some(child) = value
        && !child.belongs_to(gc)
    {
        // SAFETY: caller guarantees `index` is in bounds of `owner`.
        unsafe {
            flat_write_ref_elem(gc, owner, index, HeapRef::NULL);
        }
        gc.set_foreign_slot(owner, byte_offset, Arc::new(child.rooted_clone()));
        return;
    }
    let href = value.map_or(HeapRef::NULL, GcObject::heap_ref);
    // SAFETY: caller guarantees `index` is in bounds of `owner`.
    unsafe {
        flat_write_ref_elem(gc, owner, index, href);
    }
    if gc.has_foreign_slots() {
        gc.clear_foreign_slot(owner, byte_offset);
    }
}

#[inline]
unsafe fn read_ref_elem_with_foreign(
    gc: &Arc<GarbageCollector>,
    owner: *mut ObjectHeader,
    index: usize,
) -> Option<GcObject> {
    // SAFETY: caller guarantees `index` is in bounds of `owner`.
    let href = unsafe { flat_read_ref_elem(owner, index) };
    if href.is_null() && gc.has_foreign_slots() {
        let byte_offset = HEADER_SIZE + index * size_of::<HeapRef>();
        if let Some(any) = gc.get_foreign_slot(owner, byte_offset)
            && let Some(obj) = any.downcast_ref::<GcObject>()
        {
            return Some(obj.rooted_clone());
        }
    }
    GcObject::from_heap_ref_rooted(gc, href)
}

impl FlatObjectArray<'_> {
    /// Number of elements in this array.
    #[inline]
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Returns true if this array has length 0.
    #[inline]
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Reads element `index` as a rooted [`Value`].
    #[inline]
    #[must_use]
    pub fn get(&self, index: usize) -> Option<Value> {
        if index >= self.len {
            return None;
        }
        // SAFETY: `index < self.len` inside live rooted array.
        Some(Value::Object(unsafe {
            read_ref_elem_with_foreign(&self.gc, self.header, index)
        }))
    }

    /// Writes element `index` with SATB + generational card barrier.
    ///
    /// # Errors
    /// Returns an error if `index` is out of bounds or `value` is not an object reference.
    #[inline]
    pub fn set(&self, index: usize, value: Value) -> Result<()> {
        if index >= self.len {
            return Err(InvalidValueType(format!(
                "Reference array index {index} out of bounds for length {}",
                self.len
            )));
        }
        let Value::Object(opt) = value else {
            return Err(InvalidValueType(
                "Reference array element must be an object".to_owned(),
            ));
        };
        // SAFETY: `index < self.len` inside live rooted array.
        unsafe {
            write_ref_elem_with_foreign(&self.gc, self.header, index, opt.as_ref());
        }
        Ok(())
    }

    /// Hardware atomic CAS on element `index` with SATB + card barrier on success.
    ///
    /// # Errors
    /// Returns an error if `index` is out of bounds or `replacement` is not an object reference.
    pub fn compare_exchange(
        &self,
        index: usize,
        expected: &Value,
        replacement: Value,
    ) -> Result<(Value, bool)> {
        if index >= self.len {
            return Err(InvalidValueType(format!(
                "Invalid reference array index {index}"
            )));
        }
        let Value::Object(rep_opt) = replacement else {
            return Err(InvalidValueType("Expected object replacement".to_owned()));
        };
        let expected_ptr = match expected {
            Value::Object(Some(o)) => o.header_ptr(),
            Value::Object(None) => std::ptr::null_mut(),
            _ => {
                // Can never match a reference slot; return current value.
                let cur = self.get(index).unwrap_or(Value::Object(None));
                return Ok((cur, false));
            }
        };
        let new_ptr = rep_opt
            .as_ref()
            .map_or(std::ptr::null_mut(), GcObject::header_ptr);
        // SAFETY: `index < self.len` inside live rooted array.
        let slot = unsafe {
            &*ObjectHeader::payload_ptr(self.header)
                .cast::<AtomicPtr<ObjectHeader>>()
                .add(index)
        };
        match slot.compare_exchange(expected_ptr, new_ptr, Ordering::SeqCst, Ordering::Acquire) {
            Ok(old_ptr) => {
                if !old_ptr.is_null() || !new_ptr.is_null() {
                    let slot_addr = (self.header as usize)
                        .saturating_add(HEADER_SIZE + index * size_of::<HeapRef>());
                    self.gc
                        .write_barrier_ref(HeapRef(self.header), slot_addr, HeapRef(old_ptr));
                }
                let witness =
                    Value::Object(GcObject::from_heap_ref_rooted(&self.gc, HeapRef(old_ptr)));
                Ok((witness, true))
            }
            Err(actual_ptr) => {
                let witness = Value::Object(GcObject::from_heap_ref_rooted(
                    &self.gc,
                    HeapRef(actual_ptr),
                ));
                Ok((witness, false))
            }
        }
    }

    /// Materializes elements into a rooted `Vec<Value>` (used by cold intrinsics & display/eq).
    #[must_use]
    pub fn to_vec(&self) -> Vec<Value> {
        let mut out = Vec::with_capacity(self.len);
        for idx in 0..self.len {
            // SAFETY: `idx < self.len` inside live rooted array.
            out.push(Value::Object(unsafe {
                read_ref_elem_with_foreign(&self.gc, self.header, idx)
            }));
        }
        out
    }

    /// Returns the raw header pointer (for identity/equality checks).
    #[inline]
    #[must_use]
    pub const fn header_ptr(&self) -> *mut ObjectHeader {
        self.header
    }
}

/// Compatibility mutable slice guard for the 4 cold `as_class_vec_mut` intrinsic call sites.
/// Writes any modified slots back into the flat Immix reference array with barriers on drop.
#[derive(Debug)]
pub struct FlatRefArrayWriteGuard<'a> {
    array: FlatObjectArray<'a>,
    original: Vec<Value>,
    values: Vec<Value>,
}

impl Deref for FlatRefArrayWriteGuard<'_> {
    type Target = [Value];
    #[inline]
    fn deref(&self) -> &[Value] {
        &self.values
    }
}

impl DerefMut for FlatRefArrayWriteGuard<'_> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [Value] {
        &mut self.values
    }
}

impl Drop for FlatRefArrayWriteGuard<'_> {
    fn drop(&mut self) {
        for (idx, (orig, cur)) in self.original.iter().zip(self.values.iter()).enumerate() {
            let changed = match (orig, cur) {
                (Value::Object(Some(a)), Value::Object(Some(b))) => !a.ptr_eq(b),
                (Value::Object(None), Value::Object(None)) => false,
                _ => true,
            };
            if changed {
                let _ = self.array.set(idx, cur.clone());
            }
        }
    }
}

// ---------------------------------------------------------------------------
// `FlatObjectView` — Zero-Lock View over a Flat Immix Java Instance
// ---------------------------------------------------------------------------

/// Zero-lock view over a flat Immix-allocated Java class instance.
///
/// Implements the complete `Object` field/unboxing API directly over the packed inline fields
/// after the 16-byte `ObjectHeader` using JMM atomics and GC write barriers.
pub struct FlatObjectView<'a> {
    header: *mut ObjectHeader,
    gc: Arc<GarbageCollector>,
    class: Arc<Class>,
    _marker: PhantomData<&'a GcObject>,
}

/// Resolves a field key in `class` when accessed through `accessing_class`, honoring Java field shadowing.
pub(crate) fn resolve_instance_field_slot<K: FieldKey>(
    class: &Arc<Class>,
    accessing_class: &Class,
    object_fields: &[Arc<Field>],
    key: K,
) -> Result<usize> {
    if key.is_numeric_key() {
        return key
            .get_field(object_fields)
            .map(|(idx, _)| idx)
            .ok_or_else(|| FieldNotFound {
                class_name: accessing_class.name().to_owned(),
                field_name: key.to_string(),
            });
    }
    if accessing_class.name() == class.name() {
        return object_fields
            .iter()
            .enumerate()
            .rev()
            .find(|(_, f)| key.matches_field(f))
            .map(|(idx, _)| idx)
            .ok_or_else(|| FieldNotFound {
                class_name: accessing_class.name().to_owned(),
                field_name: key.to_string(),
            });
    }
    let mut hierarchy = Vec::new();
    let mut current = Some(class.clone());
    while let Some(c) = current {
        hierarchy.push(c.clone());
        current = c.parent()?;
    }
    if let Some(accessing_index) = hierarchy
        .iter()
        .position(|c| c.name() == accessing_class.name())
    {
        let mut offset: usize = hierarchy
            .iter()
            .skip(accessing_index + 1)
            .map(|c| c.object_fields().len())
            .sum();
        if let Some(entry) = hierarchy.get(accessing_index) {
            if let Some(local) = entry
                .object_fields()
                .iter()
                .position(|f| key.matches_field(f))
            {
                return Ok(offset + local);
            }
            offset += entry.object_fields().len();
            for i in (0..accessing_index).rev() {
                let Some(c) = hierarchy.get(i) else {
                    continue;
                };
                if let Some(local) = c.object_fields().iter().position(|f| key.matches_field(f)) {
                    return Ok(offset + local);
                }
                offset += c.object_fields().len();
            }
        }
    }
    object_fields
        .iter()
        .position(|f| key.matches_field(f))
        .ok_or_else(|| FieldNotFound {
            class_name: accessing_class.name().to_owned(),
            field_name: key.to_string(),
        })
}

impl FlatObjectView<'_> {
    /// Returns the class metadata of this Java instance.
    #[inline]
    #[must_use]
    pub fn class(&self) -> &Arc<Class> {
        &self.class
    }

    /// Returns the raw header pointer in the Immix heap.
    #[inline]
    #[must_use]
    pub const fn header_ptr(&self) -> *mut ObjectHeader {
        self.header
    }

    /// Returns true if two views refer to the same heap object.
    #[inline]
    #[must_use]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        self.header == other.header
    }

    /// Resolves a field key to `(slot, Field, byte_offset, FlatFieldKind, is_volatile, is_referent)`.
    fn resolve_field<K: FieldKey>(
        &self,
        accessing_class: &Class,
        key: K,
    ) -> Result<(usize, Arc<Field>, u32, FlatFieldKind, bool, bool)> {
        let layout = self.class.instance_layout()?;
        let object_fields = &layout.fields;
        let slot = resolve_instance_field_slot(&self.class, accessing_class, object_fields, key)?;

        let field = object_fields
            .get(slot)
            .cloned()
            .ok_or_else(|| FieldNotFound {
                class_name: accessing_class.name().to_owned(),
                field_name: slot.to_string(),
            })?;
        let byte_offset = *layout.slot_offsets.get(slot).ok_or_else(|| FieldNotFound {
            class_name: accessing_class.name().to_owned(),
            field_name: slot.to_string(),
        })?;
        let kind = *layout.slot_kinds.get(slot).ok_or_else(|| FieldNotFound {
            class_name: accessing_class.name().to_owned(),
            field_name: slot.to_string(),
        })?;
        let volatile = field
            .access_flags()
            .contains(ristretto_classfile::FieldAccessFlags::VOLATILE);
        let is_referent =
            layout.reference_kind.is_some() && layout.referent_byte_offset == Some(byte_offset);
        Ok((slot, field, byte_offset, kind, volatile, is_referent))
    }

    /// Reads a pre-resolved instance field directly at `byte_offset` from flat Immix memory.
    ///
    /// # Safety / Correctness
    /// Callers must pass the validated `(byte_offset, kind, volatile, is_referent)` obtained
    /// from `self.class`'s `InstanceLayout` (or a superclass's layout).
    #[inline]
    #[must_use]
    pub fn value_at_offset(
        &self,
        byte_offset: u32,
        kind: FlatFieldKind,
        volatile: bool,
        is_referent: bool,
    ) -> Value {
        // SAFETY: `self.header` is a live rooted instance; validated field offsets in Java
        // class hierarchies are invariant across subclasses.
        let raw = unsafe {
            flat_read_field_raw(
                &self.gc,
                self.header,
                byte_offset,
                kind,
                volatile,
                is_referent,
            )
        };
        raw.into_value(&self.gc)
    }

    /// Writes a pre-resolved instance field directly at `byte_offset` with write barriers.
    ///
    /// # Errors
    /// Returns an error if `value` does not match `kind`.
    #[inline]
    #[expect(
        clippy::needless_pass_by_value,
        reason = "matches set_value_at_slot signature"
    )]
    pub fn set_value_at_offset(
        &mut self,
        byte_offset: u32,
        kind: FlatFieldKind,
        volatile: bool,
        is_referent: bool,
        value: Value,
    ) -> Result<()> {
        let raw = RawFieldValue::from_value(&value)?;
        // SAFETY: `self.header` is a live rooted instance; validated field offsets in Java
        // class hierarchies are invariant across subclasses.
        unsafe {
            flat_write_field_raw(
                &self.gc,
                self.header,
                byte_offset,
                kind,
                raw,
                volatile,
                is_referent,
            )
        }
    }

    /// Reads an already resolved instance slot directly from flat Immix memory.
    ///
    /// # Errors
    /// Returns an error if `slot` is out of bounds.
    pub fn value_at_slot(&self, slot: usize) -> Result<Value> {
        let layout = self.class.instance_layout()?;
        let byte_offset = *layout.slot_offsets.get(slot).ok_or_else(|| FieldNotFound {
            class_name: self.class.name().to_owned(),
            field_name: slot.to_string(),
        })?;
        let kind = *layout.slot_kinds.get(slot).ok_or_else(|| FieldNotFound {
            class_name: self.class.name().to_owned(),
            field_name: slot.to_string(),
        })?;
        let volatile = layout.fields.get(slot).is_some_and(|f| {
            f.access_flags()
                .contains(ristretto_classfile::FieldAccessFlags::VOLATILE)
        });
        let is_referent =
            layout.reference_kind.is_some() && layout.referent_byte_offset == Some(byte_offset);
        // SAFETY: `self.header` is a live rooted instance with validated field at `byte_offset`.
        let raw = unsafe {
            flat_read_field_raw(
                &self.gc,
                self.header,
                byte_offset,
                kind,
                volatile,
                is_referent,
            )
        };
        Ok(raw.into_value(&self.gc))
    }

    /// Writes an already resolved instance slot directly into flat Immix memory with barriers.
    ///
    /// # Errors
    /// Returns an error if `slot` is out of bounds or `value` has an incompatible type.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "matches Object::set_value_at_slot signature"
    )]
    pub fn set_value_at_slot(&mut self, slot: usize, value: Value) -> Result<()> {
        let layout = self.class.instance_layout()?;
        let byte_offset = *layout.slot_offsets.get(slot).ok_or_else(|| FieldNotFound {
            class_name: self.class.name().to_owned(),
            field_name: slot.to_string(),
        })?;
        let kind = *layout.slot_kinds.get(slot).ok_or_else(|| FieldNotFound {
            class_name: self.class.name().to_owned(),
            field_name: slot.to_string(),
        })?;
        let volatile = layout.fields.get(slot).is_some_and(|f| {
            f.access_flags()
                .contains(ristretto_classfile::FieldAccessFlags::VOLATILE)
        });
        let is_referent =
            layout.reference_kind.is_some() && layout.referent_byte_offset == Some(byte_offset);
        let raw = RawFieldValue::from_value(&value)?;
        // SAFETY: `self.header` is a live rooted instance with validated field at `byte_offset`.
        unsafe {
            flat_write_field_raw(
                &self.gc,
                self.header,
                byte_offset,
                kind,
                raw,
                volatile,
                is_referent,
            )
        }
    }

    /// Tests Java `Reference.refersTo(target)` without resurrecting the referent.
    ///
    /// # Errors
    /// Returns an error if this class has no `java.lang.ref.Reference.referent` field.
    pub fn referent_refers_to(&self, target: &Value) -> Result<bool> {
        let slot = self
            .class
            .java_reference_field_slot(crate::JavaReferenceField::Referent)?;
        let layout = self.class.instance_layout()?;
        let byte_offset = *layout.slot_offsets.get(slot).ok_or_else(|| FieldNotFound {
            class_name: self.class.name().to_owned(),
            field_name: slot.to_string(),
        })?;
        let candidate = match target {
            Value::Object(Some(obj)) => obj.header_ptr(),
            Value::Object(None) => std::ptr::null_mut(),
            _ => return Ok(false),
        };
        // SAFETY: `byte_offset` is `Reference.referent` inside this live rooted object.
        Ok(unsafe {
            self.gc
                .refers_to_barrier(self.header, byte_offset as usize, candidate)
        })
    }

    /// Reads a field visible from `class`.
    ///
    /// # Errors
    /// Returns an error if the field is not found.
    pub fn value_in_class<K: FieldKey>(&self, class: &Class, key: K) -> Result<Value> {
        let (_slot, _field, byte_offset, kind, volatile, is_referent) =
            self.resolve_field(class, key)?;
        // SAFETY: `byte_offset` is validated for `self.header`.
        let raw = unsafe {
            flat_read_field_raw(
                &self.gc,
                self.header,
                byte_offset,
                kind,
                volatile,
                is_referent,
            )
        };
        Ok(raw.into_value(&self.gc))
    }

    /// Reads a field by name or slot index on the object's concrete class.
    ///
    /// # Errors
    /// Returns an error if the field is not found.
    pub fn value<K: FieldKey>(&self, key: K) -> Result<Value> {
        self.value_in_class(&self.class, key)
    }

    /// Writes a field visible from `class` after checking field type constraints.
    ///
    /// # Errors
    /// Returns an error if the field is not found or `value` is incompatible.
    pub fn set_value_in_class<K: FieldKey>(
        &mut self,
        class: &Class,
        key: K,
        value: Value,
    ) -> Result<()> {
        let (_slot, field, byte_offset, kind, volatile, is_referent) =
            self.resolve_field(class, key)?;
        let checked = field.checked_value(value)?;
        let raw = RawFieldValue::from_value(&checked)?;
        // SAFETY: `byte_offset` is validated for `self.header`.
        unsafe {
            flat_write_field_raw(
                &self.gc,
                self.header,
                byte_offset,
                kind,
                raw,
                volatile,
                is_referent,
            )
        }
    }

    /// Writes a field on the object's concrete class after type validation.
    ///
    /// # Errors
    /// Returns an error if the field is not found or `value` is incompatible.
    pub fn set_value<K: FieldKey>(&mut self, key: K, value: Value) -> Result<()> {
        let class = self.class.clone();
        self.set_value_in_class(&class, key, value)
    }

    /// Reads a field on the object's concrete class with at least `ordering` memory ordering
    /// (upgraded to `Ordering::SeqCst` when the field is declared `volatile`).
    ///
    /// # Errors
    /// Returns an error if the field is not found.
    pub fn value_ordered<K: FieldKey>(&self, key: K, ordering: Ordering) -> Result<Value> {
        let (_slot, _field, byte_offset, kind, volatile, is_referent) =
            self.resolve_field(&self.class, key)?;
        let ord = if volatile { Ordering::SeqCst } else { ordering };
        // SAFETY: `byte_offset` is validated for `self.header`.
        let raw = unsafe {
            flat_read_field_ordered(&self.gc, self.header, byte_offset, kind, ord, is_referent)
        };
        Ok(raw.into_value(&self.gc))
    }

    /// Writes a field on the object's concrete class after type validation with at least
    /// `ordering` memory ordering (upgraded to `Ordering::SeqCst` for `volatile` fields).
    ///
    /// # Errors
    /// Returns an error if the field is not found or `value` is incompatible.
    pub fn set_value_ordered<K: FieldKey>(
        &mut self,
        key: K,
        value: Value,
        ordering: Ordering,
    ) -> Result<()> {
        let (_slot, field, byte_offset, kind, volatile, is_referent) =
            self.resolve_field(&self.class, key)?;
        let checked = field.checked_value(value)?;
        let raw = RawFieldValue::from_value(&checked)?;
        let ord = if volatile { Ordering::SeqCst } else { ordering };
        // SAFETY: `byte_offset` is validated for `self.header`.
        unsafe {
            flat_write_field_ordered(
                &self.gc,
                self.header,
                byte_offset,
                kind,
                raw,
                ord,
                is_referent,
            )
        }
    }

    /// Lock-free hardware atomic CAS on any instance field slot (primitive or reference) using
    /// `Ordering::SeqCst`. Floating-point values are compared by raw IEEE-754 bit pattern.
    ///
    /// # Errors
    /// Returns an error if `slot` is out of range or `replacement` fails field type checks.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::too_many_lines,
        reason = "handles hardware CAS for all JVM flat instance field kinds"
    )]
    pub fn compare_exchange_slot(
        &self,
        slot: usize,
        expected: &Value,
        replacement: Value,
    ) -> Result<(Value, bool)> {
        let (_slot, field, byte_offset, kind, _volatile, _is_referent) =
            self.resolve_field(&self.class, slot)?;
        let checked = field.checked_value(replacement)?;
        // SAFETY: `byte_offset` is naturally aligned inside live rooted `self.header`.
        let ptr = unsafe { self.header.cast::<u8>().add(byte_offset as usize) };
        match kind {
            FlatFieldKind::Boolean => {
                // SAFETY: 1-byte aligned inside live flat object.
                let atom = unsafe { &*ptr.cast::<AtomicI8>() };
                let new_val = (checked.as_i32()? & 1) as i8;
                let Value::Int(exp_i32) = *expected else {
                    return Ok((Value::Int(i32::from(atom.load(Ordering::SeqCst))), false));
                };
                if exp_i32 != 0 && exp_i32 != 1 {
                    return Ok((Value::Int(i32::from(atom.load(Ordering::SeqCst))), false));
                }
                match atom.compare_exchange(
                    exp_i32 as i8,
                    new_val,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                ) {
                    Ok(old) => Ok((Value::Int(i32::from(old)), true)),
                    Err(old) => Ok((Value::Int(i32::from(old)), false)),
                }
            }
            FlatFieldKind::Byte => {
                // SAFETY: 1-byte aligned inside live flat object.
                let atom = unsafe { &*ptr.cast::<AtomicI8>() };
                let new_val = checked.as_i32()? as i8;
                let Value::Int(exp_i32) = *expected else {
                    return Ok((Value::Int(i32::from(atom.load(Ordering::SeqCst))), false));
                };
                let Ok(exp_val) = i8::try_from(exp_i32) else {
                    return Ok((Value::Int(i32::from(atom.load(Ordering::SeqCst))), false));
                };
                match atom.compare_exchange(exp_val, new_val, Ordering::SeqCst, Ordering::SeqCst) {
                    Ok(old) => Ok((Value::Int(i32::from(old)), true)),
                    Err(old) => Ok((Value::Int(i32::from(old)), false)),
                }
            }
            FlatFieldKind::Char => {
                // SAFETY: 2-byte aligned inside live flat object.
                let atom = unsafe { &*ptr.cast::<AtomicU16>() };
                let new_val = checked.as_i32()? as u16;
                let Value::Int(exp_i32) = *expected else {
                    return Ok((Value::Int(i32::from(atom.load(Ordering::SeqCst))), false));
                };
                let Ok(exp_val) = u16::try_from(exp_i32) else {
                    return Ok((Value::Int(i32::from(atom.load(Ordering::SeqCst))), false));
                };
                match atom.compare_exchange(exp_val, new_val, Ordering::SeqCst, Ordering::SeqCst) {
                    Ok(old) => Ok((Value::Int(i32::from(old)), true)),
                    Err(old) => Ok((Value::Int(i32::from(old)), false)),
                }
            }
            FlatFieldKind::Short => {
                // SAFETY: 2-byte aligned inside live flat object.
                let atom = unsafe { &*ptr.cast::<AtomicI16>() };
                let new_val = checked.as_i32()? as i16;
                let Value::Int(exp_i32) = *expected else {
                    return Ok((Value::Int(i32::from(atom.load(Ordering::SeqCst))), false));
                };
                let Ok(exp_val) = i16::try_from(exp_i32) else {
                    return Ok((Value::Int(i32::from(atom.load(Ordering::SeqCst))), false));
                };
                match atom.compare_exchange(exp_val, new_val, Ordering::SeqCst, Ordering::SeqCst) {
                    Ok(old) => Ok((Value::Int(i32::from(old)), true)),
                    Err(old) => Ok((Value::Int(i32::from(old)), false)),
                }
            }
            FlatFieldKind::Int => {
                // SAFETY: 4-byte aligned inside live flat object.
                let atom = unsafe { &*ptr.cast::<AtomicI32>() };
                let new_val = checked.as_i32()?;
                let Value::Int(exp_val) = *expected else {
                    return Ok((Value::Int(atom.load(Ordering::SeqCst)), false));
                };
                match atom.compare_exchange(exp_val, new_val, Ordering::SeqCst, Ordering::SeqCst) {
                    Ok(old) => Ok((Value::Int(old), true)),
                    Err(old) => Ok((Value::Int(old), false)),
                }
            }
            FlatFieldKind::Float => {
                // SAFETY: 4-byte aligned inside live flat object.
                let atom = unsafe { &*ptr.cast::<AtomicI32>() };
                let new_bits = checked.as_f32()?.to_bits().cast_signed();
                let Value::Float(exp_val) = *expected else {
                    let cur = f32::from_bits(atom.load(Ordering::SeqCst).cast_unsigned());
                    return Ok((Value::Float(cur), false));
                };
                let exp_bits = exp_val.to_bits().cast_signed();
                match atom.compare_exchange(exp_bits, new_bits, Ordering::SeqCst, Ordering::SeqCst)
                {
                    Ok(old) => Ok((Value::Float(f32::from_bits(old.cast_unsigned())), true)),
                    Err(old) => Ok((Value::Float(f32::from_bits(old.cast_unsigned())), false)),
                }
            }
            FlatFieldKind::Long => {
                // SAFETY: 8-byte aligned inside live flat object.
                let atom = unsafe { &*ptr.cast::<AtomicI64>() };
                let new_val = checked.as_i64()?;
                let Value::Long(exp_val) = *expected else {
                    return Ok((Value::Long(atom.load(Ordering::SeqCst)), false));
                };
                match atom.compare_exchange(exp_val, new_val, Ordering::SeqCst, Ordering::SeqCst) {
                    Ok(old) => Ok((Value::Long(old), true)),
                    Err(old) => Ok((Value::Long(old), false)),
                }
            }
            FlatFieldKind::Double => {
                // SAFETY: 8-byte aligned inside live flat object.
                let atom = unsafe { &*ptr.cast::<AtomicI64>() };
                let new_bits = checked.as_f64()?.to_bits().cast_signed();
                let Value::Double(exp_val) = *expected else {
                    let cur = f64::from_bits(atom.load(Ordering::SeqCst).cast_unsigned());
                    return Ok((Value::Double(cur), false));
                };
                let exp_bits = exp_val.to_bits().cast_signed();
                match atom.compare_exchange(exp_bits, new_bits, Ordering::SeqCst, Ordering::SeqCst)
                {
                    Ok(old) => Ok((Value::Double(f64::from_bits(old.cast_unsigned())), true)),
                    Err(old) => Ok((Value::Double(f64::from_bits(old.cast_unsigned())), false)),
                }
            }
            FlatFieldKind::Reference => self.compare_exchange_ref_slot(slot, expected, checked),
        }
    }

    /// Writes a field without running `Field::checked_value` (used by runtime internals).
    ///
    /// # Errors
    /// Returns an error if the field is not found or value kind mismatches storage.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "matches Object::set_value_unchecked signature"
    )]
    pub fn set_value_unchecked<K: FieldKey>(&mut self, key: K, value: Value) -> Result<()> {
        let (_slot, _field, byte_offset, kind, volatile, is_referent) =
            self.resolve_field(&self.class, key)?;
        let raw = RawFieldValue::from_value(&value)?;
        // SAFETY: `byte_offset` is validated for `self.header`.
        unsafe {
            flat_write_field_raw(
                &self.gc,
                self.header,
                byte_offset,
                kind,
                raw,
                volatile,
                is_referent,
            )
        }
    }

    /// Lock-free hardware atomic CAS on an `int`/`float`/subword field slot (for `Unsafe`/`VarHandle`).
    ///
    /// # Errors
    /// Returns an error if `slot` is out of range or has an incompatible field width.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "subword atomic CAS narrowing"
    )]
    pub fn compare_exchange_int_slot(
        &self,
        slot: usize,
        expected: i32,
        new: i32,
        mask: i32,
    ) -> Result<i32> {
        let (byte_offset, kind) = self.class.field_byte_offset(slot)?;
        // SAFETY: `byte_offset` is naturally aligned inside live rooted `self.header`.
        let ptr = unsafe { self.header.cast::<u8>().add(byte_offset as usize) };
        match kind {
            FlatFieldKind::Int | FlatFieldKind::Float => {
                // SAFETY: 4-byte aligned.
                let atom = unsafe { &*ptr.cast::<AtomicI32>() };
                let mut cur = atom.load(Ordering::Acquire);
                loop {
                    if (cur & mask) != (expected & mask) {
                        return Ok(cur);
                    }
                    let next = (cur & !mask) | (new & mask);
                    match atom.compare_exchange_weak(cur, next, Ordering::SeqCst, Ordering::Acquire)
                    {
                        Ok(old) => return Ok(old),
                        Err(obs) => cur = obs,
                    }
                }
            }
            FlatFieldKind::Short => {
                // SAFETY: 2-byte aligned.
                let atom = unsafe { &*ptr.cast::<AtomicI16>() };
                let exp16 = (expected & mask) as i16;
                let new16 = (new & mask) as i16;
                match atom.compare_exchange(exp16, new16, Ordering::SeqCst, Ordering::Acquire) {
                    Ok(old) | Err(old) => Ok(i32::from(old)),
                }
            }
            FlatFieldKind::Char => {
                // SAFETY: 2-byte aligned.
                let atom = unsafe { &*ptr.cast::<AtomicU16>() };
                let exp16 = (expected & mask) as u16;
                let new16 = (new & mask) as u16;
                match atom.compare_exchange(exp16, new16, Ordering::SeqCst, Ordering::Acquire) {
                    Ok(old) | Err(old) => Ok(i32::from(old)),
                }
            }
            FlatFieldKind::Byte | FlatFieldKind::Boolean => {
                // SAFETY: 1-byte aligned.
                let atom = unsafe { &*ptr.cast::<AtomicI8>() };
                let exp8 = if kind == FlatFieldKind::Boolean {
                    i8::from((expected & mask) != 0)
                } else {
                    (expected & mask) as i8
                };
                let new8 = if kind == FlatFieldKind::Boolean {
                    i8::from((new & mask) != 0)
                } else {
                    (new & mask) as i8
                };
                match atom.compare_exchange(exp8, new8, Ordering::SeqCst, Ordering::Acquire) {
                    Ok(old) | Err(old) => Ok(i32::from(old)),
                }
            }
            _ => Err(InvalidValueType(format!(
                "Invalid integer atomic field kind {kind:?} at slot {slot}"
            ))),
        }
    }

    /// Lock-free hardware atomic CAS on a `long`/`double` field slot.
    ///
    /// # Errors
    /// Returns an error if `slot` is out of range or not 64-bit numeric.
    pub fn compare_exchange_long_slot(&self, slot: usize, expected: i64, new: i64) -> Result<i64> {
        let (byte_offset, kind) = self.class.field_byte_offset(slot)?;
        if !matches!(kind, FlatFieldKind::Long | FlatFieldKind::Double) {
            return Err(InvalidValueType(format!(
                "Expected long/double field at slot {slot}, found {kind:?}"
            )));
        }
        // SAFETY: 8-byte aligned inside live rooted `self.header`.
        let atom = unsafe {
            &*self
                .header
                .cast::<u8>()
                .add(byte_offset as usize)
                .cast::<AtomicI64>()
        };
        match atom.compare_exchange(expected, new, Ordering::SeqCst, Ordering::Acquire) {
            Ok(old) | Err(old) => Ok(old),
        }
    }

    /// Lock-free hardware atomic CAS on a reference field slot with SATB + card barrier on success.
    ///
    /// # Errors
    /// Returns an error if `slot` is not a reference field or `replacement` is not an object.
    pub fn compare_exchange_ref_slot(
        &self,
        slot: usize,
        expected: &Value,
        replacement: Value,
    ) -> Result<(Value, bool)> {
        let layout = self.class.instance_layout()?;
        let byte_offset = *layout.slot_offsets.get(slot).ok_or_else(|| FieldNotFound {
            class_name: self.class.name().to_owned(),
            field_name: slot.to_string(),
        })?;
        let kind = *layout.slot_kinds.get(slot).ok_or_else(|| FieldNotFound {
            class_name: self.class.name().to_owned(),
            field_name: slot.to_string(),
        })?;
        if kind != FlatFieldKind::Reference {
            return Err(InvalidValueType(format!(
                "Expected reference field at slot {slot}"
            )));
        }
        let Value::Object(rep_opt) = replacement else {
            return Err(InvalidValueType("Expected object replacement".to_owned()));
        };
        let expected_ptr = match expected {
            Value::Object(Some(o)) => o.header_ptr(),
            Value::Object(None) => std::ptr::null_mut(),
            _ => return Ok((self.value_at_slot(slot)?, false)),
        };
        let new_ptr = rep_opt
            .as_ref()
            .map_or(std::ptr::null_mut(), GcObject::header_ptr);
        // SAFETY: pointer-aligned inside live rooted `self.header`.
        let atom = unsafe {
            &*self
                .header
                .cast::<u8>()
                .add(byte_offset as usize)
                .cast::<AtomicPtr<ObjectHeader>>()
        };
        match atom.compare_exchange(expected_ptr, new_ptr, Ordering::SeqCst, Ordering::Acquire) {
            Ok(old_ptr) => {
                if !old_ptr.is_null() || !new_ptr.is_null() {
                    let slot_addr = (self.header as usize).saturating_add(byte_offset as usize);
                    self.gc
                        .write_barrier_ref(HeapRef(self.header), slot_addr, HeapRef(old_ptr));
                }
                let witness =
                    Value::Object(GcObject::from_heap_ref_rooted(&self.gc, HeapRef(old_ptr)));
                Ok((witness, true))
            }
            Err(actual_ptr) => {
                let witness = Value::Object(GcObject::from_heap_ref_rooted(
                    &self.gc,
                    HeapRef(actual_ptr),
                ));
                Ok((witness, false))
            }
        }
    }

    fn class_value(&self, expected_class_name: &str) -> Result<Value> {
        let class_name = self.class.name();
        if class_name != expected_class_name {
            return Err(InvalidValueType(
                [
                    "Expected class ",
                    expected_class_name,
                    "; found ",
                    class_name,
                ]
                .concat(),
            ));
        }
        self.value("value")
    }

    /// Unboxes `java/lang/Boolean`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Boolean`.
    pub fn as_bool(&self) -> Result<bool> {
        Ok(self.class_value("java/lang/Boolean")?.as_i32()? != 0)
    }

    /// Unboxes `java/lang/Character`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Character` or invalid char.
    pub fn as_char(&self) -> Result<char> {
        let value = self.class_value("java/lang/Character")?.as_i32()?;
        char::try_from(value.cast_unsigned())
            .map_err(|_| InvalidValueType("Invalid character value".to_owned()))
    }

    /// Unboxes `java/lang/Byte` as `i8`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Byte`.
    pub fn as_i8(&self) -> Result<i8> {
        let value = self.class_value("java/lang/Byte")?.as_i32()?;
        i8::try_from(value).map_err(|_| InvalidValueType("Invalid byte value".to_owned()))
    }

    /// Unboxes `java/lang/Byte` as `u8`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Byte`.
    pub fn as_u8(&self) -> Result<u8> {
        Ok(self.as_i8()?.cast_unsigned())
    }

    /// Unboxes `java/lang/Short` as `i16`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Short`.
    pub fn as_i16(&self) -> Result<i16> {
        let value = self.class_value("java/lang/Short")?.as_i32()?;
        i16::try_from(value).map_err(|_| InvalidValueType("Invalid short value".to_owned()))
    }

    /// Unboxes `java/lang/Short` as `u16`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Short`.
    pub fn as_u16(&self) -> Result<u16> {
        Ok(self.as_i16()?.cast_unsigned())
    }

    /// Unboxes `java/lang/Integer` as `i32`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Integer`.
    pub fn as_i32(&self) -> Result<i32> {
        self.class_value("java/lang/Integer")?.as_i32()
    }

    /// Unboxes `java/lang/Integer` as `u32`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Integer`.
    pub fn as_u32(&self) -> Result<u32> {
        Ok(self.as_i32()?.cast_unsigned())
    }

    /// Unboxes `java/lang/Long` as `i64`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Long`.
    pub fn as_i64(&self) -> Result<i64> {
        self.class_value("java/lang/Long")?.as_i64()
    }

    /// Unboxes `java/lang/Long` as `u64`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Long`.
    pub fn as_u64(&self) -> Result<u64> {
        Ok(self.as_i64()?.cast_unsigned())
    }

    /// Unboxes `java/lang/Long` as `isize`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Long`.
    #[expect(clippy::cast_possible_truncation)]
    pub fn as_isize(&self) -> Result<isize> {
        Ok(self.as_i64()? as isize)
    }

    /// Unboxes `java/lang/Long` as `usize`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Long`.
    #[expect(clippy::cast_possible_truncation)]
    pub fn as_usize(&self) -> Result<usize> {
        Ok(self.as_u64()? as usize)
    }

    /// Unboxes `java/lang/Float` as `f32`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Float`.
    pub fn as_f32(&self) -> Result<f32> {
        self.class_value("java/lang/Float")?.as_f32()
    }

    /// Unboxes `java/lang/Double` as `f64`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Double`.
    pub fn as_f64(&self) -> Result<f64> {
        self.class_value("java/lang/Double")?.as_f64()
    }

    /// Extracts a Rust `String` from a `java/lang/String` instance (supports both Java 8 `char[]`
    /// and Java 9+ compact `byte[]` Latin-1 / UTF-16).
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/String` or invalid UTF-16.
    pub fn as_string(&self) -> Result<String> {
        let value = self.class_value("java/lang/String")?;
        let Value::Object(Some(backing)) = value else {
            return Err(InvalidValueType(
                "Expected an object field value".to_owned(),
            ));
        };
        match backing.as_reference()? {
            FlatReference::ByteArray(bytes) => {
                let coder = self.value("coder")?.as_i32()?;
                if coder == 0 {
                    Ok(bytes
                        .iter()
                        .map(|&byte| char::from(byte.cast_unsigned()))
                        .collect())
                } else {
                    let (chunks, remainder) = bytes.as_chunks::<2>();
                    if !remainder.is_empty() {
                        return Err(ParseError("Invalid UTF-16 byte length".to_owned()));
                    }
                    let code_units: Vec<u16> = chunks
                        .iter()
                        .map(|&[first, second]| {
                            u16::from_ne_bytes([first.cast_unsigned(), second.cast_unsigned()])
                        })
                        .collect();
                    String::from_utf16(&code_units).map_err(|error| ParseError(error.to_string()))
                }
            }
            FlatReference::CharArray(chars) => {
                String::from_utf16(chars).map_err(|error| ParseError(error.to_string()))
            }
            _ => {
                if self.class.class_file().version <= JAVA_8 {
                    Err(InvalidValueType("Expected a char array value".to_owned()))
                } else {
                    Err(InvalidValueType("Expected a byte array value".to_owned()))
                }
            }
        }
    }

    pub(crate) fn equal_with_visited(
        &self,
        other: &Self,
        visited: &mut AHashSet<(*mut ObjectHeader, *mut ObjectHeader)>,
    ) -> bool {
        if self.header == other.header {
            return true;
        }
        if !visited.insert((self.header, other.header)) {
            return true;
        }
        if !Arc::ptr_eq(&self.class, &other.class) && self.class.name() != other.class.name() {
            return false;
        }
        let Ok(layout) = self.class.instance_layout() else {
            return false;
        };
        for slot in 0..layout.fields.len() {
            let (Ok(a), Ok(b)) = (self.value_at_slot(slot), other.value_at_slot(slot)) else {
                return false;
            };
            if !values_equal_with_visited(&a, &b, visited) {
                return false;
            }
        }
        true
    }
}

impl Debug for FlatObjectView<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Object({})", self.class.name())?;
        let Ok(layout) = self.class.instance_layout() else {
            return Ok(());
        };
        if !layout.fields.is_empty() {
            writeln!(f)?;
        }
        for (slot, field) in layout.fields.iter().enumerate() {
            let name = field.name();
            if let Ok(value) = self.value_at_slot(slot) {
                writeln!(f, "  {name}={value}")?;
            }
        }
        Ok(())
    }
}

impl Display for FlatObjectView<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let class_name = self.class.name();
        match class_name {
            "java/lang/Boolean" => match self.as_bool() {
                Ok(value) => write!(f, "Boolean({value})"),
                Err(error) => write!(f, "Boolean({error:?})"),
            },
            "java/lang/Character" => match self.as_char() {
                Ok(value) => write!(f, "Character('{value}')"),
                Err(error) => write!(f, "Character({error:?})"),
            },
            "java/lang/Byte" => match self.as_i8() {
                Ok(value) => write!(f, "Byte({value})"),
                Err(error) => write!(f, "Byte({error:?})"),
            },
            "java/lang/Short" => match self.as_i16() {
                Ok(value) => write!(f, "Short({value})"),
                Err(error) => write!(f, "Short({error:?})"),
            },
            "java/lang/Integer" => match self.as_i32() {
                Ok(value) => write!(f, "Integer({value})"),
                Err(error) => write!(f, "Integer({error:?})"),
            },
            "java/lang/Long" => match self.as_i64() {
                Ok(value) => write!(f, "Long({value})"),
                Err(error) => write!(f, "Long({error:?})"),
            },
            "java/lang/Float" => match self.as_f32() {
                Ok(value) => write!(f, "Float({value})"),
                Err(error) => write!(f, "Float({error:?})"),
            },
            "java/lang/Double" => match self.as_f64() {
                Ok(value) => write!(f, "Double({value})"),
                Err(error) => write!(f, "Double({error:?})"),
            },
            "java/lang/String" => match self.as_string() {
                Ok(value) => write!(f, "String(\"{value}\")"),
                Err(error) => write!(f, "String({error:?})"),
            },
            "java/lang/Class" => match self.value("name") {
                Ok(value) => match value.as_string() {
                    Ok(value) => write!(f, "Class({value})"),
                    Err(error) => write!(f, "Class({error:?})"),
                },
                Err(error) => write!(f, "Class({error:?})"),
            },
            _ => write!(f, "Object(class {class_name})"),
        }
    }
}

impl PartialEq for FlatObjectView<'_> {
    fn eq(&self, other: &Self) -> bool {
        let mut visited = AHashSet::new();
        self.equal_with_visited(other, &mut visited)
    }
}

impl Eq for FlatObjectView<'_> {}

impl Hash for FlatObjectView<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.class.name().hash(state);
        if let Ok(layout) = self.class.instance_layout() {
            for slot in 0..layout.fields.len() {
                if let Ok(val) = self.value_at_slot(slot) {
                    val.hash(state);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// `FlatReference` & `FlatReferenceMut` — Zero-Lock Classified Views
// ---------------------------------------------------------------------------

/// Zero-lock classified read view over any flat Immix Java object or array.
pub enum FlatReference<'a> {
    BooleanArray(&'a [i8]),
    ByteArray(&'a [i8]),
    CharArray(&'a [u16]),
    ShortArray(&'a [i16]),
    IntArray(&'a [i32]),
    LongArray(&'a [i64]),
    FloatArray(&'a [f32]),
    DoubleArray(&'a [f64]),
    Array(FlatObjectArray<'a>),
    Object(FlatObjectView<'a>),
}

impl FlatReference<'_> {
    /// Returns the JVM class name of this reference.
    ///
    /// # Errors
    /// Never fails on valid flat objects.
    pub fn class_name(&self) -> Result<String> {
        Ok(match self {
            Self::BooleanArray(_) => "[Z".to_owned(),
            Self::ByteArray(_) => "[B".to_owned(),
            Self::CharArray(_) => "[C".to_owned(),
            Self::ShortArray(_) => "[S".to_owned(),
            Self::IntArray(_) => "[I".to_owned(),
            Self::LongArray(_) => "[J".to_owned(),
            Self::FloatArray(_) => "[F".to_owned(),
            Self::DoubleArray(_) => "[D".to_owned(),
            Self::Array(array) => array.class.name().to_owned(),
            Self::Object(object) => object.class.name().to_owned(),
        })
    }

    /// Returns a slice of `boolean[]` elements (stored as `i8`).
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a boolean array.
    pub fn as_bool_vec_ref(&self) -> Result<&[i8]> {
        match self {
            Self::BooleanArray(a) => Ok(a),
            _ => Err(InvalidValueType("Expected boolean array".to_owned())),
        }
    }

    /// Returns a slice of `byte[]` elements.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a byte array.
    pub fn as_byte_vec_ref(&self) -> Result<&[i8]> {
        match self {
            Self::ByteArray(a) => Ok(a),
            _ => Err(InvalidValueType("Expected byte array".to_owned())),
        }
    }

    /// Returns a slice of `char[]` elements.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a char array.
    pub fn as_char_vec_ref(&self) -> Result<&[u16]> {
        match self {
            Self::CharArray(a) => Ok(a),
            _ => Err(InvalidValueType("Expected char array".to_owned())),
        }
    }

    /// Returns a slice of `short[]` elements.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a short array.
    pub fn as_short_vec_ref(&self) -> Result<&[i16]> {
        match self {
            Self::ShortArray(a) => Ok(a),
            _ => Err(InvalidValueType("Expected short array".to_owned())),
        }
    }

    /// Returns a slice of `int[]` elements.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not an int array.
    pub fn as_int_vec_ref(&self) -> Result<&[i32]> {
        match self {
            Self::IntArray(a) => Ok(a),
            _ => Err(InvalidValueType("Expected int array".to_owned())),
        }
    }

    /// Returns a slice of `long[]` elements.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a long array.
    pub fn as_long_vec_ref(&self) -> Result<&[i64]> {
        match self {
            Self::LongArray(a) => Ok(a),
            _ => Err(InvalidValueType("Expected long array".to_owned())),
        }
    }

    /// Returns a slice of `float[]` elements.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a float array.
    pub fn as_float_vec_ref(&self) -> Result<&[f32]> {
        match self {
            Self::FloatArray(a) => Ok(a),
            _ => Err(InvalidValueType("Expected float array".to_owned())),
        }
    }

    /// Returns a slice of `double[]` elements.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a double array.
    pub fn as_double_vec_ref(&self) -> Result<&[f64]> {
        match self {
            Self::DoubleArray(a) => Ok(a),
            _ => Err(InvalidValueType("Expected double array".to_owned())),
        }
    }

    /// Returns a raw byte view over any primitive array.
    #[must_use]
    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::BooleanArray(a) | Self::ByteArray(a) => Some(bytemuck::cast_slice(a)),
            Self::CharArray(a) => Some(bytemuck::cast_slice(a)),
            Self::ShortArray(a) => Some(bytemuck::cast_slice(a)),
            Self::IntArray(a) => Some(bytemuck::cast_slice(a)),
            Self::LongArray(a) => Some(bytemuck::cast_slice(a)),
            Self::FloatArray(a) => Some(bytemuck::cast_slice(a)),
            Self::DoubleArray(a) => Some(bytemuck::cast_slice(a)),
            Self::Array(_) | Self::Object(_) => None,
        }
    }

    /// Returns the `FlatObjectView` if this is a Java class instance.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if this is an array.
    pub fn as_object_ref(&self) -> Result<&FlatObjectView<'_>> {
        match self {
            Self::Object(o) => Ok(o),
            _ => Err(InvalidValueType("Expected object".to_owned())),
        }
    }

    /// Returns `(class, elements)` for a reference array.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if this is not a reference array.
    pub fn as_class_vec_ref(&self) -> Result<(Arc<Class>, Vec<Value>)> {
        match self {
            Self::Array(array) => Ok((Arc::clone(&array.class), array.to_vec())),
            _ => Err(InvalidValueType("Expected reference array".to_owned())),
        }
    }

    /// Address-based hash code.
    #[must_use]
    pub fn hash_code(&self) -> usize {
        match self {
            Self::BooleanArray(a) | Self::ByteArray(a) => a.as_ptr() as usize,
            Self::CharArray(a) => a.as_ptr() as usize,
            Self::ShortArray(a) => a.as_ptr() as usize,
            Self::IntArray(a) => a.as_ptr() as usize,
            Self::LongArray(a) => a.as_ptr() as usize,
            Self::FloatArray(a) => a.as_ptr() as usize,
            Self::DoubleArray(a) => a.as_ptr() as usize,
            Self::Array(a) => a.header as usize,
            Self::Object(o) => o.header as usize,
        }
    }

    /// Unboxes `java/lang/Boolean`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Boolean`.
    pub fn as_bool(&self) -> Result<bool> {
        self.as_object_ref()?.as_bool()
    }

    /// Unboxes `java/lang/Character`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Character`.
    pub fn as_char(&self) -> Result<char> {
        self.as_object_ref()?.as_char()
    }

    /// Unboxes `java/lang/Byte`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Byte`.
    pub fn as_i8(&self) -> Result<i8> {
        self.as_object_ref()?.as_i8()
    }

    /// Unboxes `java/lang/Byte` as `u8`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Byte`.
    pub fn as_u8(&self) -> Result<u8> {
        self.as_object_ref()?.as_u8()
    }

    /// Unboxes `java/lang/Short`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Short`.
    pub fn as_i16(&self) -> Result<i16> {
        self.as_object_ref()?.as_i16()
    }

    /// Unboxes `java/lang/Short` as `u16`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Short`.
    pub fn as_u16(&self) -> Result<u16> {
        self.as_object_ref()?.as_u16()
    }

    /// Unboxes `java/lang/Integer`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Integer`.
    pub fn as_i32(&self) -> Result<i32> {
        self.as_object_ref()?.as_i32()
    }

    /// Unboxes `java/lang/Integer` as `u32`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Integer`.
    pub fn as_u32(&self) -> Result<u32> {
        self.as_object_ref()?.as_u32()
    }

    /// Unboxes `java/lang/Long`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Long`.
    pub fn as_i64(&self) -> Result<i64> {
        self.as_object_ref()?.as_i64()
    }

    /// Unboxes `java/lang/Long` as `u64`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Long`.
    pub fn as_u64(&self) -> Result<u64> {
        self.as_object_ref()?.as_u64()
    }

    /// Unboxes `java/lang/Long` as `isize`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Long`.
    pub fn as_isize(&self) -> Result<isize> {
        self.as_object_ref()?.as_isize()
    }

    /// Unboxes `java/lang/Long` as `usize`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Long`.
    pub fn as_usize(&self) -> Result<usize> {
        self.as_object_ref()?.as_usize()
    }

    /// Unboxes `java/lang/Float`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Float`.
    pub fn as_f32(&self) -> Result<f32> {
        self.as_object_ref()?.as_f32()
    }

    /// Unboxes `java/lang/Double`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/Double`.
    pub fn as_f64(&self) -> Result<f64> {
        self.as_object_ref()?.as_f64()
    }

    /// Extracts a Rust `String` from a `java/lang/String`.
    ///
    /// # Errors
    /// Returns an error if not a `java/lang/String`.
    pub fn as_string(&self) -> Result<String> {
        self.as_object_ref()?.as_string()
    }
}

impl Debug for FlatReference<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BooleanArray(a) => write!(f, "BooleanArray({a:?})"),
            Self::ByteArray(a) => write!(f, "ByteArray({a:?})"),
            Self::CharArray(a) => write!(f, "CharArray({a:?})"),
            Self::ShortArray(a) => write!(f, "ShortArray({a:?})"),
            Self::IntArray(a) => write!(f, "IntArray({a:?})"),
            Self::LongArray(a) => write!(f, "LongArray({a:?})"),
            Self::FloatArray(a) => write!(f, "FloatArray({a:?})"),
            Self::DoubleArray(a) => write!(f, "DoubleArray({a:?})"),
            Self::Array(a) => Debug::fmt(a, f),
            Self::Object(o) => Debug::fmt(o, f),
        }
    }
}

impl Display for FlatReference<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fn fmt_vec<T: Debug>(f: &mut fmt::Formatter<'_>, name: &str, slice: &[T]) -> fmt::Result {
            let mut values = Vec::with_capacity(slice.len().min(64));
            for value in slice {
                let mut text = format!("{value:?}");
                if text.len() > 100 {
                    text.truncate(97);
                    text.push_str("...");
                }
                values.push(text);
            }
            write!(f, "{name}[{}]", values.join(", "))
        }
        match self {
            Self::BooleanArray(a) => fmt_vec(f, "boolean", a),
            Self::ByteArray(a) => fmt_vec(f, "byte", a),
            Self::CharArray(a) => fmt_vec(f, "char", a),
            Self::ShortArray(a) => fmt_vec(f, "short", a),
            Self::IntArray(a) => fmt_vec(f, "int", a),
            Self::LongArray(a) => fmt_vec(f, "long", a),
            Self::FloatArray(a) => fmt_vec(f, "float", a),
            Self::DoubleArray(a) => fmt_vec(f, "double", a),
            Self::Array(a) => write!(f, "{}[{}]", a.class.array_component_type(), a.len),
            Self::Object(o) => Display::fmt(o, f),
        }
    }
}

impl Hash for FlatReference<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self {
            Self::BooleanArray(a) => {
                0u8.hash(state);
                a.hash(state);
            }
            Self::ByteArray(a) => {
                1u8.hash(state);
                a.hash(state);
            }
            Self::CharArray(a) => {
                2u8.hash(state);
                a.hash(state);
            }
            Self::ShortArray(a) => {
                3u8.hash(state);
                a.hash(state);
            }
            Self::IntArray(a) => {
                4u8.hash(state);
                a.hash(state);
            }
            Self::LongArray(a) => {
                5u8.hash(state);
                a.hash(state);
            }
            Self::FloatArray(a) => {
                6u8.hash(state);
                for v in *a {
                    v.to_bits().hash(state);
                }
            }
            Self::DoubleArray(a) => {
                7u8.hash(state);
                for v in *a {
                    v.to_bits().hash(state);
                }
            }
            Self::Array(a) => {
                8u8.hash(state);
                a.class.name().hash(state);
                a.len.hash(state);
                for v in a.to_vec() {
                    v.hash(state);
                }
            }
            Self::Object(o) => {
                9u8.hash(state);
                o.hash(state);
            }
        }
    }
}

/// Zero-lock classified mutable view over any flat Immix Java object or array.
#[derive(Debug)]
pub enum FlatReferenceMut<'a> {
    BooleanArray(&'a mut [i8]),
    ByteArray(&'a mut [i8]),
    CharArray(&'a mut [u16]),
    ShortArray(&'a mut [i16]),
    IntArray(&'a mut [i32]),
    LongArray(&'a mut [i64]),
    FloatArray(&'a mut [f32]),
    DoubleArray(&'a mut [f64]),
    Array(FlatObjectArray<'a>),
    Object(FlatObjectView<'a>),
}

impl<'a> FlatReferenceMut<'a> {
    /// Returns a mutable raw byte view over any primitive array.
    #[must_use]
    pub fn as_bytes_mut(&mut self) -> Option<&mut [u8]> {
        match self {
            Self::BooleanArray(a) | Self::ByteArray(a) => Some(bytemuck::cast_slice_mut(a)),
            Self::CharArray(a) => Some(bytemuck::cast_slice_mut(a)),
            Self::ShortArray(a) => Some(bytemuck::cast_slice_mut(a)),
            Self::IntArray(a) => Some(bytemuck::cast_slice_mut(a)),
            Self::LongArray(a) => Some(bytemuck::cast_slice_mut(a)),
            Self::FloatArray(a) => Some(bytemuck::cast_slice_mut(a)),
            Self::DoubleArray(a) => Some(bytemuck::cast_slice_mut(a)),
            Self::Array(_) | Self::Object(_) => None,
        }
    }

    /// Returns a mutable reference to `FlatObjectView` if this is a class instance.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if this is an array.
    pub fn as_object_mut(&mut self) -> Result<&mut FlatObjectView<'a>> {
        match self {
            Self::Object(o) => Ok(o),
            _ => Err(InvalidValueType("Expected object".to_owned())),
        }
    }

    /// Returns a read-only reference to `FlatObjectView` if this is a class instance.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if this is an array.
    pub fn as_object_ref(&self) -> Result<&FlatObjectView<'a>> {
        match self {
            Self::Object(o) => Ok(o),
            _ => Err(InvalidValueType("Expected object".to_owned())),
        }
    }

    /// Returns a mutable slice of `byte[]` elements.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a byte array.
    pub fn as_byte_vec_mut(&mut self) -> Result<&mut [i8]> {
        match self {
            Self::ByteArray(a) => Ok(a),
            _ => Err(InvalidValueType("Expected byte array".to_owned())),
        }
    }

    /// Returns a mutable slice of `float[]` elements.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a float array.
    pub fn as_float_vec_mut(&mut self) -> Result<&mut [f32]> {
        match self {
            Self::FloatArray(a) => Ok(a),
            _ => Err(InvalidValueType("Expected float array".to_owned())),
        }
    }

    /// Returns a mutable slice of `double[]` elements.
    ///
    /// # Errors
    /// Returns `InvalidValueType` if not a double array.
    pub fn as_double_vec_mut(&mut self) -> Result<&mut [f64]> {
        match self {
            Self::DoubleArray(a) => Ok(a),
            _ => Err(InvalidValueType("Expected double array".to_owned())),
        }
    }

    /// Sets element `index` of a flat reference array with SATB + card barrier.
    ///
    /// # Errors
    /// Returns an error if this is not a reference array, `index` is out of bounds, or `value` is not an object.
    pub fn set_array_element(&mut self, index: usize, value: Value) -> Result<()> {
        match self {
            Self::Array(array) => array.set(index, value),
            _ => Err(InvalidValueType("Expected reference array".to_owned())),
        }
    }
}

/// Structural value equality handling cycles cleanly for `PartialEq for Value`.
pub(crate) fn values_equal_with_visited(
    a: &Value,
    b: &Value,
    visited: &mut AHashSet<(*mut ObjectHeader, *mut ObjectHeader)>,
) -> bool {
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => x == y,
        (Value::Long(x), Value::Long(y)) => x == y,
        (Value::Float(x), Value::Float(y)) => x.to_bits() == y.to_bits(),
        (Value::Double(x), Value::Double(y)) => x.to_bits() == y.to_bits(),
        (Value::Object(None), Value::Object(None)) | (Value::Unused, Value::Unused) => true,
        (Value::Object(Some(x)), Value::Object(Some(y))) => {
            if x.ptr_eq(y) {
                return true;
            }
            let (Ok(rx), Ok(ry)) = (x.as_reference(), y.as_reference()) else {
                return false;
            };
            match (rx, ry) {
                (FlatReference::BooleanArray(a), FlatReference::BooleanArray(b))
                | (FlatReference::ByteArray(a), FlatReference::ByteArray(b)) => a == b,
                (FlatReference::CharArray(a), FlatReference::CharArray(b)) => a == b,
                (FlatReference::ShortArray(a), FlatReference::ShortArray(b)) => a == b,
                (FlatReference::IntArray(a), FlatReference::IntArray(b)) => a == b,
                (FlatReference::LongArray(a), FlatReference::LongArray(b)) => a == b,
                (FlatReference::FloatArray(a), FlatReference::FloatArray(b)) => {
                    a.len() == b.len()
                        && a.iter()
                            .zip(b.iter())
                            .all(|(x, y)| x.to_bits() == y.to_bits())
                }
                (FlatReference::DoubleArray(a), FlatReference::DoubleArray(b)) => {
                    a.len() == b.len()
                        && a.iter()
                            .zip(b.iter())
                            .all(|(x, y)| x.to_bits() == y.to_bits())
                }
                (FlatReference::Array(a), FlatReference::Array(b)) => {
                    if a.len != b.len || a.class.name() != b.class.name() {
                        return false;
                    }
                    if !visited.insert((a.header, b.header)) {
                        return true;
                    }
                    a.to_vec()
                        .iter()
                        .zip(b.to_vec().iter())
                        .all(|(x, y)| values_equal_with_visited(x, y, visited))
                }
                (FlatReference::Object(a), FlatReference::Object(b)) => {
                    a.equal_with_visited(&b, visited)
                }
                _ => false,
            }
        }
        _ => false,
    }
}
