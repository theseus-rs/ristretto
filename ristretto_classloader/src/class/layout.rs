//! Flat Immix instance layout, static field storage, and GC type registration.

use super::Class;
use crate::Error::{FieldNotFound, InternalError, PoisonedLock};
use crate::{Field, GcObjectWeak, Result, Value};
use portable_atomic::AtomicU64;
use ristretto_classfile::{BaseType, FieldAccessFlags, FieldType};
use ristretto_gc::{
    FlatObjectKind, GarbageCollector, HEADER_SIZE, HeapRef, ReferenceKind, TYPE_ID_BOOLEAN_ARRAY,
    TYPE_ID_BYTE_ARRAY, TYPE_ID_CHAR_ARRAY, TYPE_ID_DOUBLE_ARRAY, TYPE_ID_FLOAT_ARRAY,
    TYPE_ID_INT_ARRAY, TYPE_ID_LONG_ARRAY, TYPE_ID_SHORT_ARRAY, TypeDescriptor, align_granule,
};
use std::borrow::Cow;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::Ordering;
use std::sync::{Arc, LockResult, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};

/// Storage kind of a packed instance field in a flat Immix Java object.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FlatFieldKind {
    Boolean,
    Byte,
    Char,
    Short,
    Int,
    Long,
    Float,
    Double,
    Reference,
}

impl FlatFieldKind {
    /// Classifies a JVM [`FieldType`] into its flat inline storage kind.
    #[must_use]
    pub fn from_field_type(field_type: &FieldType) -> Self {
        match field_type {
            FieldType::Base(BaseType::Boolean) => Self::Boolean,
            FieldType::Base(BaseType::Byte) => Self::Byte,
            FieldType::Base(BaseType::Char) => Self::Char,
            FieldType::Base(BaseType::Short) => Self::Short,
            FieldType::Base(BaseType::Int) => Self::Int,
            FieldType::Base(BaseType::Long) => Self::Long,
            FieldType::Base(BaseType::Float) => Self::Float,
            FieldType::Base(BaseType::Double) => Self::Double,
            FieldType::Object(_) | FieldType::Array(_) => Self::Reference,
        }
    }

    /// Natural size and alignment in bytes inside a flat Immix instance.
    #[must_use]
    pub const fn byte_size(self) -> usize {
        match self {
            Self::Boolean | Self::Byte => 1,
            Self::Char | Self::Short => 2,
            Self::Int | Self::Float => 4,
            Self::Long | Self::Double => 8,
            Self::Reference => size_of::<HeapRef>(),
        }
    }

    /// Packing priority (smaller numbers are placed first inside a class level):
    /// references grouped contiguously first, then 8B, 4B, 2B, 1B primitives.
    #[must_use]
    const fn pack_order(self) -> u8 {
        match self {
            Self::Reference => 0,
            Self::Long | Self::Double => 1,
            Self::Int | Self::Float => 2,
            Self::Char | Self::Short => 3,
            Self::Boolean | Self::Byte => 4,
        }
    }
}

/// Encodes a [`Value`] into the raw 64-bit mirror representation used by lock-free JIT statics.
#[inline]
fn encode_static_raw(value: &Value) -> u64 {
    match value {
        #[expect(clippy::cast_sign_loss, reason = "two's-complement bit preservation")]
        Value::Int(v) => i64::from(*v) as u64,
        #[expect(clippy::cast_sign_loss, reason = "two's-complement bit preservation")]
        Value::Long(v) => *v as u64,
        Value::Float(v) => u64::from(v.to_bits()),
        Value::Double(v) => v.to_bits(),
        Value::Object(None) | Value::Unused => 0,
        Value::Object(Some(obj)) => obj.header_ptr() as usize as u64,
    }
}

/// Decodes a primitive [`FlatFieldKind`] from its raw 64-bit atomic mirror cell.
#[inline]
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    reason = "JVM primitive bit-reinterpretation from 64-bit static cell"
)]
fn decode_static_primitive(kind: FlatFieldKind, bits: u64) -> Value {
    match kind {
        FlatFieldKind::Boolean
        | FlatFieldKind::Byte
        | FlatFieldKind::Char
        | FlatFieldKind::Short
        | FlatFieldKind::Int => Value::Int(bits as i32),
        FlatFieldKind::Long => Value::Long(bits as i64),
        FlatFieldKind::Float => Value::Float(f32::from_bits(bits as u32)),
        FlatFieldKind::Double => Value::Double(f64::from_bits(bits)),
        FlatFieldKind::Reference => Value::Object(None),
    }
}

#[derive(Debug)]
struct StaticFieldCell {
    strong: Value,
    weak: Option<GcObjectWeak>,
}

