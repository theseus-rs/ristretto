//! Audited zero-refcount flat Immix `HeapRef` fast-path accessors and allocation caches.
//!
//! All `HeapRef`s passed into these helpers are live managed objects owned by the current
//! thread's `JavaStack` (protected by `FrameRootScanner`) or pinned `ActiveFrame`.

#![expect(
    unsafe_code,
    reason = "audited zero-refcount flat Immix HeapRef fast-path accessors for sync interpreter"
)]

use crate::Result;
use crate::local_variables::FrameValue;
use crate::reference_cache::ReferenceCache;
use ahash::AHashSet;
use ristretto_classloader::gc_object::{
    flat_array_length_raw, flat_header_class, flat_header_class_ref, flat_read_byte_elem_raw,
    flat_read_field_raw, flat_read_prim_elem_raw, flat_read_ref_elem_checked,
    flat_try_write_ref_elem_fast, flat_write_byte_elem_raw, flat_write_field_raw,
    flat_write_prim_elem_raw,
};
use ristretto_classloader::{
    AtomicPrimitiveElement, Class, FastArrayAccess, FastRefStore, FlatFieldKind, GcObject,
    GcObjectWeak, RawFieldValue,
};
use ristretto_gc::{GarbageCollector, HeapRef};
use std::sync::{Arc, OnceLock};

/// Cached resolved target for fast synchronous `checkcast` and `instanceof` execution.
#[derive(Clone, Debug)]
pub(crate) enum CachedTypeCheck {
    /// Primitive array target (`[Z`, `[B`, `[C`, `[S`, `[I`, `[J`, `[F`, `[D`).
    /// Matches iff `header.type_id == target`.
    PrimitiveArray(u32),
    /// `java/lang/Object`; matches every non-null object or array.
    AnyObject,
    /// Concrete non-interface class or reference array `type_id`.
    /// Exact match guarantees `true`; mismatch guarantees `false` when `is_final_non_array` is set,
    /// or walks the superclass hierarchy synchronously when `target` is a non-array class.
    ExactClass {
        type_id: u32,
        is_final_non_array: bool,
        target: Option<Arc<Class>>,
    },
    /// Non-array interface or abstract class target checked synchronously via superclass /
    /// interface hierarchy traversal.
    Hierarchy(Arc<Class>),
}

/// Cached allocation and type-check metadata for a class constant-pool entry.
#[derive(Debug, Default)]
pub(crate) struct AllocRefEntry {
    /// `(type_id, instance_size, extra_flags, class)` published only after class initialization.
    pub(crate) instance: OnceLock<(u32, usize, u64, Arc<Class>)>,
    /// `(array_type_id, array_class)` for 1D reference array allocation via `anewarray`.
    pub(crate) ref_array: OnceLock<(u32, Arc<Class>)>,
    /// Resolved target metadata for synchronous `checkcast` and `instanceof` fast paths.
    pub(crate) type_check: OnceLock<CachedTypeCheck>,
    /// Weak reference to a resolved constant-pool `String` or `Class` object for synchronous `ldc`.
    pub(crate) ldc_ref: OnceLock<GcObjectWeak>,
}

impl AllocRefEntry {
    /// Returns `true` if any cached allocation or type-check target references an unloaded class
    /// or `TypeTable` ID.
    pub(crate) fn references_unloaded(
        &self,
        unloaded_class_ptrs: &AHashSet<usize>,
        unloaded_type_ids: &AHashSet<u32>,
    ) -> bool {
        if let Some((tid, _, _, class)) = self.instance.get()
            && (unloaded_type_ids.contains(tid)
                || unloaded_class_ptrs.contains(&(Arc::as_ptr(class) as usize)))
        {
            return true;
        }
        if let Some((tid, class)) = self.ref_array.get()
            && (unloaded_type_ids.contains(tid)
                || unloaded_class_ptrs.contains(&(Arc::as_ptr(class) as usize)))
        {
            return true;
        }
        match self.type_check.get() {
            Some(CachedTypeCheck::ExactClass {
                type_id, target, ..
            }) if unloaded_type_ids.contains(type_id)
                || target
                    .as_ref()
                    .is_some_and(|c| unloaded_class_ptrs.contains(&(Arc::as_ptr(c) as usize))) =>
            {
                return true;
            }
            Some(CachedTypeCheck::Hierarchy(class))
                if unloaded_class_ptrs.contains(&(Arc::as_ptr(class) as usize)) =>
            {
                return true;
            }
            _ => {}
        }
        false
    }
}

