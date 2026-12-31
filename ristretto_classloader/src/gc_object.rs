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

pub use array_ops::{
    atomic_copy_prim_bytes_relaxed, flat_arraycopy_prim_raw, flat_arraycopy_ref_raw,
};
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
};
use std::fmt::{self, Debug, Display};
use std::mem::ManuallyDrop;
use std::sync::{Arc, Weak};
use wrappers::write_ref_elem_with_foreign;

mod sealed {
    pub trait Sealed {}
    impl Sealed for u8 {}
    impl Sealed for i8 {}
    impl Sealed for u16 {}
}

/// Sealed marker for primitive backing array elements of `java.lang.String` (`byte[]` / `char[]`).
///
/// Restricts [`GcObject::try_new_string_tlab`] to initialized byte/UTF-16 element types with no
/// padding bytes and statically binds each element type to its GC primitive array `type_id`.
pub trait StringArrayElement: Copy + sealed::Sealed {
    /// GC primitive array `type_id` corresponding to this element type.
    const ARRAY_TYPE_ID: u32;
}

impl StringArrayElement for u8 {
    const ARRAY_TYPE_ID: u32 = TYPE_ID_BYTE_ARRAY;
}

impl StringArrayElement for i8 {
    const ARRAY_TYPE_ID: u32 = TYPE_ID_BYTE_ARRAY;
}

impl StringArrayElement for u16 {
    const ARRAY_TYPE_ID: u32 = TYPE_ID_CHAR_ARRAY;
}

/// Validated, collector-bound layout token for allocating flat Java class instances.
///
/// All fields are private and constructed exclusively from `(&Arc<GarbageCollector>, &Arc<Class>)`
/// for linked, non-unloadable classes (`class.is_linked() && !class.is_unloadable()`), whose
/// layout is frozen and whose `type_id` is never unregistered or recycled for the lifetime of `gc`.
/// Holds a `Weak<GarbageCollector>` to make collector identity checks ABA-proof.
#[derive(Clone, Debug)]
pub struct InstanceLayoutToken {
    collector: Weak<GarbageCollector>,
    class: Arc<Class>,
    type_id: u32,
    size: usize,
    extra_flags: u64,
}

impl InstanceLayoutToken {
    /// Validates and builds a reusable allocation token for flat instances of `class` in `gc`.
    ///
    /// # Errors
    /// Returns an error if `class` is a primitive, array, unloadable, or unlinked class, its
    /// layout cannot be inspected, or GC type registration fails.
    pub fn for_class(gc: &Arc<GarbageCollector>, class: &Arc<Class>) -> Result<Self> {
        if class.is_primitive() || class.is_array() {
            return Err(InvalidValueType(format!(
                "Expected instance class, got {}",
                class.name()
            )));
        }
        if class.is_unloadable() {
            return Err(InvalidValueType(format!(
                "InstanceLayoutToken requires a non-unloadable class, got {}",
                class.name()
            )));
        }
        if !class.is_linked() {
            return Err(InvalidValueType(format!(
                "InstanceLayoutToken requires a linked class, got {}",
                class.name()
            )));
        }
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
        Ok(Self {
            collector: Arc::downgrade(gc),
            class: Arc::clone(class),
            type_id,
            size,
            extra_flags,
        })
    }

    #[inline]
    fn matches_collector(&self, gc: &Arc<GarbageCollector>) -> bool {
        std::ptr::eq(self.collector.as_ptr(), Arc::as_ptr(gc))
    }
}

/// Validated, collector-bound layout token for allocating flat Java reference arrays.
///
/// Requires a non-unloadable reference array class (`!class.is_unloadable()`) whose `type_id` is
/// never unregistered or recycled for the lifetime of `gc`.
#[derive(Clone, Debug)]
pub struct RefArrayLayoutToken {
    collector: Weak<GarbageCollector>,
    _class: Arc<Class>,
    type_id: u32,
}

impl RefArrayLayoutToken {
    /// Validates and builds a reusable allocation token for flat reference arrays of `class` in `gc`.
    ///
    /// # Errors
    /// Returns an error if `class` is not a non-unloadable reference array class or GC type
    /// registration fails.
    pub fn for_class(gc: &Arc<GarbageCollector>, class: &Arc<Class>) -> Result<Self> {
        if class.is_primitive() || !class.is_array() {
            return Err(InvalidValueType(format!(
                "Expected reference array class, got {}",
                class.name()
            )));
        }
        if class.is_unloadable() {
            return Err(InvalidValueType(format!(
                "RefArrayLayoutToken requires a non-unloadable class, got {}",
                class.name()
            )));
        }
        let type_id = class.gc_type_id(gc)?;
        if type_id <= TYPE_ID_DOUBLE_ARRAY
            || !gc
                .types()
                .get(type_id)
                .is_some_and(|desc| desc.kind == FlatObjectKind::ReferenceArray)
        {
            return Err(InvalidValueType(format!(
                "Class {} is not a flat reference array",
                class.name()
            )));
        }
        Ok(Self {
            collector: Arc::downgrade(gc),
            _class: Arc::clone(class),
            type_id,
        })
    }

    #[inline]
    fn matches_collector(&self, gc: &Arc<GarbageCollector>) -> bool {
        std::ptr::eq(self.collector.as_ptr(), Arc::as_ptr(gc))
    }
}

/// Validated, collector- and class-bound token for writing a specific instance field directly at
/// its pre-resolved flat byte offset.
///
/// Requires a linked, non-unloadable instance class (`class.is_linked() && !class.is_unloadable()`)
/// whose layout is frozen and whose `type_id` is never unregistered or recycled for the lifetime of
/// `gc`.
#[derive(Clone, Debug)]
pub struct FieldLayoutToken {
    collector: Weak<GarbageCollector>,
    _owner_class: Arc<Class>,
    owner_type_id: u32,
    byte_offset: u32,
    kind: crate::FlatFieldKind,
    volatile: bool,
    is_referent: bool,
}

impl FieldLayoutToken {
    /// Resolves the innermost (most-derived) instance field named `field_name` on `class`.
    ///
    /// # Errors
    /// Returns an error if `class` is not a linked, non-unloadable instance class, `field_name` is
    /// not found, or GC type registration fails.
    pub fn for_class(
        gc: &Arc<GarbageCollector>,
        class: &Arc<Class>,
        field_name: &str,
    ) -> Result<Self> {
        if class.is_primitive() || class.is_array() {
            return Err(InvalidValueType(format!(
                "Expected instance class for field {field_name}, got {}",
                class.name()
            )));
        }
        if class.is_unloadable() {
            return Err(InvalidValueType(format!(
                "FieldLayoutToken requires a non-unloadable class, got {}",
                class.name()
            )));
        }
        if !class.is_linked() {
            return Err(InvalidValueType(format!(
                "FieldLayoutToken requires a linked class, got {}",
                class.name()
            )));
        }
        let layout = class.instance_layout()?;
        let (slot, field) = layout
            .fields
            .iter()
            .enumerate()
            .rev()
            .find(|(_, f)| f.name() == field_name)
            .ok_or_else(|| crate::Error::FieldNotFound {
                class_name: class.name().to_owned(),
                field_name: field_name.to_owned(),
            })?;
        let byte_offset =
            *layout
                .slot_offsets
                .get(slot)
                .ok_or_else(|| crate::Error::FieldNotFound {
                    class_name: class.name().to_owned(),
                    field_name: field_name.to_owned(),
                })?;
        let kind = *layout
            .slot_kinds
            .get(slot)
            .ok_or_else(|| crate::Error::FieldNotFound {
                class_name: class.name().to_owned(),
                field_name: field_name.to_owned(),
            })?;
        let volatile = field
            .access_flags()
            .contains(ristretto_classfile::FieldAccessFlags::VOLATILE);
        let is_referent =
            layout.reference_kind.is_some() && layout.referent_byte_offset == Some(byte_offset);
        drop(layout);
        let owner_type_id = class.gc_type_id(gc)?;
        Ok(Self {
            collector: Arc::downgrade(gc),
            _owner_class: Arc::clone(class),
            owner_type_id,
            byte_offset,
            kind,
            volatile,
            is_referent,
        })
    }

    /// Resolves every instance field slot named `field_name` on `class` (including shadowed fields
    /// declared on superclasses). Returns an empty `Vec` for primitive, array, unloadable, or
    /// unlinked classes.
    #[must_use]
    pub fn all_for_class(
        gc: &Arc<GarbageCollector>,
        class: &Arc<Class>,
        field_name: &str,
    ) -> Vec<Self> {
        if class.is_primitive() || class.is_array() || class.is_unloadable() || !class.is_linked() {
            return Vec::new();
        }
        let Ok(owner_type_id) = class.gc_type_id(gc) else {
            return Vec::new();
        };
        let Ok(layout) = class.instance_layout() else {
            return Vec::new();
        };
        let collector = Arc::downgrade(gc);
        layout
            .fields
            .iter()
            .enumerate()
            .filter(|(_, f)| f.name() == field_name)
            .filter_map(|(slot, field)| {
                let byte_offset = *layout.slot_offsets.get(slot)?;
                let kind = *layout.slot_kinds.get(slot)?;
                let volatile = field
                    .access_flags()
                    .contains(ristretto_classfile::FieldAccessFlags::VOLATILE);
                let is_referent = layout.reference_kind.is_some()
                    && layout.referent_byte_offset == Some(byte_offset);
                Some(Self {
                    collector: collector.clone(),
                    _owner_class: Arc::clone(class),
                    owner_type_id,
                    byte_offset,
                    kind,
                    volatile,
                    is_referent,
                })
            })
            .collect()
    }

    #[inline]
    fn matches_collector(&self, gc: &Arc<GarbageCollector>) -> bool {
        std::ptr::eq(self.collector.as_ptr(), Arc::as_ptr(gc))
    }
}

/// Pre-resolved, collector-validated flat Immix layout metadata for zero-overhead
/// `java.lang.String` field access and TLAB string construction across Java 8 (`char[]`) and
/// Java 11+ (Compact Strings `byte[]`).
#[derive(Clone, Debug)]
pub struct StringLayoutSpec {
    instance: InstanceLayoutToken,
    value_field: FieldLayoutToken,
    coder_field: Option<FieldLayoutToken>,
    compact: bool,
}