/// Lock-free mirrored storage for a single Java static field.
///
/// - Primitive static reads (`getstatic`) and writes (`putstatic`) operate directly on `raw`
///   without acquiring any lock, keeping JIT, interpreter, reflection, `Unsafe`, and `VarHandle`
///   100% coherent.
/// - Reference static reads (`getstatic`) from JIT load the raw `HeapRef` directly from `raw`,
///   while `value` keeps either a strongly-rooted `Value::Object(Option<GcObject>)` (for built-in
///   classes) or a conditionally-traced [`GcObjectWeak`] (for unloadable custom-loader classes).
#[derive(Debug)]
pub struct StaticFieldStorage {
    raw: AtomicU64,
    kind: FlatFieldKind,
    weak_refs: bool,
    value: RwLock<StaticFieldCell>,
}

#[derive(Debug)]
enum StaticFieldReadGuardInner<'a> {
    Inline(Value),
    Locked(RwLockReadGuard<'a, StaticFieldCell>),
}

/// Read guard returned by [`StaticFieldStorage::read`].
#[derive(Debug)]
pub struct StaticFieldReadGuard<'a>(StaticFieldReadGuardInner<'a>);

impl Deref for StaticFieldReadGuard<'_> {
    type Target = Value;

    #[inline]
    fn deref(&self) -> &Value {
        match &self.0 {
            StaticFieldReadGuardInner::Inline(v) => v,
            StaticFieldReadGuardInner::Locked(g) => &g.strong,
        }
    }
}

/// Write guard returned by [`StaticFieldStorage::write`]; mirrors writes to `raw` on drop.
#[derive(Debug)]
pub struct StaticFieldWriteGuard<'a> {
    raw: &'a AtomicU64,
    kind: FlatFieldKind,
    weak_refs: bool,
    guard: RwLockWriteGuard<'a, StaticFieldCell>,
}

impl Deref for StaticFieldWriteGuard<'_> {
    type Target = Value;

    #[inline]
    fn deref(&self) -> &Value {
        &self.guard.strong
    }
}

impl DerefMut for StaticFieldWriteGuard<'_> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Value {
        &mut self.guard.strong
    }
}

impl Drop for StaticFieldWriteGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        self.raw
            .store(encode_static_raw(&self.guard.strong), Ordering::Release);
        if self.weak_refs && self.kind == FlatFieldKind::Reference {
            if let Some(old_weak) = self.guard.weak.take() {
                old_weak.shade_for_satb();
            }
            let new_val = std::mem::replace(&mut self.guard.strong, Value::Object(None));
            if let Value::Object(Some(obj)) = new_val {
                self.guard.weak = Some(obj.downgrade());
            }
        }
    }
}

impl StaticFieldStorage {
    /// Creates a new mirrored static field storage cell.
    #[must_use]
    pub fn new(kind: FlatFieldKind, initial: Value) -> Self {
        Self::new_with_weak(kind, initial, false)
    }

    /// Creates a new mirrored static field storage cell, storing reference values weakly when
    /// `weak_refs` is `true` (for classes owned by unloadable custom class loaders).
    #[must_use]
    pub fn new_with_weak(kind: FlatFieldKind, initial: Value, weak_refs: bool) -> Self {
        let raw = AtomicU64::new(encode_static_raw(&initial));
        let cell = if weak_refs && kind == FlatFieldKind::Reference {
            let weak = match initial {
                Value::Object(Some(obj)) => Some(obj.downgrade()),
                _ => None,
            };
            StaticFieldCell {
                strong: Value::Object(None),
                weak,
            }
        } else {
            StaticFieldCell {
                strong: initial,
                weak: None,
            }
        };
        Self {
            raw,
            kind,
            weak_refs,
            value: RwLock::new(cell),
        }
    }