/// Per-class constant-pool cache of resolved flat allocation and type-check targets.
pub(crate) type AllocRefCache = ReferenceCache<AllocRefEntry>;

/// Reads the raw `ObjectHeader::type_id` of a live non-null flat [`HeapRef`].
#[inline]
#[must_use]
pub(crate) fn header_type_id(href: HeapRef) -> u32 {
    // SAFETY: `href` is a live non-null flat object owned by the active interpreter stack.
    unsafe { (*href.0).type_id }
}

/// Returns the stable numeric monitor handle ID for a live non-null flat [`HeapRef`].
#[inline]
#[must_use]
pub(crate) fn object_handle_i64(gc: &GarbageCollector, href: HeapRef) -> i64 {
    // SAFETY: `href` is a live non-null flat object in `gc` owned by the active interpreter stack.
    unsafe { gc.register_flat_handle(href.0) }
}

/// Returns the stable [`ristretto_gc::ObjectId`] for a live non-null flat [`HeapRef`].
#[inline]
#[must_use]
pub(crate) fn object_identity(gc: &GarbageCollector, href: HeapRef) -> ristretto_gc::ObjectId {
    // SAFETY: `href` is a live non-null flat object in `gc` owned by the active interpreter stack.
    unsafe { gc.flat_object_identity(href.0) }
}

/// Attempts to ensure a live non-null flat [`HeapRef`]'s monitor header state is inflated.
#[inline]
#[must_use]
pub(crate) fn try_inflate_monitor_sync(href: HeapRef) -> bool {
    // SAFETY: `href` is a live non-null flat object owned by the active interpreter stack.
    unsafe { GcObject::try_inflate_header_sync(href.0) }
}

/// Deflates an uncontended inflated monitor header (`10 -> 00`) while holding its heavy `Monitor`.
#[inline]
pub(crate) fn try_deflate_monitor_sync(href: HeapRef) {
    // SAFETY: `href` is a live non-null flat object whose heavy `Monitor` is currently held.
    unsafe { GcObject::try_deflate_header_sync(href.0) }
}

/// Borrows the pinned [`Class`] for a live non-null flat [`HeapRef`] with zero atomic ops.
#[inline]
#[must_use]
pub(crate) fn header_class_ref(gc: &GarbageCollector, href: HeapRef) -> Option<&Class> {
    // SAFETY: `href` is a live non-null flat object in `gc` owned by the active interpreter stack.
    unsafe { flat_header_class_ref(gc, href.0) }
}

/// Clones the `Arc<Class>` for a live non-null flat [`HeapRef`].
#[inline]
#[must_use]
pub(crate) fn header_class_arc(gc: &GarbageCollector, href: HeapRef) -> Option<Arc<Class>> {
    // SAFETY: `href` is a live non-null flat object in `gc` owned by the active interpreter stack.
    unsafe { flat_header_class(gc, href.0) }
}

/// Recursively checks whether `src` or any of its superinterfaces equals `target`.
fn implements_interface_direct(target: &Class, src: &Class) -> bool {
    let Ok(interfaces) = src.interfaces() else {
        return false;
    };
    for iface in &interfaces {
        if std::ptr::eq(target, iface.as_ref()) || implements_interface_direct(target, iface) {
            return true;
        }
    }
    false
}

/// Synchronously checks whether a loaded class `src` is assignable to a non-array `target` class
/// or interface (`!target.is_array()`).
#[inline]
#[must_use]
pub(crate) fn is_non_array_assignable_sync(target: &Class, src: &Class) -> bool {
    if let Some(ok) = target.is_assignable_from_linked_non_array(src) {
        return ok;
    }
    if std::ptr::eq(target, src) || target.name() == "java/lang/Object" {
        return true;
    }
    if target.is_interface() {
        if implements_interface_direct(target, src) {
            return true;
        }
        let mut cur = src.parent().ok().flatten();
        while let Some(parent) = cur {
            if implements_interface_direct(target, &parent) {
                return true;
            }
            cur = parent.parent().ok().flatten();
        }
        return false;
    }
    let mut cur = src.parent().ok().flatten();
    while let Some(parent) = cur {
        if std::ptr::eq(target, parent.as_ref()) {
            return true;
        }
        cur = parent.parent().ok().flatten();
    }
    false
}