impl StringLayoutSpec {
    /// Validates and builds a reusable `java.lang.String` flat layout specification for `class`
    /// in `gc`.
    #[must_use]
    pub fn for_class(
        gc: &Arc<GarbageCollector>,
        class: &Arc<Class>,
        compact: bool,
        require_hash_is_zero: bool,
    ) -> Option<Self> {
        let instance = InstanceLayoutToken::for_class(gc, class).ok()?;
        if instance.extra_flags != 0 {
            return None;
        }
        let value_field = FieldLayoutToken::for_class(gc, class, "value").ok()?;
        if value_field.kind != crate::FlatFieldKind::Reference {
            return None;
        }
        let hash_field = FieldLayoutToken::for_class(gc, class, "hash").ok()?;
        if hash_field.kind != crate::FlatFieldKind::Int {
            return None;
        }
        let coder_field = if compact {
            let coder = FieldLayoutToken::for_class(gc, class, "coder").ok()?;
            if !matches!(
                coder.kind,
                crate::FlatFieldKind::Byte | crate::FlatFieldKind::Int
            ) {
                return None;
            }
            if require_hash_is_zero && FieldLayoutToken::for_class(gc, class, "hashIsZero").is_err()
            {
                return None;
            }
            Some(coder)
        } else {
            None
        };
        Some(Self {
            instance,
            value_field,
            coder_field,
            compact,
        })
    }

    /// Returns the validated `java.lang.String` instance allocation token.
    #[inline]
    #[must_use]
    pub const fn instance_layout(&self) -> &InstanceLayoutToken {
        &self.instance
    }

    /// Returns the validated `java.lang.String.value` field token.
    #[inline]
    #[must_use]
    pub const fn value_field(&self) -> &FieldLayoutToken {
        &self.value_field
    }

    /// Returns the validated `java.lang.String.coder` field token (Java 9+ Compact Strings only).
    #[inline]
    #[must_use]
    pub const fn coder_field(&self) -> Option<&FieldLayoutToken> {
        self.coder_field.as_ref()
    }

    /// Returns `true` if this layout matches `class` and `gc`.
    #[inline]
    #[must_use]
    pub fn matches(&self, gc: &Arc<GarbageCollector>, class: &Arc<Class>) -> bool {
        self.instance.matches_collector(gc) && Arc::ptr_eq(&self.instance.class, class)
    }
}

/// Pre-resolved, collector-validated flat Immix layout metadata for constructing a
/// `java.util.HashMap` (and optional wrapping `java.util.HashSet`) inside a single zero-temp-root
/// TLAB burst.
#[derive(Clone, Debug)]
pub struct TlabHashMapSpec {
    collector: Weak<GarbageCollector>,
    _map_class: Arc<Class>,
    _node_class: Arc<Class>,
    _node_array_class: Arc<Class>,
    map_type_id: u32,
    map_size: usize,
    load_factor_offset: u32,
    table_offset: u32,
    size_offset: u32,
    threshold_offset: u32,
    node_type_id: u32,
    node_size: usize,
    node_array_type_id: u32,
    node_hash_offset: u32,
    node_key_offset: u32,
    node_value_offset: u32,
    node_next_offset: u32,
}

impl TlabHashMapSpec {
    /// Validates and constructs a reusable TLAB `HashMap` layout token from the concrete
    /// `java.util.HashMap`, `java.util.HashMap$Node`, and `[Ljava/util/HashMap$Node;` classes.
    ///
    /// # Errors
    /// Returns an error if any class or expected field has an unexpected kind or cannot be
    /// registered with `gc`.
    pub fn for_classes(
        gc: &Arc<GarbageCollector>,
        map_class: &Arc<Class>,
        node_class: &Arc<Class>,
        node_array_class: &Arc<Class>,
    ) -> Result<Self> {
        let map_inst = InstanceLayoutToken::for_class(gc, map_class)?;
        let node_inst = InstanceLayoutToken::for_class(gc, node_class)?;
        let node_arr = RefArrayLayoutToken::for_class(gc, node_array_class)?;
        if node_array_class.array_dimensions() != 1
            || !node_array_class
                .array_base_class()
                .is_some_and(|base| Arc::ptr_eq(base, node_class))
        {
            return Err(InvalidValueType(format!(
                "TlabHashMapSpec requires a 1D array of {}, got {}",
                node_class.name(),
                node_array_class.name()
            )));
        }
        if map_inst.extra_flags != 0 || node_inst.extra_flags != 0 {
            return Err(InvalidValueType(
                "TlabHashMapSpec requires non-Reference HashMap and Node classes".to_owned(),
            ));
        }
        let require_field = |cls: &Arc<Class>, name: &str, expected: crate::FlatFieldKind| {
            let tok = FieldLayoutToken::for_class(gc, cls, name)?;
            if tok.kind != expected || tok.is_referent {
                return Err(InvalidValueType(format!(
                    "Unexpected field kind for {}.{name}",
                    cls.name()
                )));
            }
            Ok(tok.byte_offset)
        };
        let load_factor_offset =
            require_field(map_class, "loadFactor", crate::FlatFieldKind::Float)?;
        let table_offset = require_field(map_class, "table", crate::FlatFieldKind::Reference)?;
        let size_offset = require_field(map_class, "size", crate::FlatFieldKind::Int)?;
        let threshold_offset = require_field(map_class, "threshold", crate::FlatFieldKind::Int)?;
        let node_hash_offset = require_field(node_class, "hash", crate::FlatFieldKind::Int)?;
        let node_key_offset = require_field(node_class, "key", crate::FlatFieldKind::Reference)?;
        let node_value_offset =
            require_field(node_class, "value", crate::FlatFieldKind::Reference)?;
        let node_next_offset = require_field(node_class, "next", crate::FlatFieldKind::Reference)?;
        Ok(Self {
            collector: Arc::downgrade(gc),
            _map_class: Arc::clone(map_class),
            _node_class: Arc::clone(node_class),
            _node_array_class: Arc::clone(node_array_class),
            map_type_id: map_inst.type_id,
            map_size: map_inst.size,
            load_factor_offset,
            table_offset,
            size_offset,
            threshold_offset,
            node_type_id: node_inst.type_id,
            node_size: node_inst.size,
            node_array_type_id: node_arr.type_id,
            node_hash_offset,
            node_key_offset,
            node_value_offset,
            node_next_offset,
        })
    }