    /// Reads the current static field value (lock-free for primitives).
    ///
    /// # Errors
    /// Returns a lock poison error if the backing reference lock was poisoned.
    #[inline]
    pub fn read(&self) -> LockResult<StaticFieldReadGuard<'_>> {
        if self.kind != FlatFieldKind::Reference {
            let bits = self.raw.load(Ordering::Acquire);
            return Ok(StaticFieldReadGuard(StaticFieldReadGuardInner::Inline(
                decode_static_primitive(self.kind, bits),
            )));
        }
        if self.weak_refs {
            let (weak, poisoned) = match self.value.read() {
                Ok(g) => (g.weak.clone(), false),
                Err(e) => (e.into_inner().weak.clone(), true),
            };
            let value = Value::Object(weak.and_then(|w| w.upgrade()));
            return if poisoned {
                Err(std::sync::PoisonError::new(StaticFieldReadGuard(
                    StaticFieldReadGuardInner::Inline(value),
                )))
            } else {
                Ok(StaticFieldReadGuard(StaticFieldReadGuardInner::Inline(
                    value,
                )))
            };
        }
        match self.value.read() {
            Ok(g) => Ok(StaticFieldReadGuard(StaticFieldReadGuardInner::Locked(g))),
            Err(e) => Err(std::sync::PoisonError::new(StaticFieldReadGuard(
                StaticFieldReadGuardInner::Locked(e.into_inner()),
            ))),
        }
    }

    /// Acquires exclusive mutable access to the static field, syncing the raw mirror on drop.
    ///
    /// # Errors
    /// Returns a lock poison error if the backing lock was poisoned.
    #[inline]
    pub fn write(&self) -> LockResult<StaticFieldWriteGuard<'_>> {
        if self.weak_refs && self.kind == FlatFieldKind::Reference {
            loop {
                let weak_snapshot = match self.value.read() {
                    Ok(g) => g.weak.clone(),
                    Err(e) => e.into_inner().weak.clone(),
                };
                let prev_hdr = weak_snapshot
                    .as_ref()
                    .map_or(std::ptr::null_mut(), GcObjectWeak::target_header_raw);
                let upgraded = weak_snapshot.as_ref().and_then(GcObjectWeak::upgrade);
                let (mut guard, poisoned) = match self.value.write() {
                    Ok(g) => (g, false),
                    Err(e) => (e.into_inner(), true),
                };
                let cur_hdr = guard
                    .weak
                    .as_ref()
                    .map_or(std::ptr::null_mut(), GcObjectWeak::target_header_raw);
                if cur_hdr != prev_hdr {
                    drop(guard);
                    continue;
                }
                guard.strong = Value::Object(upgraded);
                let write_guard = StaticFieldWriteGuard {
                    raw: &self.raw,
                    kind: self.kind,
                    weak_refs: self.weak_refs,
                    guard,
                };
                return if poisoned {
                    Err(std::sync::PoisonError::new(write_guard))
                } else {
                    Ok(write_guard)
                };
            }
        }
        match self.value.write() {
            Ok(mut guard) => {
                if self.kind != FlatFieldKind::Reference {
                    guard.strong =
                        decode_static_primitive(self.kind, self.raw.load(Ordering::Acquire));
                }
                Ok(StaticFieldWriteGuard {
                    raw: &self.raw,
                    kind: self.kind,
                    weak_refs: self.weak_refs,
                    guard,
                })
            }
            Err(e) => {
                let mut guard = e.into_inner();
                if self.kind != FlatFieldKind::Reference {
                    guard.strong =
                        decode_static_primitive(self.kind, self.raw.load(Ordering::Acquire));
                }
                Err(std::sync::PoisonError::new(StaticFieldWriteGuard {
                    raw: &self.raw,
                    kind: self.kind,
                    weak_refs: self.weak_refs,
                    guard,
                }))
            }
        }
    }

    /// Returns the raw `ObjectHeader` pointer held by a weak static reference slot, or null.
    #[must_use]
    pub fn weak_header_raw(&self) -> *mut ristretto_gc::ObjectHeader {
        if !self.weak_refs || self.kind != FlatFieldKind::Reference {
            return std::ptr::null_mut();
        }
        let guard = self
            .value
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .weak
            .as_ref()
            .map_or(std::ptr::null_mut(), GcObjectWeak::target_header_raw)
    }

    /// Clears any managed object reference held by this static field (during VM shutdown or class unloading).
    pub fn clear_reference(&self) {
        if self.kind != FlatFieldKind::Reference {
            return;
        }
        let mut guard = self
            .value
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.weak = None;
        if matches!(guard.strong, Value::Object(_)) {
            guard.strong = Value::Object(None);
        }
        self.raw.store(0, Ordering::Release);
    }

    /// Returns the raw 64-bit mirror value without acquiring any lock.
    ///
    /// For primitive fields this contains the bit-encoded value; for reference fields this
    /// contains the raw `*mut ObjectHeader` address (`0` for `null`) of the managed `GcObject`
    /// held in `value`.
    #[inline]
    #[must_use]
    pub fn load_raw(&self, volatile: bool) -> u64 {
        let ordering = if volatile {
            Ordering::SeqCst
        } else {
            Ordering::Acquire
        };
        self.raw.load(ordering)
    }

    /// Writes a primitive raw 64-bit mirror value without acquiring any lock.
    ///
    /// Callers must only invoke this for non-reference static fields (`self.kind != Reference`).
    #[inline]
    pub fn store_primitive_raw(&self, bits: u64, volatile: bool) {
        debug_assert_ne!(self.kind, FlatFieldKind::Reference);
        let ordering = if volatile {
            Ordering::SeqCst
        } else {
            Ordering::Release
        };
        self.raw.store(bits, ordering);
    }

    /// Returns a pinned pointer to the 64-bit raw atomic cell for direct JIT `getstatic`/`putstatic`.
    #[inline]
    #[must_use]
    pub fn raw_cell_ptr(&self) -> *const AtomicU64 {
        &raw const self.raw
    }

    /// Returns the field's [`FlatFieldKind`].
    #[inline]
    #[must_use]
    pub const fn kind(&self) -> FlatFieldKind {
        self.kind
    }
}