/// Evaluates a cached `checkcast`/`instanceof` check synchronously against a non-null `href`.
/// Returns `None` when the check requires asynchronous reference-array element resolution.
#[inline]
#[must_use]
pub(crate) fn matches_type_check_sync(
    gc: &GarbageCollector,
    check: &CachedTypeCheck,
    href: HeapRef,
) -> Option<bool> {
    match check {
        CachedTypeCheck::AnyObject => Some(true),
        CachedTypeCheck::PrimitiveArray(tid) => Some(header_type_id(href) == *tid),
        CachedTypeCheck::ExactClass {
            type_id,
            is_final_non_array,
            target,
        } => {
            if header_type_id(href) == *type_id {
                Some(true)
            } else if *is_final_non_array {
                Some(false)
            } else if let Some(target_cls) = target {
                header_class_ref(gc, href).map(|src| is_non_array_assignable_sync(target_cls, src))
            } else {
                None
            }
        }
        CachedTypeCheck::Hierarchy(target_cls) => {
            header_class_ref(gc, href).map(|src| is_non_array_assignable_sync(target_cls, src))
        }
    }
}

/// Reads an instance field directly at `byte_offset` into a `Copy` [`FrameValue`].
#[inline]
#[must_use]
pub(crate) fn read_field(
    gc: &GarbageCollector,
    href: HeapRef,
    byte_offset: u32,
    kind: FlatFieldKind,
    volatile: bool,
    is_referent: bool,
) -> FrameValue {
    // SAFETY: `href` is a live instance validated against the field's declaring class.
    let raw = unsafe { flat_read_field_raw(gc, href.0, byte_offset, kind, volatile, is_referent) };
    match raw {
        RawFieldValue::Int(v) => FrameValue::Int(v),
        RawFieldValue::Long(v) => FrameValue::Long(v),
        RawFieldValue::Float(v) => FrameValue::Float(v),
        RawFieldValue::Double(v) => FrameValue::Double(v),
        RawFieldValue::Object(r) => FrameValue::Object(r),
    }
}

/// Reads an instance field by name synchronously from a live non-null flat [`HeapRef`].
#[inline]
#[must_use]
pub(crate) fn read_named_field_sync(
    gc: &GarbageCollector,
    href: HeapRef,
    field_name: &str,
) -> Option<FrameValue> {
    if href.is_null() {
        return None;
    }
    let cls = header_class_ref(gc, href)?;
    let layout = cls.instance_layout().ok()?;
    let (idx, field) = layout
        .fields
        .iter()
        .enumerate()
        .rev()
        .find(|(_, f)| f.name() == field_name)?;
    let byte_offset = *layout.slot_offsets.get(idx)?;
    let kind = FlatFieldKind::from_field_type(field.field_type());
    let volatile = field
        .access_flags()
        .contains(ristretto_classfile::FieldAccessFlags::VOLATILE);
    let is_referent = field.name() == "referent"
        && cls
            .java_reference_field_slot(ristretto_classloader::JavaReferenceField::Referent)
            .ok()
            == Some(idx);
    Some(read_field(
        gc,
        href,
        byte_offset,
        kind,
        volatile,
        is_referent,
    ))
}

/// Reads an instance field by storage slot index synchronously from a live non-null [`HeapRef`].
#[inline]
#[must_use]
pub(crate) fn read_slot_field_sync(
    gc: &GarbageCollector,
    href: HeapRef,
    slot: usize,
) -> Option<FrameValue> {
    if href.is_null() {
        return None;
    }
    let cls = header_class_ref(gc, href)?;
    let layout = cls.instance_layout().ok()?;
    let field = layout.fields.get(slot)?;
    let byte_offset = *layout.slot_offsets.get(slot)?;
    let kind = FlatFieldKind::from_field_type(field.field_type());
    let volatile = field
        .access_flags()
        .contains(ristretto_classfile::FieldAccessFlags::VOLATILE);
    let is_referent = field.name() == "referent"
        && cls
            .java_reference_field_slot(ristretto_classloader::JavaReferenceField::Referent)
            .ok()
            == Some(slot);
    Some(read_field(
        gc,
        href,
        byte_offset,
        kind,
        volatile,
        is_referent,
    ))
}