    #[inline]
    fn matches_collector(&self, gc: &Arc<GarbageCollector>) -> bool {
        std::ptr::eq(self.collector.as_ptr(), Arc::as_ptr(gc))
    }
}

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

    /// Asynchronously allocates a new zero-initialized flat Java class instance using a
    /// pre-validated [`InstanceLayoutToken`], avoiding repeated layout and `TypeTable` lookups in
    /// bulk construction hot paths.
    ///
    /// # Errors
    /// Returns an error if `layout` belongs to a different collector or managed allocation fails.
    #[inline]
    pub async fn try_new_instance_with_layout_async(
        gc: &Arc<GarbageCollector>,
        layout: &InstanceLayoutToken,
    ) -> Result<Self> {
        if !layout.matches_collector(gc) {
            return Err(InvalidValueType(
                "InstanceLayoutToken belongs to a different GarbageCollector".to_owned(),
            ));
        }
        let (header, root_slot) = gc
            .alloc_flat_zeroed_rooted_async(layout.size, layout.type_id, 0, layout.extra_flags)
            .await?;
        #[cfg(target_family = "wasm")]
        gc.step();
        Ok(Self::from_owned_root(gc, header, root_slot))
    }

    /// Allocates a flat `java.lang.String` and its backing primitive array (`byte[]` or `char[]`)
    /// directly in the current thread's TLAB without blocking, triggering GC, or registering a
    /// temporary `GlobalRootSlot` for the backing array.
    ///
    /// Returns `None` if `spec` does not match `gc` or `T`, the payload exceeds Immix limits,
    /// the current thread has no attached TLAB, a GC safepoint is pending, or either allocation
    /// cannot be satisfied from the current TLAB without refilling.
    #[inline]
    pub fn try_new_string_tlab<T: StringArrayElement>(
        gc: &Arc<GarbageCollector>,
        spec: &StringLayoutSpec,
        coder_val: Option<i32>,
        payload: &[T],
    ) -> Option<Self> {
        if !spec.instance.matches_collector(gc)
            || spec.instance.extra_flags != 0
            || spec.instance.size > ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE
        {
            return None;
        }
        let expected_array_type_id = if spec.compact {
            TYPE_ID_BYTE_ARRAY
        } else {
            TYPE_ID_CHAR_ARRAY
        };
        if T::ARRAY_TYPE_ID != expected_array_type_id {
            return None;
        }
        if coder_val.is_some_and(|v| v != 0) && spec.coder_field.is_none() {
            return None;
        }
        let (arr_size, arr_aux) = flat_array_alloc_size(payload.len(), size_of::<T>()).ok()?;
        if arr_size > ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE {
            return None;
        }
        let arr_href = gc.try_alloc_flat_fast_unrooted(arr_size, T::ARRAY_TYPE_ID, arr_aux, 0)?;
        if !payload.is_empty() {
            // SAFETY: `arr_href` is a freshly allocated TLAB primitive array with inline capacity
            // for `payload.len()` elements of `T` (sealed to `u8`/`i8`/`u16`, no padding bytes);
            // this thread is attached and no safepoint can occur before the enclosing `String` is
            // rooted below.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    payload.as_ptr(),
                    ObjectHeader::payload_ptr(arr_href.0).cast::<T>(),
                    payload.len(),
                );
            }
        }
        let str_href =
            gc.try_alloc_flat_fast_unrooted(spec.instance.size, spec.instance.type_id, 0, 0)?;
        // SAFETY: `str_href` is a freshly allocated TLAB `java.lang.String` with validated field
        // offsets from `spec`; `arr_href` is live in the same thread's TLAB and
        // `flat_write_field_raw` uses a `Release` store with write barriers on `value` before
        // `str_href` is rooted.
        unsafe {
            if let (Some(coder_val), Some(coder_field)) = (coder_val, &spec.coder_field)
                && coder_val != 0
            {
                flat_write_field_raw(
                    gc,
                    str_href.0,
                    coder_field.byte_offset,
                    coder_field.kind,
                    RawFieldValue::Int(coder_val),
                    false,
                    false,
                )
                .ok()?;
            }
            flat_write_field_raw(
                gc,
                str_href.0,
                spec.value_field.byte_offset,
                crate::FlatFieldKind::Reference,
                RawFieldValue::Object(arr_href),
                false,
                false,
            )
            .ok()?;
        }
        Some(Self::from_live_header_rooted(gc, str_href.0))
    }

    /// Allocates a zero-initialized flat instance directly in the current thread's TLAB without
    /// blocking or triggering GC. Returns `None` if `class` is not a linked concrete non-reference
    /// class with a registered `TypeTable` ID, exceeds Immix limits, or the current TLAB lacks space.
    #[inline]
    #[must_use]
    pub fn try_new_instance_tlab_for_class(
        gc: &Arc<GarbageCollector>,
        class: &Arc<Class>,
    ) -> Option<Self> {
        if class.is_interface()
            || class
                .class_file()
                .access_flags
                .contains(ristretto_classfile::ClassAccessFlags::ABSTRACT)
            || class.is_array()
            || class.is_primitive()
        {
            return None;
        }
        let layout = class.instance_layout().ok()?;
        if layout.reference_kind.is_some() {
            return None;
        }
        let size = layout.instance_size as usize;
        if size > ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE {
            return None;
        }
        let type_id = class.registered_type_id(gc)?;
        let href = gc.try_alloc_flat_fast_unrooted(size, type_id, 0, 0)?;
        Some(Self::from_live_header_rooted(gc, href.0))
    }

    /// Allocates a zero-initialized flat primitive array directly in the current thread's TLAB
    /// without blocking or triggering GC.
    #[inline]
    #[must_use]
    pub fn try_new_primitive_array_tlab(
        gc: &Arc<GarbageCollector>,
        base_type: &BaseType,
        len: usize,
    ) -> Option<Self> {
        let (type_id, elem_size) = primitive_array_type_info(base_type);
        let (total_size, aux) = flat_array_alloc_size(len, elem_size).ok()?;
        if total_size > ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE {
            return None;
        }
        let href = gc.try_alloc_flat_fast_unrooted(total_size, type_id, aux, 0)?;
        Some(Self::from_live_header_rooted(gc, href.0))
    }

    /// Allocates and populates a flat `int[]` directly in the current thread's TLAB without
    /// blocking or triggering GC.
    #[inline]
    #[must_use]
    pub fn try_new_int_array_from_slice_tlab(
        gc: &Arc<GarbageCollector>,
        values: &[i32],
    ) -> Option<Self> {
        let (total_size, aux) = flat_array_alloc_size(values.len(), size_of::<i32>()).ok()?;
        if total_size > ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE {
            return None;
        }
        let href =
            gc.try_alloc_flat_fast_unrooted(total_size, ristretto_gc::TYPE_ID_INT_ARRAY, aux, 0)?;
        if !values.is_empty() {
            // SAFETY: `href` is a newly allocated, unaliased TLAB `int[]` with capacity
            // `values.len()` and `ObjectHeader::payload_ptr` is 8-byte aligned (`>= align_of::<i32>()`).
            unsafe {
                std::ptr::copy_nonoverlapping(
                    values.as_ptr(),
                    ObjectHeader::payload_ptr(href.0).cast::<i32>(),
                    values.len(),
                );
            }
        }
        Some(Self::from_live_header_rooted(gc, href.0))
    }

    /// Allocates and populates a flat `Object[]` of cached `java.lang.Class` mirrors directly in
    /// the current thread's TLAB. Returns `None` if any class mirror is not yet cached, belongs to
    /// an unloadable loader (caller falls back so SATB/liveness is handled uniformly), `type_id` is
    /// invalid, or TLAB space is unavailable.
    #[inline]
    #[must_use]
    pub fn try_new_class_mirror_array_tlab(
        gc: &Arc<GarbageCollector>,
        object_array_type_id: u32,
        classes: &[&Arc<Class>],
    ) -> Option<Self> {
        if object_array_type_id <= TYPE_ID_DOUBLE_ARRAY {
            return None;
        }
        let (total_size, aux) = flat_array_alloc_size(classes.len(), size_of::<HeapRef>()).ok()?;
        if total_size > ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE {
            return None;
        }
        // Validate every class mirror before allocating so we never leave a half-filled array.
        let mut unloadable_roots: Vec<Self> = Vec::new();
        for cls in classes {
            if cls.is_unloadable() {
                let Value::Object(Some(obj)) = cls.object().ok()?? else {
                    return None;
                };
                if !obj.belongs_to(gc) {
                    return None;
                }
                unloadable_roots.push(obj);
            } else if cls.cached_object_header().is_null() {
                return None;
            }
        }
        let arr_href = gc.try_alloc_flat_fast_unrooted(total_size, object_array_type_id, aux, 0)?;
        let mut unloadable_idx = 0usize;
        for (idx, cls) in classes.iter().enumerate() {
            let hdr = if cls.is_unloadable() {
                let obj = unloadable_roots.get(unloadable_idx)?;
                unloadable_idx += 1;
                obj.heap_ref()
            } else {
                HeapRef(cls.cached_object_header())
            };
            // SAFETY: `arr_href` is a live TLAB reference array of length `classes.len()`; each
            // `hdr` is either permanently rooted by a built-in `Class` or rooted in
            // `unloadable_roots` across this store; no safepoint occurs before rooting below.
            unsafe {
                flat_write_ref_elem(gc, arr_href.0, idx, hdr);
            }
        }
        Some(Self::from_live_header_rooted(gc, arr_href.0))
    }

    /// Allocates and populates a 2-element flat `Object[]` directly in the current thread's TLAB.
    #[inline]
    #[must_use]
    pub fn try_new_ref_array_pair_tlab(
        gc: &Arc<GarbageCollector>,
        object_array_type_id: u32,
        first: &Self,
        second: &Self,
    ) -> Option<Self> {
        if object_array_type_id <= TYPE_ID_DOUBLE_ARRAY
            || !first.belongs_to(gc)
            || !second.belongs_to(gc)
        {
            return None;
        }
        let (total_size, aux) = flat_array_alloc_size(2, size_of::<HeapRef>()).ok()?;
        let arr_href = gc.try_alloc_flat_fast_unrooted(total_size, object_array_type_id, aux, 0)?;
        // SAFETY: `arr_href` is a live 2-element TLAB reference array and `first`/`second` are
        // rooted `GcObject`s belonging to `gc`; no safepoint occurs before rooting below.
        unsafe {
            flat_write_ref_elem(gc, arr_href.0, 0, first.heap_ref());
            flat_write_ref_elem(gc, arr_href.0, 1, second.heap_ref());
        }
        Some(Self::from_live_header_rooted(gc, arr_href.0))
    }

    /// Allocates an all-null flat reference array directly in the current thread's TLAB without
    /// blocking or triggering GC when `class` already has a registered `TypeTable` ID.
    #[inline]
    #[must_use]
    pub fn try_new_null_ref_array_tlab(
        gc: &Arc<GarbageCollector>,
        class: &Arc<Class>,
        len: usize,
    ) -> Option<Self> {
        let type_id = class.registered_type_id(gc)?;
        let (total_size, aux) = flat_array_alloc_size(len, size_of::<HeapRef>()).ok()?;
        if total_size > ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE {
            return None;
        }
        let href = gc.try_alloc_flat_fast_unrooted(total_size, type_id, aux, 0)?;
        Some(Self::from_live_header_rooted(gc, href.0))
    }

    /// Allocates a zero-initialized flat instance directly in the current thread's TLAB without
    /// blocking or triggering GC. Returns `None` if `layout` belongs to a different collector,
    /// requires special reference flags, exceeds Immix TLAB limits, no TLAB is attached, a
    /// safepoint is pending, or the current TLAB lacks space.
    #[inline]
    #[must_use]
    pub fn try_new_instance_tlab(
        gc: &Arc<GarbageCollector>,
        layout: &InstanceLayoutToken,
    ) -> Option<Self> {
        if !layout.matches_collector(gc)
            || layout.extra_flags != 0
            || layout.size > ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE
        {
            return None;
        }
        let href = gc.try_alloc_flat_fast_unrooted(layout.size, layout.type_id, 0, 0)?;
        Some(Self::from_live_header_rooted(gc, href.0))
    }

    /// Allocates and populates a flat reference array directly in the current thread's TLAB
    /// without blocking or triggering GC. Returns `None` if `layout` belongs to a different
    /// collector, any element is not an object reference belonging to `gc`, the array exceeds
    /// Immix limits, or the current TLAB lacks space.
    #[inline]
    #[must_use]
    pub fn try_new_ref_array_tlab(
        gc: &Arc<GarbageCollector>,
        layout: &RefArrayLayoutToken,
        values: &[Value],
    ) -> Option<Self> {
        if !layout.matches_collector(gc) {
            return None;
        }
        for value in values {
            match value {
                Value::Object(Some(elem)) if elem.belongs_to(gc) => {}
                Value::Object(None) => {}
                _ => return None,
            }
        }
        let (arr_size, arr_aux) = flat_array_alloc_size(values.len(), size_of::<HeapRef>()).ok()?;
        if arr_size > ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE {
            return None;
        }
        let arr_href = gc.try_alloc_flat_fast_unrooted(arr_size, layout.type_id, arr_aux, 0)?;
        for (idx, value) in values.iter().enumerate() {
            if let Value::Object(Some(elem)) = value {
                // SAFETY: `arr_href` is a live TLAB reference array of length `values.len()` and
                // `elem` was verified to belong to `gc` and is rooted by `values` across the
                // store; no safepoint can occur before `arr_href` is rooted below.
                unsafe {
                    flat_write_ref_elem(gc, arr_href.0, idx, elem.heap_ref());
                }
            }
        }
        Some(Self::from_live_header_rooted(gc, arr_href.0))
    }

    #[inline]
    fn try_alloc_hash_node_unrooted(
        gc: &GarbageCollector,
        spec: &TlabHashMapSpec,
        spread: i32,
        key_ref: HeapRef,
        val_ref: HeapRef,
        prev_head: HeapRef,
    ) -> Option<HeapRef> {
        let node_href = gc.try_alloc_flat_fast_unrooted(spec.node_size, spec.node_type_id, 0, 0)?;
        // SAFETY: `node_href` is a freshly allocated TLAB `HashMap$Node` on this attached thread;
        // keys/values are rooted by caller and no safepoint occurs before the enclosing map/set is
        // rooted.
        unsafe {
            flat_write_field_raw(
                gc,
                node_href.0,
                spec.node_hash_offset,
                crate::FlatFieldKind::Int,
                RawFieldValue::Int(spread),
                false,
                false,
            )
            .ok()?;
            flat_write_field_raw(
                gc,
                node_href.0,
                spec.node_key_offset,
                crate::FlatFieldKind::Reference,
                RawFieldValue::Object(key_ref),
                false,
                false,
            )
            .ok()?;
            flat_write_field_raw(
                gc,
                node_href.0,
                spec.node_value_offset,
                crate::FlatFieldKind::Reference,
                RawFieldValue::Object(val_ref),
                false,
                false,
            )
            .ok()?;
            if !prev_head.is_null() {
                flat_write_field_raw(
                    gc,
                    node_href.0,
                    spec.node_next_offset,
                    crate::FlatFieldKind::Reference,
                    RawFieldValue::Object(prev_head),
                    false,
                    false,
                )
                .ok()?;
            }
        }
        Some(node_href)
    }

    /// Allocates an unrooted `java.util.HashMap`, its `HashMap$Node[]` table, and all
    /// `HashMap$Node` entries in a single non-blocking TLAB burst. Caller must immediately root
    /// the returned `HeapRef` (or an object referencing it) with no intervening safepoint.
    fn try_alloc_hash_map_unrooted(
        gc: &GarbageCollector,
        spec: &TlabHashMapSpec,
        len: usize,
        entries: impl Iterator<Item = (i32, HeapRef, HeapRef)>,
    ) -> Option<HeapRef> {
        if len == 0 {
            let map_href =
                gc.try_alloc_flat_fast_unrooted(spec.map_size, spec.map_type_id, 0, 0)?;
            // SAFETY: `map_href` is a freshly allocated TLAB `HashMap` with validated field offset.
            unsafe {
                flat_write_field_raw(
                    gc,
                    map_href.0,
                    spec.load_factor_offset,
                    crate::FlatFieldKind::Float,
                    RawFieldValue::Float(0.75),
                    false,
                    false,
                )
                .ok()?;
            }
            return Some(map_href);
        }

        let min_cap = len.saturating_mul(4).div_ceil(3).max(1);
        let capacity = min_cap.checked_next_power_of_two()?.min(1 << 30);
        let (table_size, table_aux) = flat_array_alloc_size(capacity, size_of::<HeapRef>()).ok()?;
        if table_size > ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE {
            return None;
        }
        let size_i32 = i32::try_from(len).ok()?;
        let threshold_i32 = i32::try_from(capacity.saturating_mul(3) / 4).ok()?;
        let mask = capacity - 1;

        let table_href =
            gc.try_alloc_flat_fast_unrooted(table_size, spec.node_array_type_id, table_aux, 0)?;

        for (raw_hash, key_ref, val_ref) in entries {
            let spread = if key_ref.is_null() {
                0
            } else {
                let u = raw_hash.cast_unsigned();
                (u ^ (u >> 16)).cast_signed()
            };
            let bucket_idx = usize::try_from(spread.cast_unsigned()).ok()? & mask;
            // SAFETY: `table_href` is a live TLAB reference array of length `capacity > bucket_idx`.
            let prev_head = unsafe { flat_read_ref_elem(table_href.0, bucket_idx) };
            let node_href =
                Self::try_alloc_hash_node_unrooted(gc, spec, spread, key_ref, val_ref, prev_head)?;
            // SAFETY: `bucket_idx < capacity` and `node_href` is live in this thread's TLAB.
            unsafe {
                flat_write_ref_elem(gc, table_href.0, bucket_idx, node_href);
            }
        }

        let map_href = gc.try_alloc_flat_fast_unrooted(spec.map_size, spec.map_type_id, 0, 0)?;
        // SAFETY: `map_href` is a freshly allocated TLAB `HashMap` with validated field offsets;
        // `table_href` is live in the same thread's TLAB.
        unsafe {
            flat_write_field_raw(
                gc,
                map_href.0,
                spec.load_factor_offset,
                crate::FlatFieldKind::Float,
                RawFieldValue::Float(0.75),
                false,
                false,
            )
            .ok()?;
            flat_write_field_raw(
                gc,
                map_href.0,
                spec.size_offset,
                crate::FlatFieldKind::Int,
                RawFieldValue::Int(size_i32),
                false,
                false,
            )
            .ok()?;
            flat_write_field_raw(
                gc,
                map_href.0,
                spec.threshold_offset,
                crate::FlatFieldKind::Int,
                RawFieldValue::Int(threshold_i32),
                false,
                false,
            )
            .ok()?;
            flat_write_field_raw(
                gc,
                map_href.0,
                spec.table_offset,
                crate::FlatFieldKind::Reference,
                RawFieldValue::Object(table_href),
                false,
                false,
            )
            .ok()?;
        }
        Some(map_href)
    }

    /// Constructs a populated `java.util.HashMap` directly in the current thread's TLAB with only
    /// a single `GlobalRootSlot` for the returned map (zero temporary roots for `HashMap$Node` or
    /// `HashMap$Node[]`). Returns `None` if `spec` or any key/value belongs to a different
    /// collector or TLAB lacks space.
    ///
    /// # Preconditions
    /// Callers must pass distinct keys (duplicate keys are not merged and would inflate `size`),
    /// and each non-null key's `raw_hash` must match its Java `hashCode()` (null keys always use
    /// hash `0` per `java.util.HashMap`).
    #[inline]
    #[must_use]
    pub fn try_new_hash_map_tlab(
        gc: &Arc<GarbageCollector>,
        spec: &TlabHashMapSpec,
        entries: &[(i32, Value, Value)],
    ) -> Option<Self> {
        if !spec.matches_collector(gc)
            || spec.map_size > ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE
            || spec.node_size > ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE
        {
            return None;
        }
        for (_, k, v) in entries {
            match (k, v) {
                (Value::Object(k_opt), Value::Object(v_opt))
                    if k_opt.as_ref().is_none_or(|o| o.belongs_to(gc))
                        && v_opt.as_ref().is_none_or(|o| o.belongs_to(gc)) => {}
                _ => return None,
            }
        }
        let iter = entries.iter().map(|(h, k, v)| {
            let kr = match k {
                Value::Object(Some(o)) => o.heap_ref(),
                _ => HeapRef::NULL,
            };
            let vr = match v {
                Value::Object(Some(o)) => o.heap_ref(),
                _ => HeapRef::NULL,
            };
            (*h, kr, vr)
        });
        let map_href = Self::try_alloc_hash_map_unrooted(gc, spec, entries.len(), iter)?;
        Some(Self::from_live_header_rooted(gc, map_href.0))
    }

    /// Constructs a populated `java.util.HashSet` and its backing `java.util.HashMap` directly in
    /// the current thread's TLAB with only a single `GlobalRootSlot` for the returned set (zero
    /// temporary roots for `HashMap`, `HashMap$Node[]`, or `HashMap$Node` and zero `present`
    /// clones). Returns `None` if any token/value belongs to a different collector or TLAB lacks
    /// space.
    ///
    /// # Preconditions
    /// Callers must pass distinct keys (duplicate keys are not merged and would inflate `size`),
    /// and each non-null key's `raw_hash` must match its Java `hashCode()` (null keys always use
    /// hash `0` per `java.util.HashMap`).
    #[inline]
    #[must_use]
    pub fn try_new_hash_set_tlab(
        gc: &Arc<GarbageCollector>,
        spec: &TlabHashMapSpec,
        set_layout: &InstanceLayoutToken,
        set_map_field: &FieldLayoutToken,
        present: &Value,
        entries: &[(i32, Value)],
    ) -> Option<Self> {
        if !spec.matches_collector(gc)
            || !set_layout.matches_collector(gc)
            || !set_map_field.matches_collector(gc)
            || set_layout.extra_flags != 0
            || set_layout.size > ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE
            || spec.map_size > ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE
            || spec.node_size > ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE
            || set_map_field.owner_type_id != set_layout.type_id
            || set_map_field.kind != crate::FlatFieldKind::Reference
            || set_map_field.is_referent
        {
            return None;
        }
        let Value::Object(present_opt) = present else {
            return None;
        };
        if let Some(p) = present_opt
            && !p.belongs_to(gc)
        {
            return None;
        }
        let present_ref = present_opt.as_ref().map_or(HeapRef::NULL, Self::heap_ref);
        for (_, k) in entries {
            match k {
                Value::Object(k_opt) if k_opt.as_ref().is_none_or(|o| o.belongs_to(gc)) => {}
                _ => return None,
            }
        }
        let iter = entries.iter().map(|(h, k)| {
            let kr = match k {
                Value::Object(Some(o)) => o.heap_ref(),
                _ => HeapRef::NULL,
            };
            (*h, kr, present_ref)
        });
        let map_href = Self::try_alloc_hash_map_unrooted(gc, spec, entries.len(), iter)?;
        let set_href =
            gc.try_alloc_flat_fast_unrooted(set_layout.size, set_layout.type_id, 0, 0)?;
        // SAFETY: `set_href` is a freshly allocated TLAB `HashSet` with validated `map` field
        // token; `map_href` is live in the same thread's TLAB.
        unsafe {
            flat_write_field_raw(
                gc,
                set_href.0,
                set_map_field.byte_offset,
                crate::FlatFieldKind::Reference,
                RawFieldValue::Object(map_href),
                set_map_field.volatile,
                false,
            )
            .ok()?;
        }
        Some(Self::from_live_header_rooted(gc, set_href.0))
    }

    /// Writes a pre-resolved instance field directly using a validated [`FieldLayoutToken`] with
    /// write barriers, avoiding `TypeTable` lookup, `Arc<Class>` cloning, and layout scanning.
    ///
    /// # Errors
    /// Returns an error if `field` does not match this object's collector or exact `type_id`, if
    /// `value` belongs to a different collector, or if `value` does not match `field.kind`.
    #[inline]
    #[expect(
        clippy::needless_pass_by_value,
        reason = "matches FlatObjectView::set_value_at_offset signature"
    )]
    pub fn set_field_at_offset(&self, field: &FieldLayoutToken, value: Value) -> Result<()> {
        if !field.matches_collector(&self.collector) || self.type_id() != field.owner_type_id {
            return Err(InvalidValueType(
                "FieldLayoutToken does not match target object's collector or class".to_owned(),
            ));
        }
        if field.kind == crate::FlatFieldKind::Reference
            && let Value::Object(Some(child)) = &value
            && !child.belongs_to(&self.collector)
        {
            return Err(InvalidValueType(
                "Cannot store object from a different GarbageCollector".to_owned(),
            ));
        }
        let raw = RawFieldValue::from_value(&value)?;
        // SAFETY: `self.header` is a live rooted instance whose exact `type_id` and collector
        // match `field`. Because `FieldLayoutToken` only accepts linked, non-unloadable classes
        // and `Class::set_parent` rejects mutating superclasses after linking or GC type
        // registration, `field.owner_type_id` can never be unregistered or change layout within
        // `self.collector`, guaranteeing `byte_offset`, `kind`, `volatile`, and `is_referent` are
        // valid and aligned for `self.header`.
        unsafe {
            flat_write_field_raw(
                &self.collector,
                self.header,
                field.byte_offset,
                field.kind,
                raw,
                field.volatile,
                field.is_referent,
            )
        }
    }

    /// Writes a reference element into a flat reference array at `index` with write barriers and
    /// foreign-collector safety, avoiding `Arc<Class>` cloning.
    ///
    /// # Errors
    /// Returns an error if `self` is not a reference array, `index` is out of bounds, or `value`
    /// is not an object reference.
    #[inline]
    pub fn set_ref_element_at(&self, index: usize, value: Value) -> Result<()> {
        if !self.is_reference_array() {
            return Err(InvalidValueType("Expected reference array".to_owned()));
        }
        let Value::Object(opt) = value else {
            return Err(InvalidValueType("Expected object reference".to_owned()));
        };
        // SAFETY: `self.header` was verified to be a live rooted flat reference array whose `aux`
        // holds its element length.
        let len = unsafe { (*self.header).aux as usize };
        if index >= len {
            return Err(crate::Error::InternalError(format!(
                "Reference array index {index} out of bounds (len {len})"
            )));
        }
        // SAFETY: `self` is a live flat reference array and `index < len`; `opt` keeps any
        // stored reference rooted across the store and `write_ref_elem_with_foreign` safely
        // handles both same-collector and cross-collector references.
        unsafe {
            write_ref_elem_with_foreign(&self.collector, self.header, index, opt.as_ref());
        }
        Ok(())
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

    /// Asynchronously allocates a new all-null flat reference array using a pre-validated
    /// [`RefArrayLayoutToken`], avoiding repeated `Class::gc_type_id` lookups in bulk construction
    /// paths.
    ///
    /// # Errors
    /// Returns an error if `layout` belongs to a different collector, size overflows, or managed
    /// allocation fails.
    pub async fn try_new_reference_array_with_layout_async(
        gc: &Arc<GarbageCollector>,
        layout: &RefArrayLayoutToken,
        len: usize,
    ) -> Result<Self> {
        if !layout.matches_collector(gc) {
            return Err(InvalidValueType(
                "RefArrayLayoutToken belongs to a different GarbageCollector".to_owned(),
            ));
        }
        let (total_size, aux) = flat_array_alloc_size(len, size_of::<HeapRef>())?;
        let (header, root_slot) = gc
            .alloc_flat_zeroed_rooted_async(total_size, layout.type_id, aux, 0)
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

    /// Publishes the represented class's `TypeTable` ID into `ObjectHeader::aux` on a
    /// `java.lang.Class` mirror instance for lock-free O(1) mirror -> `&Class` resolution.
    #[inline]
    pub fn set_mirror_target_type_id(&self, target_type_id: u32) {
        // SAFETY: `self` is a live rooted `java.lang.Class` mirror (`FlatObjectKind::Instance`).
        unsafe {
            ObjectHeader::set_mirror_target_type_id(self.header, target_type_id);
        }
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

    /// Returns `true` if this flat heap object is a primitive array (`[Z`, `[B`, `[C`, `[S`,
    /// `[I`, `[J`, `[F`, `[D`).
    #[inline]
    #[must_use]
    pub fn is_primitive_array(&self) -> bool {
        (TYPE_ID_BOOLEAN_ARRAY..=TYPE_ID_DOUBLE_ARRAY).contains(&self.type_id())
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
        BorrowedObject::from_gc_object(self).as_reference()
    }

    /// Lock-free mutable view classifying this flat object as a [`FlatReferenceMut`].
    ///
    /// # Errors
    /// Returns an error if the type ID is unregistered.
    #[inline]
    pub fn as_reference_mut(&self) -> Result<FlatReferenceMut<'_>> {
        BorrowedObject::from_gc_object(self).as_reference_mut()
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

/// Stamps a `java.lang.Class` mirror's inline `ObjectHeader::aux` back-pointer with the GC
/// `type_id` of the class it represents (`id >= FIRST_DYNAMIC_TYPE_ID`).
#[inline]
pub(crate) fn stamp_class_mirror_target_type_id(
    collector: &GarbageCollector,
    mirror: *mut ObjectHeader,
    type_id: u32,
) {
    if mirror.is_null() || type_id < ristretto_gc::FIRST_DYNAMIC_TYPE_ID {
        return;
    }
    // SAFETY: `mirror` is a live `java.lang.Class` mirror (`FlatObjectKind::Instance`) registered
    // on `Class::mirror_header` for `collector`.
    unsafe {
        let hdr_tid = (*mirror).type_id;
        if collector
            .types()
            .get(hdr_tid)
            .is_some_and(|d| d.kind == FlatObjectKind::Instance)
        {
            ObjectHeader::set_mirror_target_type_id(mirror, type_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::default_class_loader;
    use ristretto_classfile::BaseType;
    use ristretto_gc::TYPE_ID_LONG_ARRAY;

    #[tokio::test]
    async fn test_gc_object_raw_root_array_and_mirror_helpers() -> Result<()> {
        let (_home, _version, class_loader) = default_class_loader().await?;
        let gc = GarbageCollector::new();
        let object_class = class_loader
            .load(ristretto_classfile::JavaStr::try_from_str(
                "java/lang/Object",
            )?)
            .await?;
        let array_class = class_loader
            .load(ristretto_classfile::JavaStr::try_from_str(
                "[Ljava/lang/Object;",
            )?)
            .await?;

        // into_raw_root + from_owned_root + hash_code + cached_class_mirror.
        let instance = GcObject::try_new_instance(&gc, &object_class)?;
        let hash = instance.hash_code();
        assert_ne!(hash, 0);
        let (header, root_slot) = instance.into_raw_root();
        let restored = GcObject::from_owned_root(&gc, header, root_slot);
        assert_eq!(restored.hash_code(), hash);
        assert!(restored.cached_class_mirror().is_none());
        let mirror = GcObject::try_new_instance(&gc, &object_class)?;
        let _ = object_class.set_object_if_absent(Value::Object(Some(mirror.clone())))?;
        let cached = restored.cached_class_mirror().expect("cached mirror");
        assert!(cached.ptr_eq(&mirror));

        // Primitive array helpers, cached_class_mirror == None, and error paths.
        let int_arr = GcObject::try_new_primitive_array(&gc, &BaseType::Int, 2)?;
        assert!(int_arr.cached_class_mirror().is_none());
        assert!(
            int_arr
                .as_prim_slice_mut::<i64>(TYPE_ID_LONG_ARRAY, "long[]")
                .is_err()
        );
        assert!(int_arr.as_object_view().is_err());
        assert!(int_arr.as_ref_array().is_err());
        assert!(restored.as_bytes().is_err());
        assert!(restored.as_bytes_mut().is_err());
        assert!(restored.primitive_array_raw_bytes().is_err());

        // try_from_primitive_iter_async: valid + error branches (invalid type_id + width mismatch).
        let zero_u8 = |_: usize| -> Result<u8> { Ok(0) };
        let zero_u64 = |_: usize| -> Result<u64> { Ok(0) };
        let _ok_u8 =
            GcObject::try_from_primitive_iter_async(&gc, TYPE_ID_BYTE_ARRAY, 1, zero_u8).await?;
        let _ok_u64 =
            GcObject::try_from_primitive_iter_async(&gc, TYPE_ID_LONG_ARRAY, 1, zero_u64).await?;
        assert!(
            GcObject::try_from_primitive_iter_async::<u8>(&gc, 999, 1, zero_u8)
                .await
                .is_err()
        );
        assert!(
            GcObject::try_from_primitive_iter_async::<u64>(&gc, TYPE_ID_BYTE_ARRAY, 1, zero_u64)
                .await
                .is_err()
        );

        // Reference array: set_ref_element_at null/type-error/OOB + cooperative async yield +
        // try_from_reference_values(_async) non-object errors.
        let ref_arr = GcObject::try_new_reference_array(&gc, &array_class, 2)?;
        ref_arr.set_ref_element_at(0, Value::Object(None))?;
        assert!(ref_arr.set_ref_element_at(0, Value::Int(1)).is_err());
        assert!(ref_arr.set_ref_element_at(99, Value::Object(None)).is_err());
        assert!(GcObject::try_from_reference_values(&gc, &array_class, &[Value::Int(1)]).is_err());
        assert!(
            GcObject::try_from_reference_values_async(&gc, &array_class, &[Value::Int(1)])
                .await
                .is_err()
        );
        let large_ref_arr =
            GcObject::try_new_reference_array_async(&gc, &array_class, 16_384).await?;
        assert_eq!(large_ref_arr.array_length(), 16_384);
        Ok(())
    }

    fn link_loaded_class<'a>(
        class_loader: &'a Arc<crate::ClassLoader>,
        class: &'a Arc<Class>,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        Box::pin(async move {
            if class.is_linked() {
                return Ok(());
            }
            if class.name() != "java/lang/Object" && !class.is_array() {
                let super_idx = class.class_file().super_class;
                let super_name = if super_idx == 0 {
                    ristretto_classfile::JavaStr::try_from_str("java/lang/Object")?
                } else {
                    class.constant_pool().try_get_class(super_idx)?
                };
                let super_class = class_loader.load(super_name).await?;
                link_loaded_class(class_loader, &super_class).await?;
                class.set_parent(Some(super_class))?;
            }
            let iface_indices = class.class_file().interfaces.clone();
            if !iface_indices.is_empty() {
                let mut ifaces = Vec::with_capacity(iface_indices.len());
                for idx in iface_indices {
                    let iface_name = class.constant_pool().try_get_class(idx)?;
                    let iface_class = class_loader.load(iface_name).await?;
                    link_loaded_class(class_loader, &iface_class).await?;
                    ifaces.push(iface_class);
                }
                class.set_interfaces(ifaces)?;
            }
            class.finalize_field_layout()?;
            Ok(())
        })
    }

    #[tokio::test]
    async fn test_gc_object_layout_tokens_and_safety_checks() -> Result<()> {
        let (_home, _version, class_loader) = default_class_loader().await?;
        let gc = GarbageCollector::new();
        let object_class = class_loader
            .load(ristretto_classfile::JavaStr::try_from_str(
                "java/lang/Object",
            )?)
            .await?;
        link_loaded_class(&class_loader, &object_class).await?;
        let array_class = class_loader
            .load(ristretto_classfile::JavaStr::try_from_str(
                "[Ljava/lang/Object;",
            )?)
            .await?;
        let restored = GcObject::try_new_instance(&gc, &object_class)?;
        let ref_arr = GcObject::try_new_reference_array(&gc, &array_class, 2)?;

        // `set_ref_element_at` rejects primitive arrays and handles cross-collector references;
        // layout tokens reject wrong kinds and mismatched collectors.
        let byte_arr = GcObject::try_new_primitive_array(&gc, &BaseType::Byte, 8)?;
        assert!(byte_arr.set_ref_element_at(0, Value::Object(None)).is_err());
        assert!(InstanceLayoutToken::for_class(&gc, &array_class).is_err());
        assert!(RefArrayLayoutToken::for_class(&gc, &object_class).is_err());

        let other_gc = GarbageCollector::new();
        let other_obj = GcObject::try_new_instance(&other_gc, &object_class)?;
        ref_arr.set_ref_element_at(1, Value::Object(Some(other_obj.clone())))?;
        let obj_token = InstanceLayoutToken::for_class(&gc, &object_class)?;
        let arr_token = RefArrayLayoutToken::for_class(&gc, &array_class)?;
        assert!(GcObject::try_new_instance_tlab(&other_gc, &obj_token).is_none());
        assert!(
            GcObject::try_new_instance_with_layout_async(&other_gc, &obj_token)
                .await
                .is_err()
        );
        assert!(
            GcObject::try_new_reference_array_with_layout_async(&other_gc, &arr_token, 2)
                .await
                .is_err()
        );
        assert!(
            GcObject::try_new_ref_array_tlab(&gc, &arr_token, &[Value::Object(Some(other_obj))])
                .is_none()
        );

        let string_class = class_loader
            .load(ristretto_classfile::JavaStr::try_from_str(
                "java/lang/String",
            )?)
            .await?;
        link_loaded_class(&class_loader, &string_class).await?;
        let str_value_token = FieldLayoutToken::for_class(&gc, &string_class, "value")?;
        assert!(
            restored
                .set_field_at_offset(&str_value_token, Value::Object(None))
                .is_err()
        );
        assert!(
            byte_arr
                .set_field_at_offset(&str_value_token, Value::Object(None))
                .is_err()
        );
        let str_obj = GcObject::try_new_instance(&gc, &string_class)?;
        let foreign_str = GcObject::try_new_instance(&other_gc, &object_class)?;
        assert!(
            str_obj
                .set_field_at_offset(&str_value_token, Value::Object(Some(foreign_str)))
                .is_err()
        );
        Ok(())
    }

    fn build_int_field_class_file(name: &str) -> Result<ristretto_classfile::ClassFile<'static>> {
        use ristretto_classfile::{
            ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags, FieldType,
        };
        let mut pool = ConstantPool::new();
        let this_class = pool.add_class(name)?;
        let super_class = pool.add_class("java/lang/Object")?;
        let field_name = pool.add_utf8("x")?;
        let field_desc = pool.add_utf8("I")?;
        Ok(ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            super_class,
            fields: vec![Field {
                access_flags: FieldAccessFlags::PUBLIC,
                name_index: field_name,
                descriptor_index: field_desc,
                field_type: FieldType::parse("I")?,
                attributes: Vec::new(),
            }],
            ..Default::default()
        })
    }

    fn assert_unloadable_rejected(
        gc: &Arc<GarbageCollector>,
        map_class: &Arc<Class>,
        node_class: &Arc<Class>,
        cls: &Arc<Class>,
        arr_cls: &Arc<Class>,
    ) {
        assert!(cls.is_unloadable());
        assert!(arr_cls.is_unloadable());
        assert!(InstanceLayoutToken::for_class(gc, cls).is_err());
        assert!(FieldLayoutToken::for_class(gc, cls, "x").is_err());
        assert!(FieldLayoutToken::all_for_class(gc, cls, "x").is_empty());
        assert!(StringLayoutSpec::for_class(gc, cls, false, false).is_none());
        assert!(RefArrayLayoutToken::for_class(gc, arr_cls).is_err());
        assert!(TlabHashMapSpec::for_classes(gc, map_class, node_class, arr_cls).is_err());
        assert!(cls.registered_type_id(gc).is_none());
        assert!(arr_cls.registered_type_id(gc).is_none());
    }

    #[tokio::test]
    async fn test_layout_tokens_reject_unloadable_classes() -> Result<()> {
        use crate::{ClassLoader, ClassPath};

        let (_home, _version, class_loader) = default_class_loader().await?;
        let gc = GarbageCollector::new();
        let object_class = class_loader
            .load(ristretto_classfile::JavaStr::try_from_str(
                "java/lang/Object",
            )?)
            .await?;
        object_class.finalize_field_layout()?;
        let map_class = class_loader
            .load(ristretto_classfile::JavaStr::try_from_str(
                "java/util/HashMap",
            )?)
            .await?;
        link_loaded_class(&class_loader, &map_class).await?;
        let node_class = class_loader
            .load(ristretto_classfile::JavaStr::try_from_str(
                "java/util/HashMap$Node",
            )?)
            .await?;
        link_loaded_class(&class_loader, &node_class).await?;

        // 1. Custom class-loader class and its array class.
        let custom_loader = ClassLoader::new_custom("custom", ClassPath::new(Vec::new()));
        let custom_class = Class::from(
            Some(Arc::downgrade(&custom_loader)),
            build_int_field_class_file("CustomUnloadable")?,
        )?;
        custom_class.set_parent(Some(Arc::clone(&object_class)))?;
        custom_class.finalize_field_layout()?;
        let custom_array_class = custom_loader.array_class(&custom_class, 1).await?;
        assert_unloadable_rejected(
            &gc,
            &map_class,
            &node_class,
            &custom_class,
            &custom_array_class,
        );

        // 2. Weak hidden class on the bootstrap loader and its array class.
        let weak_hidden_class = Class::from_hidden(
            Some(Arc::downgrade(&class_loader)),
            build_int_field_class_file("WeakHiddenUnloadable")?,
            1,
        )?;
        weak_hidden_class.set_parent(Some(Arc::clone(&object_class)))?;
        weak_hidden_class.finalize_field_layout()?;
        assert!(weak_hidden_class.is_weak_hidden());
        let weak_hidden_array_class = class_loader.array_class(&weak_hidden_class, 1).await?;
        assert_unloadable_rejected(
            &gc,
            &map_class,
            &node_class,
            &weak_hidden_class,
            &weak_hidden_array_class,
        );

        // 3. Strong hidden class on the bootstrap loader is non-unloadable and accepted.
        let strong_hidden_class = Class::from_hidden_with_options(
            Some(Arc::downgrade(&class_loader)),
            build_int_field_class_file("StrongHiddenPermanent")?,
            2,
            true,
        )?;
        strong_hidden_class.set_parent(Some(Arc::clone(&object_class)))?;
        strong_hidden_class.finalize_field_layout()?;
        assert!(!strong_hidden_class.is_unloadable());
        let strong_hidden_array_class = class_loader.array_class(&strong_hidden_class, 1).await?;
        assert!(!strong_hidden_array_class.is_unloadable());

        assert!(InstanceLayoutToken::for_class(&gc, &strong_hidden_class).is_ok());
        assert!(FieldLayoutToken::for_class(&gc, &strong_hidden_class, "x").is_ok());
        assert_eq!(
            FieldLayoutToken::all_for_class(&gc, &strong_hidden_class, "x").len(),
            1
        );
        assert!(RefArrayLayoutToken::for_class(&gc, &strong_hidden_array_class).is_ok());
        Ok(())
    }

    #[tokio::test]
    async fn test_layout_tokens_reject_unlinked_classes_and_freeze_superclass() -> Result<()> {
        let (_home, _version, class_loader) = default_class_loader().await?;
        let gc = GarbageCollector::new();
        let object_class = class_loader
            .load(ristretto_classfile::JavaStr::try_from_str(
                "java/lang/Object",
            )?)
            .await?;
        link_loaded_class(&class_loader, &object_class).await?;

        // 1. Unlinked non-unloadable classes are rejected by all instance/field layout tokens
        //    without registering a GC type_id.
        let unlinked_sub = Class::from(
            Some(Arc::downgrade(&class_loader)),
            build_int_field_class_file("UnlinkedSub")?,
        )?;
        assert!(!unlinked_sub.is_unloadable());
        assert!(!unlinked_sub.is_linked());
        assert!(InstanceLayoutToken::for_class(&gc, &unlinked_sub).is_err());
        assert!(FieldLayoutToken::for_class(&gc, &unlinked_sub, "x").is_err());
        assert!(FieldLayoutToken::all_for_class(&gc, &unlinked_sub, "x").is_empty());
        assert!(unlinked_sub.registered_type_id(&gc).is_none());

        let unlinked_string = class_loader
            .load(ristretto_classfile::JavaStr::try_from_str(
                "java/lang/String",
            )?)
            .await?;
        assert!(!unlinked_string.is_linked());
        assert!(StringLayoutSpec::for_class(&gc, &unlinked_string, true, false).is_none());
        assert!(StringLayoutSpec::for_class(&gc, &unlinked_string, false, false).is_none());
        assert!(unlinked_string.registered_type_id(&gc).is_none());

        let unlinked_map = class_loader
            .load(ristretto_classfile::JavaStr::try_from_str(
                "java/util/HashMap",
            )?)
            .await?;
        let unlinked_node = class_loader
            .load(ristretto_classfile::JavaStr::try_from_str(
                "java/util/HashMap$Node",
            )?)
            .await?;
        let node_array = class_loader
            .load(ristretto_classfile::JavaStr::try_from_str(
                "[Ljava/util/HashMap$Node;",
            )?)
            .await?;
        assert!(!unlinked_map.is_linked());
        assert!(
            TlabHashMapSpec::for_classes(&gc, &unlinked_map, &unlinked_node, &node_array).is_err()
        );
        assert!(unlinked_map.registered_type_id(&gc).is_none());

        // Linking enables all layout tokens.
        link_loaded_class(&class_loader, &unlinked_map).await?;
        link_loaded_class(&class_loader, &unlinked_node).await?;
        assert!(
            TlabHashMapSpec::for_classes(&gc, &unlinked_map, &unlinked_node, &node_array).is_ok()
        );

        unlinked_sub.set_parent(Some(Arc::clone(&object_class)))?;
        unlinked_sub.finalize_field_layout()?;
        let inst_tok = InstanceLayoutToken::for_class(&gc, &unlinked_sub)?;
        let field_tok = FieldLayoutToken::for_class(&gc, &unlinked_sub, "x")?;
        assert_eq!(
            FieldLayoutToken::all_for_class(&gc, &unlinked_sub, "x").len(),
            1
        );
        let obj = GcObject::try_new_instance_with_layout_async(&gc, &inst_tok).await?;
        obj.set_field_at_offset(&field_tok, Value::Int(77))?;
        assert_eq!(obj.as_object_view()?.value("x")?, Value::Int(77));

        // 2. Registering a GC type_id on an unlinked class freezes its superclass so `set_parent`
        //    cannot later grow or shift field offsets behind the same cached type_id.
        let base = Class::from(
            Some(Arc::downgrade(&class_loader)),
            build_int_field_class_file("BaseWithField")?,
        )?;
        base.set_parent(Some(Arc::clone(&object_class)))?;
        base.finalize_field_layout()?;

        let pre_registered = Class::from(
            Some(Arc::downgrade(&class_loader)),
            build_int_field_class_file("PreRegisteredSub")?,
        )?;
        assert!(!pre_registered.is_linked());
        let _ = GcObject::try_new_instance(&gc, &pre_registered)?;
        assert!(pre_registered.registered_type_id(&gc).is_some());
        // Setting the same (None) parent remains a no-op, while changing the parent is rejected.
        pre_registered.set_parent(None)?;
        assert!(pre_registered.set_parent(Some(Arc::clone(&base))).is_err());

        // 3. Registering a GC type_id on an unlinked subclass also freezes unlinked ancestors
        //    so mutating an intermediate parent cannot silently shift the subclass's layout.
        let unlinked_mid = Class::from(
            Some(Arc::downgrade(&class_loader)),
            build_int_field_class_file("UnlinkedMid")?,
        )?;
        let unlinked_leaf = Class::from(
            Some(Arc::downgrade(&class_loader)),
            build_int_field_class_file("UnlinkedLeaf")?,
        )?;
        unlinked_leaf.set_parent(Some(Arc::clone(&unlinked_mid)))?;
        let _ = GcObject::try_new_instance(&gc, &unlinked_leaf)?;
        assert!(!unlinked_mid.is_linked());
        assert!(unlinked_mid.registered_type_id(&gc).is_some());
        assert!(unlinked_mid.set_parent(Some(Arc::clone(&base))).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn test_tlab_hash_map_spec_array_check_and_null_key_hash() -> Result<()> {
        let (_home, _version, class_loader) = default_class_loader().await?;
        let gc = GarbageCollector::new();
        let map_cls = class_loader
            .load(ristretto_classfile::JavaStr::try_from_str(
                "java/util/HashMap",
            )?)
            .await?;
        let node_cls = class_loader
            .load(ristretto_classfile::JavaStr::try_from_str(
                "java/util/HashMap$Node",
            )?)
            .await?;
        let node_array = class_loader
            .load(ristretto_classfile::JavaStr::try_from_str(
                "[Ljava/util/HashMap$Node;",
            )?)
            .await?;
        link_loaded_class(&class_loader, &map_cls).await?;
        link_loaded_class(&class_loader, &node_cls).await?;

        let wrong_array = class_loader
            .load(ristretto_classfile::JavaStr::try_from_str(
                "[Ljava/lang/Object;",
            )?)
            .await?;
        let wrong_2d_array = class_loader
            .load(ristretto_classfile::JavaStr::try_from_str(
                "[[Ljava/util/HashMap$Node;",
            )?)
            .await?;
        assert!(TlabHashMapSpec::for_classes(&gc, &map_cls, &node_cls, &wrong_array).is_err());
        assert!(TlabHashMapSpec::for_classes(&gc, &map_cls, &node_cls, &wrong_2d_array).is_err());

        let map_spec = TlabHashMapSpec::for_classes(&gc, &map_cls, &node_cls, &node_array)?;
        let ctx = gc.register_context();
        let null_key_map = ctx.with(|| -> Result<GcObject> {
            // Prime this context's TLAB before invoking the lock-free TLAB constructor.
            let _ = GcObject::try_new_instance(&gc, &map_cls)?;
            Ok(GcObject::try_new_hash_map_tlab(
                &gc,
                &map_spec,
                &[(0x1234_5678, Value::Object(None), Value::Object(None))],
            )
            .expect("tlab null-key map"))
        })?;
        let table = null_key_map.as_object_view()?.value("table")?;
        let buckets: Vec<Value> = table.try_into()?;
        let node0 = buckets.first().expect("bucket 0").as_object_ref()?;
        assert_eq!(node0.value("hash")?.as_i32()?, 0);
        Ok(())
    }

    fn make_synthetic_fields_class(
        name: &str,
        fields: &[(&str, &str)],
        object_class: &Arc<Class>,
    ) -> Result<Arc<Class>> {
        let mut cp = ristretto_classfile::ConstantPool::new();
        let this_class = cp.add_class(name)?;
        let mut cf_fields = Vec::new();
        for &(fname, fdesc) in fields {
            let name_index = cp.add_utf8(fname)?;
            let descriptor_index = cp.add_utf8(fdesc)?;
            let field_type = ristretto_classfile::FieldType::parse(fdesc)?;
            cf_fields.push(ristretto_classfile::Field {
                access_flags: ristretto_classfile::FieldAccessFlags::PUBLIC,
                name_index,
                descriptor_index,
                field_type,
                attributes: Vec::new(),
            });
        }
        let cls = Class::from(
            None,
            ristretto_classfile::ClassFile {
                constant_pool: cp,
                this_class,
                fields: cf_fields,
                ..Default::default()
            },
        )?;
        cls.set_parent(Some(Arc::clone(object_class)))?;
        cls.finalize_field_layout()?;
        Ok(cls)
    }

    #[tokio::test]
    async fn test_gc_object_layout_token_and_spec_validation_errors() -> Result<()> {
        let (_home, _version, class_loader) = default_class_loader().await?;
        let gc = GarbageCollector::new();

        let object_cls = class_loader
            .load(ristretto_classfile::JavaStr::try_from_str(
                "java/lang/Object",
            )?)
            .await?;
        let int_cls = class_loader
            .load(ristretto_classfile::JavaStr::try_from_str("int")?)
            .await?;
        let int_arr_cls = class_loader
            .load(ristretto_classfile::JavaStr::try_from_str("[I")?)
            .await?;
        let weak_ref_cls = class_loader
            .load(ristretto_classfile::JavaStr::try_from_str(
                "java/lang/ref/WeakReference",
            )?)
            .await?;
        link_loaded_class(&class_loader, &weak_ref_cls).await?;

        // RefArrayLayoutToken rejects non-reference arrays and instance classes.
        assert!(RefArrayLayoutToken::for_class(&gc, &int_arr_cls).is_err());
        assert!(RefArrayLayoutToken::for_class(&gc, &object_cls).is_err());

        // FieldLayoutToken rejects primitive, array, and missing fields.
        assert!(FieldLayoutToken::for_class(&gc, &int_cls, "x").is_err());
        assert!(FieldLayoutToken::for_class(&gc, &int_arr_cls, "x").is_err());
        assert!(FieldLayoutToken::for_class(&gc, &object_cls, "noSuchField").is_err());

        // InstanceLayoutToken + FieldLayoutToken::all_for_class on a Reference subclass.
        let ref_inst = InstanceLayoutToken::for_class(&gc, &weak_ref_cls)?;
        assert_ne!(ref_inst.extra_flags, 0);
        let referent_tokens = FieldLayoutToken::all_for_class(&gc, &weak_ref_cls, "referent");
        assert_eq!(referent_tokens.len(), 1);
        assert!(referent_tokens[0].is_referent);
        assert_eq!(FieldLayoutToken::all_for_class(&gc, &int_cls, "x").len(), 0);

        // StringLayoutSpec failure paths.
        assert!(StringLayoutSpec::for_class(&gc, &weak_ref_cls, true, false).is_none());
        let bad_val = make_synthetic_fields_class("BadStrVal", &[("value", "I")], &object_cls)?;
        assert!(StringLayoutSpec::for_class(&gc, &bad_val, false, false).is_none());
        let bad_hash = make_synthetic_fields_class(
            "BadStrHash",
            &[("value", "[B"), ("hash", "J")],
            &object_cls,
        )?;
        assert!(StringLayoutSpec::for_class(&gc, &bad_hash, false, false).is_none());
        let bad_coder = make_synthetic_fields_class(
            "BadStrCoder",
            &[("value", "[B"), ("hash", "I"), ("coder", "J")],
            &object_cls,
        )?;
        assert!(StringLayoutSpec::for_class(&gc, &bad_coder, true, false).is_none());
        let missing_hiz = make_synthetic_fields_class(
            "MissingHiz",
            &[("value", "[B"), ("hash", "I"), ("coder", "B")],
            &object_cls,
        )?;
        assert!(StringLayoutSpec::for_class(&gc, &missing_hiz, true, true).is_none());

        // TlabHashMapSpec failure paths: Reference class and wrong field kind.
        let node_cls = class_loader
            .load(ristretto_classfile::JavaStr::try_from_str(
                "java/util/HashMap$Node",
            )?)
            .await?;
        let node_arr = class_loader
            .load(ristretto_classfile::JavaStr::try_from_str(
                "[Ljava/util/HashMap$Node;",
            )?)
            .await?;
        link_loaded_class(&class_loader, &node_cls).await?;
        assert!(TlabHashMapSpec::for_classes(&gc, &weak_ref_cls, &node_cls, &node_arr).is_err());
        let bad_map = make_synthetic_fields_class("BadMap", &[("loadFactor", "I")], &object_cls)?;
        assert!(TlabHashMapSpec::for_classes(&gc, &bad_map, &node_cls, &node_arr).is_err());
        Ok(())
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "exercises all TLAB guard rejections and fallback formatting in one fixture"
    )]
    async fn test_gc_object_tlab_guards_and_unknown_type_display_fallback() -> Result<()> {
        let (_home, _version, class_loader) = default_class_loader().await?;
        let gc = GarbageCollector::new();
        let other_gc = GarbageCollector::new();

        let object_cls = class_loader
            .load(ristretto_classfile::JavaStr::try_from_str(
                "java/lang/Object",
            )?)
            .await?;
        let obj_arr_cls = class_loader
            .load(ristretto_classfile::JavaStr::try_from_str(
                "[Ljava/lang/Object;",
            )?)
            .await?;
        let map_cls = class_loader
            .load(ristretto_classfile::JavaStr::try_from_str(
                "java/util/HashMap",
            )?)
            .await?;
        let node_cls = class_loader
            .load(ristretto_classfile::JavaStr::try_from_str(
                "java/util/HashMap$Node",
            )?)
            .await?;
        let node_arr_cls = class_loader
            .load(ristretto_classfile::JavaStr::try_from_str(
                "[Ljava/util/HashMap$Node;",
            )?)
            .await?;
        let set_cls = class_loader
            .load(ristretto_classfile::JavaStr::try_from_str(
                "java/util/HashSet",
            )?)
            .await?;
        link_loaded_class(&class_loader, &map_cls).await?;
        link_loaded_class(&class_loader, &node_cls).await?;
        link_loaded_class(&class_loader, &set_cls).await?;

        let java8_str_cls = make_synthetic_fields_class(
            "FakeJava8String",
            &[("value", "[C"), ("hash", "I")],
            &object_cls,
        )?;
        let str_spec = StringLayoutSpec::for_class(&gc, &java8_str_cls, false, false)
            .expect("non-compact string spec");
        let arr_token = RefArrayLayoutToken::for_class(&gc, &obj_arr_cls)?;
        let map_spec = TlabHashMapSpec::for_classes(&gc, &map_cls, &node_cls, &node_arr_cls)?;
        let set_inst = InstanceLayoutToken::for_class(&gc, &set_cls)?;
        let set_map_field = FieldLayoutToken::for_class(&gc, &set_cls, "map")?;
        let foreign_obj = GcObject::try_new_instance(&other_gc, &object_cls)?;
        let local_obj = GcObject::try_new_instance(&gc, &object_cls)?;

        // try_new_string_tlab guards: wrong collector, wrong element type, coder without field, oversize.
        assert!(GcObject::try_new_string_tlab(&other_gc, &str_spec, None, &[0u16]).is_none());
        assert!(GcObject::try_new_string_tlab(&gc, &str_spec, None, &[0u8]).is_none());
        assert!(GcObject::try_new_string_tlab(&gc, &str_spec, Some(1), &[0u16]).is_none());
        let huge_chars = vec![0u16; ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE];
        assert!(GcObject::try_new_string_tlab(&gc, &str_spec, None, &huge_chars).is_none());

        // try_new_ref_array_tlab guards: wrong collector, non-object, oversize, null element.
        assert!(GcObject::try_new_ref_array_tlab(&other_gc, &arr_token, &[]).is_none());
        assert!(GcObject::try_new_ref_array_tlab(&gc, &arr_token, &[Value::Int(1)]).is_none());
        let huge_vals = vec![Value::Object(None); ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE];
        assert!(GcObject::try_new_ref_array_tlab(&gc, &arr_token, &huge_vals).is_none());

        // try_new_hash_map_tlab guards: wrong collector, non-object entry, oversized table.
        assert!(GcObject::try_new_hash_map_tlab(&other_gc, &map_spec, &[]).is_none());
        assert!(
            GcObject::try_new_hash_map_tlab(
                &gc,
                &map_spec,
                &[(0, Value::Int(1), Value::Object(None))]
            )
            .is_none()
        );
        let huge_entries = vec![(0, Value::Object(None), Value::Object(None)); 4096];
        assert!(GcObject::try_new_hash_map_tlab(&gc, &map_spec, &huge_entries).is_none());

        // try_new_hash_set_tlab guards: wrong collector, non-object present, foreign present,
        // non-object key, and valid null-key entry.
        assert!(
            GcObject::try_new_hash_set_tlab(
                &other_gc,
                &map_spec,
                &set_inst,
                &set_map_field,
                &Value::Object(None),
                &[],
            )
            .is_none()
        );
        assert!(
            GcObject::try_new_hash_set_tlab(
                &gc,
                &map_spec,
                &set_inst,
                &set_map_field,
                &Value::Int(5),
                &[],
            )
            .is_none()
        );
        assert!(
            GcObject::try_new_hash_set_tlab(
                &gc,
                &map_spec,
                &set_inst,
                &set_map_field,
                &Value::Object(Some(foreign_obj)),
                &[],
            )
            .is_none()
        );
        assert!(
            GcObject::try_new_hash_set_tlab(
                &gc,
                &map_spec,
                &set_inst,
                &set_map_field,
                &Value::Object(Some(local_obj.clone())),
                &[(1, Value::Int(7))],
            )
            .is_none()
        );

        let ctx = gc.register_context();
        ctx.with(|| -> Result<()> {
            let _ = GcObject::try_new_instance(&gc, &object_cls)?;
            let arr = GcObject::try_new_ref_array_tlab(
                &gc,
                &arr_token,
                &[Value::Object(None), Value::Object(Some(local_obj.clone()))],
            )
            .expect("tlab ref array with null");
            assert_eq!(arr.array_len(), Some(2));
            let set = GcObject::try_new_hash_set_tlab(
                &gc,
                &map_spec,
                &set_inst,
                &set_map_field,
                &Value::Object(Some(local_obj.clone())),
                &[(42, Value::Object(None))],
            )
            .expect("tlab hash set with null key");
            assert_eq!(set.class_name()?, "java/util/HashSet");
            Ok(())
        })?;

        // Unknown type_id triggers Debug/Display/class_name fallback paths.
        let temp_gc = GarbageCollector::new();
        let raw_href = temp_gc
            .alloc_flat_zeroed(size_of::<ObjectHeader>(), 999_999, 0, 0)
            .expect("alloc raw flat header");
        let unknown = GcObject::from_live_header_rooted(&temp_gc, raw_href.0);
        assert!(format!("{unknown:?}").starts_with("GcObject(0x"));
        assert!(format!("{unknown}").starts_with("Object(0x"));
        assert!(unknown.class_name().is_err());
        drop(unknown);
        Ok(())
    }

    #[expect(clippy::too_many_lines)]
    #[tokio::test]
    async fn test_ref_array_yield_monitor_headers_and_handles() -> Result<()> {
        use ristretto_classfile::{ClassFile, ConstantPool};
        use ristretto_gc::header::{
            BIAS_OWNER_SHIFT, INFLATED_LOCK_BIT, LOCK_MASK, THIN_CONTENDED_BITS, THIN_LOCK_BIT,
        };
        use std::sync::atomic::Ordering;

        let gc = GarbageCollector::new();
        let other_gc = GarbageCollector::new();
        let mut cp = ConstantPool::new();
        let arr_idx = cp.add_class("[Ljava/lang/Object;")?;
        let arr_cls = Class::from(
            None,
            ClassFile {
                constant_pool: cp,
                this_class: arr_idx,
                ..Default::default()
            },
        )?;
        let token = RefArrayLayoutToken::for_class(&gc, &arr_cls)?;
        // Mismatched collector error.
        assert!(
            GcObject::try_new_reference_array_with_layout_async(&other_gc, &token, 4)
                .await
                .is_err()
        );
        // Large allocation (>= 64 KiB) exercises cooperative yield loop in poll_fn.
        let big_arr =
            GcObject::try_new_reference_array_with_layout_async(&gc, &token, 9000).await?;
        assert_eq!(big_arr.array_len(), Some(9000));

        // try_from_reference_values / try_from_reference_values_async (valid + invalid element).
        assert!(GcObject::try_from_reference_values(&gc, &arr_cls, &[Value::Int(1)]).is_err());
        assert!(
            GcObject::try_from_reference_values_async(&gc, &arr_cls, &[Value::Int(1)])
                .await
                .is_err()
        );
        let built =
            GcObject::try_from_reference_values_async(&gc, &arr_cls, &[Value::Object(None)])
                .await?;
        assert_eq!(built.array_len(), Some(1));

        // Handle round-trip, belongs_to, set_mirror_target_type_id.
        let handle = built.as_handle_i64();
        let looked_up = GcObject::from_handle_rooted(&gc, handle).expect("handle lookup");
        assert!(looked_up.ptr_eq(&built));
        assert!(built.belongs_to(&gc));
        assert!(!built.belongs_to(&other_gc));
        built.set_mirror_target_type_id(123);

        // Monitor header state transitions: unlocked -> inflated -> deflated -> thin -> contended -> biased -> revoked.
        let mut ocp = ConstantPool::new();
        let oidx = ocp.add_class("MonObj")?;
        let ocls = Class::from(
            None,
            ClassFile {
                constant_pool: ocp,
                this_class: oidx,
                ..Default::default()
            },
        )?;
        ocls.finalize_field_layout()?;
        let mon = GcObject::try_new_instance(&gc, &ocls)?;
        assert!(mon.try_inflate_monitor_sync());
        assert!(mon.try_inflate_monitor_sync());
        mon.try_deflate_monitor_sync();

        // Thin-locked (unbiased) -> try_inflate marks contended and returns false.
        // SAFETY: `mon` keeps header live and rooted.
        unsafe {
            let mw = &(*mon.header_ptr()).mark_word;
            let cur = mw.load(Ordering::Relaxed);
            mw.store((cur & !LOCK_MASK) | THIN_LOCK_BIT, Ordering::Release);
        }
        assert!(!mon.try_inflate_monitor_sync());
        // Already THIN_CONTENDED_BITS -> returns false.
        // SAFETY: `mon` keeps header live and rooted.
        unsafe {
            assert_eq!(
                (*mon.header_ptr()).mark_word.load(Ordering::Acquire) & LOCK_MASK,
                THIN_CONTENDED_BITS
            );
        }
        assert!(!mon.try_inflate_monitor_sync());

        // Biased header -> clear_monitor_bias & revoke path.
        // SAFETY: `mon` keeps header live and rooted.
        unsafe {
            let mw = &(*mon.header_ptr()).mark_word;
            let cur = mw.load(Ordering::Relaxed);
            mw.store(
                (cur & !LOCK_MASK) | THIN_LOCK_BIT | (1u64 << BIAS_OWNER_SHIFT),
                Ordering::Release,
            );
        }
        assert!(mon.is_monitor_biased());
        mon.clear_monitor_bias();
        assert!(!mon.is_monitor_biased());

        // mark_monitor_inflated transitions back to INFLATED_LOCK_BIT.
        mon.mark_monitor_inflated();
        // SAFETY: `mon` keeps header live and rooted.
        unsafe {
            assert_eq!(
                (*mon.header_ptr()).mark_word.load(Ordering::Acquire) & LOCK_MASK,
                INFLATED_LOCK_BIT
            );
        }
        mon.try_deflate_monitor_sync();

        // Async inflation spins while thin-locked and succeeds once cleared.
        // SAFETY: `mon` keeps header live and rooted.
        unsafe {
            let mw = &(*mon.header_ptr()).mark_word;
            let cur = mw.load(Ordering::Relaxed);
            mw.store((cur & !LOCK_MASK) | THIN_LOCK_BIT, Ordering::Release);
        }
        let mon_bg = mon.clone();
        let releaser = tokio::spawn(async move {
            tokio::task::yield_now().await;
            // SAFETY: `mon_bg` keeps header live and rooted.
            unsafe {
                let mw = &(*mon_bg.header_ptr()).mark_word;
                let cur = mw.load(Ordering::Relaxed);
                mw.store(cur & !LOCK_MASK, Ordering::Release);
            }
        });
        mon.inflate_monitor_async().await;
        releaser.await.expect("releaser");
        Ok(())
    }
}