/// Packed flat instance layout computed once when linking a class.
#[derive(Clone, Debug)]
pub struct InstanceLayout {
    pub fields: Box<[Arc<Field>]>,
    /// Byte offset from `ObjectHeader` start (`>= HEADER_SIZE`) for each field slot `0..fields.len()`.
    pub slot_offsets: Box<[u32]>,
    /// Flat inline storage kind for each field slot `0..fields.len()`.
    pub slot_kinds: Box<[FlatFieldKind]>,
    /// Byte offsets of all reference fields (including inherited ones) for enum-free GC tracing.
    pub ref_offsets: Box<[u32]>,
    /// Unpadded byte end of fields so subclasses pack right after their parent with zero offset drift.
    pub raw_instance_end: u32,
    /// Total 16-byte-aligned allocation size in bytes (including the 16-byte `ObjectHeader`).
    pub instance_size: u32,
    pub reference_kind: Option<ReferenceKind>,
    reference_fields: Option<Arc<ReferenceSlots>>,
    /// Byte offset of `java.lang.ref.Reference.referent` when `reference_kind.is_some()`.
    pub referent_byte_offset: Option<u32>,
    /// Whether this class or any non-`java/lang/Object` ancestor declares `finalize()V`.
    pub has_finalizer: bool,
}

/// Pack a class's declared fields starting at `start_offset`, preserving inherited offsets verbatim.
fn pack_class_fields(
    parent_layout: Option<&InstanceLayout>,
    declared_fields: &[Arc<Field>],
) -> (Vec<u32>, Vec<FlatFieldKind>, Vec<u32>, u32, u32) {
    let mut slot_offsets = parent_layout.map_or_else(Vec::new, |l| l.slot_offsets.to_vec());
    let mut slot_kinds = parent_layout.map_or_else(Vec::new, |l| l.slot_kinds.to_vec());
    let mut ref_offsets = parent_layout.map_or_else(Vec::new, |l| l.ref_offsets.to_vec());
    let mut cursor = parent_layout.map_or(HEADER_SIZE, |l| l.raw_instance_end as usize);

    let inherited = slot_offsets.len();
    slot_offsets.resize(inherited + declared_fields.len(), 0);
    let mut order: Vec<(usize, FlatFieldKind)> = declared_fields
        .iter()
        .enumerate()
        .map(|(i, f)| (i, FlatFieldKind::from_field_type(f.field_type())))
        .collect();
    for &(_, kind) in &order {
        slot_kinds.push(kind);
    }
    order.sort_by_key(|&(i, kind)| (kind.pack_order(), i));
    for (local_idx, kind) in order {
        let align = kind.byte_size();
        let offset = (cursor + align - 1) & !(align - 1);
        let offset_u32 = u32::try_from(offset).unwrap_or(u32::MAX);
        if let Some(slot) = slot_offsets.get_mut(inherited + local_idx) {
            *slot = offset_u32;
        }
        if kind == FlatFieldKind::Reference {
            ref_offsets.push(offset_u32);
        }
        cursor = offset + align;
    }
    let raw_end = u32::try_from(cursor).unwrap_or(u32::MAX);
    let instance_size = u32::try_from(align_granule(cursor.max(HEADER_SIZE))).unwrap_or(u32::MAX);
    (
        slot_offsets,
        slot_kinds,
        ref_offsets,
        raw_end,
        instance_size,
    )
}

#[derive(Debug)]
struct ReferenceSlots {
    referent: Option<usize>,
    discovered: Option<usize>,
    queue: Option<usize>,
}

/// Instance fields owned by java.lang.ref.Reference and accessed by the VM.
#[derive(Clone, Copy, Debug)]
pub enum JavaReferenceField {
    /// Conditional reference to the target.
    Referent,
    /// Link in the pending-reference chain.
    Discovered,
    /// Queue supplied to the Reference constructor.
    Queue,
}

impl JavaReferenceField {
    fn definition(self) -> (&'static str, &'static str) {
        match self {
            Self::Referent => ("referent", "java/lang/Object"),
            Self::Discovered => ("discovered", "java/lang/ref/Reference"),
            Self::Queue => ("queue", "java/lang/ref/ReferenceQueue"),
        }
    }

    fn declared_index(self, fields: &[Arc<Field>]) -> Option<usize> {
        let (name, target) = self.definition();
        fields.iter().position(|field| {
            field.name() == name
                && matches!(field.field_type(), FieldType::Object(t) if t == target)
        })
    }

    fn missing(self) -> crate::Error {
        FieldNotFound {
            class_name: "java/lang/ref/Reference".to_owned(),
            field_name: self.definition().0.to_owned(),
        }
    }
}