/// Copies a compact ASCII Latin-1 `java/lang/String` directly into a caller-provided stack buffer
/// with zero heap allocation. Returns `None` for non-ASCII, UTF-16, Java 8 `char[]`, or oversized
/// strings so callers can fall back to the general path.
#[inline]
pub(crate) fn read_ascii_string_to_buf<'a>(
    gc: &GarbageCollector,
    str_href: HeapRef,
    buf: &'a mut [u8],
) -> Option<&'a str> {
    if str_href.is_null() {
        return None;
    }
    let cls = header_class_ref(gc, str_href)?;
    if cls.name() != "java/lang/String" {
        return None;
    }
    let FrameValue::Int(coder) = read_named_field_sync(gc, str_href, "coder")? else {
        return None;
    };
    if coder != 0 {
        return None;
    }
    let FrameValue::Object(val_href) = read_named_field_sync(gc, str_href, "value")? else {
        return None;
    };
    if val_href.is_null() || header_type_id(val_href) != ristretto_gc::TYPE_ID_BYTE_ARRAY {
        return None;
    }
    let len = array_length(gc, val_href)?;
    if len > buf.len() {
        return None;
    }
    for (i, dst) in buf.iter_mut().take(len).enumerate() {
        let idx = i32::try_from(i).ok()?;
        let FastArrayAccess::Ok(b) = read_byte_elem(val_href, idx) else {
            return None;
        };
        let byte = b.to_ne_bytes()[0];
        if byte >= 0x80 {
            return None;
        }
        *dst = byte;
    }
    std::str::from_utf8(buf.get(..len)?).ok()
}

/// Writes an instance field directly at `byte_offset` from a `Copy` [`FrameValue`].
#[inline]
pub(crate) fn write_field(
    gc: &GarbageCollector,
    href: HeapRef,
    byte_offset: u32,
    kind: FlatFieldKind,
    value: FrameValue,
    volatile: bool,
    is_referent: bool,
) -> Result<()> {
    let raw = match value {
        FrameValue::Int(v) => RawFieldValue::Int(v),
        FrameValue::Long(v) => RawFieldValue::Long(v),
        FrameValue::Float(v) => RawFieldValue::Float(v),
        FrameValue::Double(v) => RawFieldValue::Double(v),
        FrameValue::Object(r) => RawFieldValue::Object(r),
        FrameValue::Unused => {
            return Err(crate::Error::InternalError(
                "Cannot write Unused value to instance field".to_owned(),
            ));
        }
    };
    // SAFETY: `href` is a live instance validated against the field's declaring class.
    Ok(unsafe { flat_write_field_raw(gc, href.0, byte_offset, kind, raw, volatile, is_referent) }?)
}

/// Returns the length of any flat array `HeapRef`, or `None` for non-array instances.
#[inline]
#[must_use]
pub(crate) fn array_length(gc: &GarbageCollector, href: HeapRef) -> Option<usize> {
    // SAFETY: `href` is a live non-null flat object in `gc`.
    unsafe { flat_array_length_raw(gc, href) }
}

/// Lock-free `baload` on a live flat `HeapRef`.
#[inline]
#[must_use]
pub(crate) fn read_byte_elem(href: HeapRef, index: i32) -> FastArrayAccess<i8> {
    // SAFETY: `href` is a live non-null flat object.
    unsafe { flat_read_byte_elem_raw(href, index) }
}

/// Lock-free `bastore` on a live flat `HeapRef`.
#[inline]
#[must_use]
pub(crate) fn write_byte_elem(href: HeapRef, index: i32, value: i32) -> FastArrayAccess<()> {
    // SAFETY: `href` is a live non-null flat object.
    unsafe { flat_write_byte_elem_raw(href, index, value) }
}

/// Lock-free typed primitive array load (`caload`, `saload`, `iaload`, `laload`, `faload`, `daload`).
#[inline]
#[must_use]
pub(crate) fn read_prim_elem<T: AtomicPrimitiveElement>(
    href: HeapRef,
    expected_type_id: u32,
    index: i32,
) -> FastArrayAccess<T> {
    // SAFETY: `href` is a live non-null flat object.
    unsafe { flat_read_prim_elem_raw(href, expected_type_id, index) }
}

/// Lock-free typed primitive array store (`castore`, `sastore`, `iastore`, `lastore`, `fastore`, `dastore`).
#[inline]
#[must_use]
pub(crate) fn write_prim_elem<T: AtomicPrimitiveElement>(
    href: HeapRef,
    expected_type_id: u32,
    index: i32,
    value: T,
) -> FastArrayAccess<()> {
    // SAFETY: `href` is a live non-null flat object.
    unsafe { flat_write_prim_elem_raw(href, expected_type_id, index, value) }
}