impl Class {
    /// Finalize the inherited instance layout after linking all ancestors and interfaces.
    /// Subsequent attempts to change the hierarchy are rejected; identical links are allowed.
    ///
    /// # Errors
    /// Returns an error if dependencies are not linked or a hierarchy lock is poisoned.
    pub fn finalize_field_layout(&self) -> Result<()> {
        // Use the same locks as the setters, so publishing and hierarchy mutation cannot race.
        let parent = self
            .parent
            .read()
            .map_err(|error| PoisonedLock(error.to_string()))?;
        let interfaces = self
            .interfaces
            .read()
            .map_err(|error| PoisonedLock(error.to_string()))?;
        if self.is_linked() {
            return Ok(());
        }
        if (self.class_file.super_class != 0 && parent.is_none())
            || interfaces.len() != self.class_file.interfaces.len()
            || interfaces.iter().any(|class| !class.is_linked())
        {
            return Err(InternalError(
                ["Incomplete links for ", self.name()].concat(),
            ));
        }
        let parent_layout = parent
            .as_ref()
            .map(|parent| {
                parent
                    .field_layout
                    .get()
                    .ok_or_else(|| InternalError(["Unlinked parent of ", self.name()].concat()))
            })
            .transpose()?;
        let mut fields = parent_layout.map_or_else(Vec::new, |layout| layout.fields.to_vec());
        fields.extend(self.object_fields.iter().cloned());
        let (slot_offsets, slot_kinds, ref_offsets, raw_instance_end, instance_size) =
            pack_class_fields(parent_layout, &self.object_fields);
        let reference_kind = self.declared_reference_kind().or_else(|| {
            let layout = parent_layout?;
            layout.reference_kind
        });
        // Resolve the declaring class once. A subclass may declare a strong field with
        // the same name and descriptor, while its inherited slot stays at the same offset.
        // Standalone synthetic reference classes without a `java/lang/ref/Reference` parent
        // also bind their own declared `referent`/`discovered`/`queue` fields.
        let parent_ref_fields = parent_layout.and_then(|layout| layout.reference_fields.clone());
        let reference_fields = if self.name() == "java/lang/ref/Reference"
            || (parent_ref_fields.is_none() && self.declared_reference_kind().is_some())
        {
            use JavaReferenceField::{Discovered, Queue, Referent};
            let inherited = fields.len() - self.object_fields.len();
            let slot = |member: JavaReferenceField| {
                member
                    .declared_index(&self.object_fields)
                    .map(|index| inherited + index)
            };
            Some(Arc::new(ReferenceSlots {
                referent: slot(Referent),
                discovered: slot(Discovered),
                queue: slot(Queue),
            }))
        } else {
            parent_ref_fields
        };
        let referent_byte_offset = reference_fields
            .as_deref()
            .and_then(|slots| slots.referent)
            .and_then(|slot| slot_offsets.get(slot).copied());
        let has_finalizer = parent_layout.is_some_and(|layout| layout.has_finalizer)
            || (self.name() != "java/lang/Object" && self.method("finalize", "()V").is_some());
        let _ = self.field_layout.set(InstanceLayout {
            fields: fields.into_boxed_slice(),
            slot_offsets: slot_offsets.into_boxed_slice(),
            slot_kinds: slot_kinds.into_boxed_slice(),
            ref_offsets: ref_offsets.into_boxed_slice(),
            raw_instance_end,
            instance_size,
            reference_kind,
            reference_fields,
            referent_byte_offset,
            has_finalizer,
        });
        Ok(())
    }