/// Lock-free `aaload` on a live flat reference array `HeapRef`.
#[inline]
#[must_use]
pub(crate) fn read_ref_elem(
    gc: &GarbageCollector,
    href: HeapRef,
    index: i32,
) -> FastArrayAccess<HeapRef> {
    // SAFETY: `href` is a live non-null flat object in `gc`.
    unsafe { flat_read_ref_elem_checked(gc, href, index) }
}

/// Lock-free fast-path `aastore` on live flat `HeapRef`s.
#[inline]
#[must_use]
pub(crate) fn try_write_ref_elem(
    gc: &GarbageCollector,
    arr: HeapRef,
    index: i32,
    val: HeapRef,
) -> FastRefStore {
    // SAFETY: `arr` is non-null and live in `gc`; `val` is null or live in `gc`.
    unsafe { flat_try_write_ref_elem_fast(gc, arr, index, val) }
}

/// Runs a zero-refcount borrowed-reference fast intrinsic directly from Register-VM [`FrameValue`]
/// slots (which remain rooted for the lifetime of the thread's `JavaStack` borrow).
#[inline]
pub(crate) fn try_call_fast_intrinsic_raw(
    gc: &Arc<GarbageCollector>,
    thread: &Arc<crate::Thread>,
    try_fast: ristretto_types::FastIntrinsicMethod<crate::Thread>,
    args: &[FrameValue],
) -> Result<Option<FrameValue>> {
    use ristretto_classloader::{BorrowedObject, BorrowedReturn, BorrowedValue};

    if args.len() > 8 {
        return Ok(None);
    }
    let mut buf = [BorrowedValue::Int(0); 8];
    for (slot, &fv) in buf.iter_mut().zip(args.iter()) {
        *slot = match fv {
            FrameValue::Int(v) => BorrowedValue::Int(v),
            FrameValue::Long(v) => BorrowedValue::Long(v),
            FrameValue::Float(v) => BorrowedValue::Float(v),
            FrameValue::Double(v) => BorrowedValue::Double(v),
            FrameValue::Object(href) => {
                // SAFETY: `href` is a live managed reference stored in the thread's active
                // `RegWindow` / `JavaStack` and stays rooted across the synchronous `try_fast` call.
                let obj = unsafe { BorrowedObject::from_heap_ref(gc, href) };
                BorrowedValue::Object(obj)
            }
            FrameValue::Unused => BorrowedValue::Int(0),
        };
    }
    let slice = buf.get(..args.len()).unwrap_or(&[]);
    let Some(ret) = try_fast(thread, slice)? else {
        return Ok(None);
    };
    let fv = match ret {
        BorrowedReturn::Void => FrameValue::Unused,
        BorrowedReturn::Int(v) => FrameValue::Int(v),
        BorrowedReturn::Long(v) => FrameValue::Long(v),
        BorrowedReturn::Float(v) => FrameValue::Float(v),
        BorrowedReturn::Double(v) => FrameValue::Double(v),
        BorrowedReturn::Null => FrameValue::Object(HeapRef::NULL),
        BorrowedReturn::PinnedHeader(ptr) => FrameValue::Object(HeapRef(ptr)),
        BorrowedReturn::Object(obj) => FrameValue::Object(obj.heap_ref()),
    };
    Ok(Some(fv))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::{ClassFile, ConstantPool};

    fn dummy_class(name: &str) -> Result<Arc<Class>> {
        let mut constant_pool = ConstantPool::default();
        let this_class = constant_pool.add_class(name)?;
        let class_file = ClassFile {
            constant_pool,
            this_class,
            ..Default::default()
        };
        Ok(Class::from(None, class_file)?)
    }

    #[test]
    fn alloc_ref_entry_references_unloaded_all_variants() -> Result<()> {
        let cls = dummy_class("TestAllocUnload")?;
        let arr_cls = dummy_class("[LTestAllocUnload;")?;
        let empty_ptrs = AHashSet::new();
        let empty_tids = AHashSet::new();

        let entry_inst = AllocRefEntry::default();
        assert!(!entry_inst.references_unloaded(&empty_ptrs, &empty_tids));
        let _ = entry_inst.instance.set((101, 24, 0, Arc::clone(&cls)));
        assert!(!entry_inst.references_unloaded(&empty_ptrs, &empty_tids));
        let mut tids = AHashSet::new();
        tids.insert(101);
        assert!(entry_inst.references_unloaded(&empty_ptrs, &tids));
        let mut ptrs = AHashSet::new();
        ptrs.insert(Arc::as_ptr(&cls) as usize);
        assert!(entry_inst.references_unloaded(&ptrs, &empty_tids));

        let entry_arr = AllocRefEntry::default();
        let _ = entry_arr.ref_array.set((202, Arc::clone(&arr_cls)));
        assert!(!entry_arr.references_unloaded(&empty_ptrs, &empty_tids));
        tids.insert(202);
        assert!(entry_arr.references_unloaded(&empty_ptrs, &tids));
        ptrs.insert(Arc::as_ptr(&arr_cls) as usize);
        assert!(entry_arr.references_unloaded(&ptrs, &empty_tids));

        let entry_tc = AllocRefEntry::default();
        let _ = entry_tc.type_check.set(CachedTypeCheck::ExactClass {
            type_id: 303,
            is_final_non_array: true,
            target: None,
        });
        assert!(!entry_tc.references_unloaded(&empty_ptrs, &empty_tids));
        tids.insert(303);
        assert!(entry_tc.references_unloaded(&empty_ptrs, &tids));

        // write_field rejects FrameValue::Unused cleanly without touching the header.
        let gc = GarbageCollector::new();
        assert!(
            write_field(
                &gc,
                HeapRef::NULL,
                0,
                FlatFieldKind::Int,
                FrameValue::Unused,
                false,
                false,
            )
            .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn read_named_slot_and_ascii_string_to_buf_paths() -> Result<()> {
        use crate::JavaObject;
        use ristretto_classloader::Value;

        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();

        // Null HeapRef returns None for all sync helpers.
        assert!(read_named_field_sync(gc, HeapRef::NULL, "value").is_none());
        assert!(read_slot_field_sync(gc, HeapRef::NULL, 0).is_none());
        let mut buf = [0u8; 8];
        assert!(read_ascii_string_to_buf(gc, HeapRef::NULL, &mut buf).is_none());

        // Non-String object fails read_ascii_string_to_buf and missing field/slot returns None.
        let int_obj = thread
            .object("java/lang/Integer", "I", &[Value::Int(42)])
            .await?;
        let Value::Object(Some(int_gc)) = &int_obj else {
            panic!("expected Integer object");
        };
        assert!(matches!(
            read_named_field_sync(gc, int_gc.heap_ref(), "value"),
            Some(FrameValue::Int(42))
        ));
        assert!(read_named_field_sync(gc, int_gc.heap_ref(), "noSuchField").is_none());
        assert!(matches!(
            read_slot_field_sync(gc, int_gc.heap_ref(), 0),
            Some(FrameValue::Int(42))
        ));
        assert!(read_slot_field_sync(gc, int_gc.heap_ref(), 999).is_none());
        assert!(read_ascii_string_to_buf(gc, int_gc.heap_ref(), &mut buf).is_none());

        // ASCII String succeeds, small buffer returns None, non-ASCII / UTF-16 returns None.
        let ascii_s = "hello".to_object(&thread).await?;
        let Value::Object(Some(ascii_gc)) = &ascii_s else {
            panic!("expected String object");
        };
        assert_eq!(
            read_ascii_string_to_buf(gc, ascii_gc.heap_ref(), &mut buf),
            Some("hello")
        );
        let mut tiny = [0u8; 2];
        assert!(read_ascii_string_to_buf(gc, ascii_gc.heap_ref(), &mut tiny).is_none());

        let latin1_high = "\u{00E9}".to_object(&thread).await?;
        let Value::Object(Some(latin1_gc)) = &latin1_high else {
            panic!("expected Latin-1 String");
        };
        assert!(read_ascii_string_to_buf(gc, latin1_gc.heap_ref(), &mut buf).is_none());

        let utf16_s = "\u{1F600}".to_object(&thread).await?;
        let Value::Object(Some(utf16_gc)) = &utf16_s else {
            panic!("expected UTF-16 String");
        };
        assert!(read_ascii_string_to_buf(gc, utf16_gc.heap_ref(), &mut buf).is_none());

        Ok(())
    }
}