    /// Borrow the packed flat instance layout of a linked class, or compute it for unlinked classes.
    ///
    /// # Errors
    /// Returns an error if a hierarchy lock is poisoned.
    pub fn instance_layout(&self) -> Result<Cow<'_, InstanceLayout>> {
        if let Some(layout) = self.field_layout.get() {
            return Ok(Cow::Borrowed(layout));
        }
        // Build unlinked hierarchy from root down so field offsets still preserve superclass prefix.
        let mut chain = Vec::new();
        let mut cur = self.parent()?;
        while let Some(class) = cur {
            chain.push(class.clone());
            cur = class.parent()?;
        }
        chain.reverse();
        let mut fields = Vec::new();
        let mut layout: Option<InstanceLayout> = None;
        let mut ref_kind = None;
        let mut ref_fields: Option<Arc<ReferenceSlots>> = None;
        let mut has_finalizer = false;
        for ancestor in &chain {
            let (slot_offsets, slot_kinds, ref_offsets, raw_instance_end, instance_size) =
                pack_class_fields(layout.as_ref(), ancestor.object_fields());
            let inherited = fields.len();
            fields.extend(ancestor.object_fields().iter().cloned());
            if let Some(k) = ancestor.declared_reference_kind() {
                ref_kind = Some(k);
            }
            if ancestor.name() != "java/lang/Object" && ancestor.method("finalize", "()V").is_some()
            {
                has_finalizer = true;
            }
            if ancestor.name() == "java/lang/ref/Reference" {
                use JavaReferenceField::{Discovered, Queue, Referent};
                let slot = |member: JavaReferenceField| {
                    member
                        .declared_index(ancestor.object_fields())
                        .map(|index| inherited + index)
                };
                ref_fields = Some(Arc::new(ReferenceSlots {
                    referent: slot(Referent),
                    discovered: slot(Discovered),
                    queue: slot(Queue),
                }));
            }
            let referent_byte_offset = ref_fields
                .as_deref()
                .and_then(|s| s.referent)
                .and_then(|s| slot_offsets.get(s).copied());
            layout = Some(InstanceLayout {
                fields: fields.clone().into_boxed_slice(),
                slot_offsets: slot_offsets.into_boxed_slice(),
                slot_kinds: slot_kinds.into_boxed_slice(),
                ref_offsets: ref_offsets.into_boxed_slice(),
                raw_instance_end,
                instance_size,
                reference_kind: ref_kind,
                reference_fields: ref_fields.clone(),
                referent_byte_offset,
                has_finalizer,
            });
        }
        if self.name() != "java/lang/Object" && self.method("finalize", "()V").is_some() {
            has_finalizer = true;
        }
        let (slot_offsets, slot_kinds, ref_offsets, raw_instance_end, instance_size) =
            pack_class_fields(layout.as_ref(), &self.object_fields);
        let inherited = fields.len();
        fields.extend(self.object_fields.iter().cloned());
        if let Some(k) = self.declared_reference_kind() {
            ref_kind = Some(k);
        }
        if self.name() == "java/lang/ref/Reference"
            || (ref_fields.is_none() && self.declared_reference_kind().is_some())
        {
            use JavaReferenceField::{Discovered, Queue, Referent};
            let slot = |member: JavaReferenceField| {
                member
                    .declared_index(&self.object_fields)
                    .map(|index| inherited + index)
            };
            ref_fields = Some(Arc::new(ReferenceSlots {
                referent: slot(Referent),
                discovered: slot(Discovered),
                queue: slot(Queue),
            }));
        }
        let referent_byte_offset = ref_fields
            .as_deref()
            .and_then(|s| s.referent)
            .and_then(|s| slot_offsets.get(s).copied());
        Ok(Cow::Owned(InstanceLayout {
            fields: fields.into_boxed_slice(),
            slot_offsets: slot_offsets.into_boxed_slice(),
            slot_kinds: slot_kinds.into_boxed_slice(),
            ref_offsets: ref_offsets.into_boxed_slice(),
            raw_instance_end,
            instance_size,
            reference_kind: ref_kind,
            reference_fields: ref_fields,
            referent_byte_offset,
            has_finalizer,
        }))
    }

    /// Returns whether this linked class or an ancestor overrides `java/lang/Object.finalize()V`,
    /// or `None` if the class layout has not been linked yet.
    #[inline]
    #[must_use]
    pub fn has_finalizer_fast(&self) -> Option<bool> {
        self.field_layout.get().map(|layout| layout.has_finalizer)
    }

    /// Returns the total 16-byte-aligned allocation size in bytes for an instance of this class.
    ///
    /// # Errors
    /// Returns an error if a hierarchy lock is poisoned.
    #[inline]
    pub fn instance_size(&self) -> Result<usize> {
        if let Some(layout) = self.field_layout.get() {
            return Ok(layout.instance_size as usize);
        }
        Ok(self.instance_layout()?.instance_size as usize)
    }

    /// Returns `(byte_offset, field_kind)` for instance field slot `slot`.
    ///
    /// # Errors
    /// Returns an error if `slot` is out of range or a hierarchy lock is poisoned.
    #[inline]
    pub fn field_byte_offset(&self, slot: usize) -> Result<(u32, FlatFieldKind)> {
        let layout = self.instance_layout()?;
        let offset = *layout.slot_offsets.get(slot).ok_or_else(|| FieldNotFound {
            class_name: self.name().to_owned(),
            field_name: slot.to_string(),
        })?;
        let kind = *layout.slot_kinds.get(slot).ok_or_else(|| FieldNotFound {
            class_name: self.name().to_owned(),
            field_name: slot.to_string(),
        })?;
        Ok((offset, kind))
    }

    /// Returns true if this class subclasses `java.lang.ref.Reference`.
    ///
    /// # Errors
    /// Returns an error if a hierarchy lock is poisoned.
    #[inline]
    pub fn is_reference_class(&self) -> Result<bool> {
        if let Some(layout) = self.field_layout.get() {
            return Ok(layout.reference_kind.is_some());
        }
        Ok(self.instance_layout()?.reference_kind.is_some())
    }

    /// Returns the flat byte offset of `java.lang.ref.Reference.referent` if applicable.
    ///
    /// # Errors
    /// Returns an error if a hierarchy lock is poisoned.
    #[inline]
    pub fn referent_byte_offset(&self) -> Result<Option<u32>> {
        if let Some(layout) = self.field_layout.get() {
            return Ok(layout.referent_byte_offset);
        }
        Ok(self.instance_layout()?.referent_byte_offset)
    }

    /// Returns (and lazily registers) this class's lock-free `TypeTable` ID in `collector`.
    ///
    /// Primitive arrays use fixed constants `1..=8`; reference arrays and instance classes
    /// register once per `(Class, GarbageCollector)` pair with a 2-instruction single-VM cache.
    ///
    /// # Errors
    /// Returns an error if layout inspection fails.
    #[inline]
    pub fn gc_type_id(self: &Arc<Self>, collector: &GarbageCollector) -> Result<u32> {
        if self.is_array() {
            match self.name() {
                "[Z" => return Ok(TYPE_ID_BOOLEAN_ARRAY),
                "[B" => return Ok(TYPE_ID_BYTE_ARRAY),
                "[C" => return Ok(TYPE_ID_CHAR_ARRAY),
                "[S" => return Ok(TYPE_ID_SHORT_ARRAY),
                "[I" => return Ok(TYPE_ID_INT_ARRAY),
                "[J" => return Ok(TYPE_ID_LONG_ARRAY),
                "[F" => return Ok(TYPE_ID_FLOAT_ARRAY),
                "[D" => return Ok(TYPE_ID_DOUBLE_ARRAY),
                _ => {}
            }
        }
        let gc_addr = std::ptr::from_ref(collector) as usize;
        if self.cached_collector.load(Ordering::Acquire) == gc_addr {
            return Ok(self.cached_type_id.load(Ordering::Relaxed));
        }
        self.register_gc_type_id_slow(collector, gc_addr)
    }

    #[cold]
    fn register_gc_type_id_slow(
        self: &Arc<Self>,
        collector: &GarbageCollector,
        gc_addr: usize,
    ) -> Result<u32> {
        let map = self.extra_type_ids.get_or_init(|| Mutex::new(Vec::new()));
        let mut entries = map
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for &(addr, id) in entries.iter() {
            if addr == gc_addr {
                return Ok(id);
            }
        }
        let klass_token = Arc::as_ptr(self) as usize;
        let klass_owner: Arc<dyn std::any::Any + Send + Sync> = self.clone();
        let descriptor = if self.is_array() {
            TypeDescriptor {
                kind: FlatObjectKind::ReferenceArray,
                instance_size: u32::try_from(HEADER_SIZE).unwrap_or(16),
                ref_offsets: Box::new([]),
                reference_kind: None,
                referent_offset: 0,
                klass_token,
                klass_owner: Some(klass_owner),
            }
        } else {
            let layout = self.instance_layout()?;
            TypeDescriptor {
                kind: FlatObjectKind::Instance,
                instance_size: layout.instance_size,
                ref_offsets: layout.ref_offsets.clone(),
                reference_kind: layout.referent_byte_offset.and(layout.reference_kind),
                referent_offset: layout.referent_byte_offset.unwrap_or(0),
                klass_token,
                klass_owner: Some(klass_owner),
            }
        };
        let keep_alive_header = self
            .defining_loader_header_raw()
            .map_or(HeapRef::NULL, HeapRef::from_header);
        let id = collector.register_type_with_keep_alive(descriptor, keep_alive_header);
        collector.register_heap_owner(self);
        entries.push((gc_addr, id));
        if self.cached_collector.load(Ordering::Relaxed) == 0 {
            self.cached_type_id.store(id, Ordering::Relaxed);
            let _ = self.cached_collector.compare_exchange(
                0,
                gc_addr,
                Ordering::Release,
                Ordering::Relaxed,
            );
        }
        Ok(id)
    }

    /// Borrow the immutable layout of a linked class. Unlinked standalone classes retain the
    /// historical behavior of rebuilding their layout, allowing callers to finish their links.
    ///
    /// # Errors
    /// Returns an error if a hierarchy lock is poisoned.
    pub fn object_field_layout(&self) -> Result<Cow<'_, [Arc<Field>]>> {
        if let Some(fields) = self.field_layout.get() {
            return Ok(Cow::Borrowed(&fields.fields));
        }
        Ok(Cow::Owned(self.build_object_fields()?))
    }

    /// Return the slot declared by java.lang.ref.Reference in this linked class hierarchy.
    ///
    /// # Errors
    /// Returns an error for an unlinked receiver or a missing or mistyped declaration.
    pub fn java_reference_field_slot(&self, member: JavaReferenceField) -> Result<usize> {
        self.field_layout
            .get()
            .and_then(|layout| layout.reference_fields.as_deref())
            .and_then(|fields| match member {
                JavaReferenceField::Referent => fields.referent,
                JavaReferenceField::Discovered => fields.discovered,
                JavaReferenceField::Queue => fields.queue,
            })
            .ok_or_else(|| member.missing())
    }

    pub(crate) fn conditional_referent_slot(&self, fields: &[Arc<Field>]) -> Result<Option<usize>> {
        let member = JavaReferenceField::Referent;
        if let Some(layout) = self.field_layout.get() {
            if layout.reference_fields.is_some() {
                return self.java_reference_field_slot(member).map(Some);
            }
        } else {
            // Unlinked clients may have a mutable ancestor chain. Match the declaration
            // against this object's captured field metadata before using its slot.
            let mut ancestor = self.parent()?;
            while let Some(class) = ancestor {
                if class.name() == "java/lang/ref/Reference" {
                    let declared = member
                        .declared_index(&class.object_fields)
                        .and_then(|index| class.object_fields.get(index))
                        .ok_or_else(|| member.missing())?;
                    return fields
                        .iter()
                        .position(|field| Arc::ptr_eq(field, declared))
                        .map(Some)
                        .ok_or_else(|| member.missing());
                }
                ancestor = class.parent()?;
            }
        }
        // Standalone conditional classes can supply their own referent without a JDK base.
        Ok(member.declared_index(fields))
    }

    fn declared_reference_kind(&self) -> Option<ReferenceKind> {
        match self.name() {
            "java/lang/ref/SoftReference" => Some(ReferenceKind::Soft),
            "java/lang/ref/WeakReference" => Some(ReferenceKind::Weak),
            "java/lang/ref/FinalReference" => Some(ReferenceKind::Final),
            "java/lang/ref/PhantomReference"
                if self.class_file.version <= ristretto_classfile::JAVA_8 =>
            {
                Some(ReferenceKind::PhantomRetained)
            }
            "java/lang/ref/PhantomReference" => Some(ReferenceKind::Phantom),
            _ => None,
        }
    }

    pub(crate) fn reference_kind(self: &Arc<Self>) -> Result<Option<ReferenceKind>> {
        if let Some(layout) = self.field_layout.get() {
            return Ok(layout.reference_kind);
        }
        // Standalone classes can still change parent until their layout is published.
        let mut ancestor = Some(self.clone());
        while let Some(current) = ancestor {
            if let Some(kind) = current.declared_reference_kind() {
                return Ok(Some(kind));
            }
            ancestor = current.parent()?;
        }
        Ok(None)
    }

    /// Get the storage slot for an already resolved field in its declaring class.
    ///
    /// # Errors
    /// Returns an error if the field is missing from the layout.
    pub fn field_storage_slot(&self, field: &Arc<Field>) -> Result<usize> {
        let fields = if field.access_flags().contains(FieldAccessFlags::STATIC) {
            Cow::Borrowed(self.static_fields())
        } else {
            self.object_field_layout()?
        };
        fields
            .iter()
            .position(|candidate| Arc::ptr_eq(candidate, field))
            .ok_or_else(|| FieldNotFound {
                class_name: self.name().to_owned(),
                field_name: field.name().to_owned(),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GcObject;

    #[test]
    fn test_static_field_storage_weak_refs_and_clear() -> Result<()> {
        let gc = GarbageCollector::new();
        let obj1 = GcObject::try_new_primitive_array(&gc, &BaseType::Byte, 4)?;
        let obj2 = GcObject::try_new_primitive_array(&gc, &BaseType::Byte, 4)?;

        let weak_cell = StaticFieldStorage::new_with_weak(
            FlatFieldKind::Reference,
            Value::Object(Some(obj1.clone())),
            true,
        );
        assert!(!weak_cell.weak_header_raw().is_null());
        assert_eq!(
            *weak_cell
                .read()
                .map_err(|error| PoisonedLock(error.to_string()))?,
            Value::Object(Some(obj1))
        );
        {
            let mut guard = weak_cell
                .write()
                .map_err(|error| PoisonedLock(error.to_string()))?;
            *guard = Value::Object(Some(obj2.clone()));
        }
        assert_eq!(
            *weak_cell
                .read()
                .map_err(|error| PoisonedLock(error.to_string()))?,
            Value::Object(Some(obj2))
        );
        weak_cell.clear_reference();
        assert!(weak_cell.weak_header_raw().is_null());
        assert_eq!(
            *weak_cell
                .read()
                .map_err(|error| PoisonedLock(error.to_string()))?,
            Value::Object(None)
        );

        let prim_cell = StaticFieldStorage::new_with_weak(FlatFieldKind::Int, Value::Int(5), true);
        assert!(prim_cell.weak_header_raw().is_null());
        prim_cell.clear_reference();
        assert_eq!(
            *prim_cell
                .read()
                .map_err(|error| PoisonedLock(error.to_string()))?,
            Value::Int(5)
        );
        Ok(())
    }
}
