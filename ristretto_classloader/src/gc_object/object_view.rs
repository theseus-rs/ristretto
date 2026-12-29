//! Zero-lock view (`FlatObjectView`) over a flat Immix Java class instance.

use super::{
    FlatReference, GcObject, RawFieldValue, flat_read_field_ordered, flat_read_field_raw,
    flat_write_field_ordered, flat_write_field_raw, values_equal_with_visited,
};
use crate::Error::{FieldNotFound, InvalidValueType, ParseError};
use crate::class::FlatFieldKind;
use crate::field::FieldKey;
use crate::{Class, Field, Result, Value};
use ahash::AHashSet;
use portable_atomic::{AtomicI8, AtomicI16, AtomicI32, AtomicI64, AtomicU16};
use ristretto_classfile::JAVA_8;
use ristretto_gc::{GarbageCollector, HeapRef, ObjectHeader};
use std::fmt::{self, Debug, Display};
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::sync::Arc;
use std::sync::atomic::{AtomicPtr, Ordering};

/// Zero-lock view over a flat Immix-allocated Java class instance.
///
/// Implements the complete `Object` field/unboxing API directly over the packed inline fields
/// after the 16-byte `ObjectHeader` using JMM atomics and GC write barriers.
pub struct FlatObjectView<'a> {
    pub(super) header: *mut ObjectHeader,
    pub(super) gc: Arc<GarbageCollector>,
    pub(super) class: Arc<Class>,
    pub(super) _marker: PhantomData<&'a GcObject>,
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
    if std::ptr::eq(accessing_class, class.as_ref()) {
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
    // Each subclass retains its ancestor's field slots as a prefix. Resolve shadowed names
    // in the accessing class, then check that this object contains that exact declaration.
    let visible = accessing_class.object_field_layout()?;
    visible
        .iter()
        .enumerate()
        .rev()
        .find(|(_, field)| key.matches_field(field))
        .and_then(|(slot, field)| {
            object_fields
                .get(slot)
                .filter(|actual| Arc::ptr_eq(actual, field))
                .map(|_| slot)
        })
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
        self.value_at_slot_ordered(slot, Ordering::Relaxed)
    }

    /// Reads an already resolved instance slot directly from flat Immix memory with at least
    /// `ordering` memory ordering (upgraded to `Ordering::SeqCst` when the field is `volatile`).
    ///
    /// # Errors
    /// Returns an error if `slot` is out of bounds.
    pub fn value_at_slot_ordered(&self, slot: usize, ordering: Ordering) -> Result<Value> {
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
        let ord = if volatile { Ordering::SeqCst } else { ordering };
        // SAFETY: `self.header` is a live rooted instance with validated field at `byte_offset`.
        let raw = unsafe {
            flat_read_field_ordered(&self.gc, self.header, byte_offset, kind, ord, is_referent)
        };
        Ok(raw.into_value(&self.gc))
    }

    /// Writes an already resolved instance slot directly into flat Immix memory with barriers.
    ///
    /// # Errors
    /// Returns an error if `slot` is out of bounds or `value` has an incompatible type.
    pub fn set_value_at_slot(&mut self, slot: usize, value: Value) -> Result<()> {
        self.set_value_at_slot_ordered(slot, value, Ordering::Relaxed)
    }

    /// Writes an already resolved instance slot directly into flat Immix memory with barriers
    /// and at least `ordering` memory ordering (upgraded to `Ordering::SeqCst` for `volatile`
    /// fields).
    ///
    /// # Errors
    /// Returns an error if `slot` is out of bounds or `value` has an incompatible type.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "matches Object::set_value_at_slot signature"
    )]
    pub fn set_value_at_slot_ordered(
        &mut self,
        slot: usize,
        value: Value,
        ordering: Ordering,
    ) -> Result<()> {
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
        let ord = if volatile { Ordering::SeqCst } else { ordering };
        // SAFETY: `self.header` is a live rooted instance with validated field at `byte_offset`.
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Class;
    use ristretto_classfile::{
        BaseType, ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags, FieldType,
        Version,
    };
    use ristretto_gc::GarbageCollector;
    use std::collections::hash_map::DefaultHasher;

    fn make_class_with_fields(
        name: &str,
        version: Version,
        fields_spec: &[(&str, &str)],
    ) -> Result<Arc<Class>> {
        let mut pool = ConstantPool::new();
        let this_class = pool.add_class(name)?;
        let mut fields = Vec::with_capacity(fields_spec.len());
        for &(fname, fdesc) in fields_spec {
            let name_index = pool.add_utf8(fname)?;
            let descriptor_index = pool.add_utf8(fdesc)?;
            fields.push(Field {
                access_flags: FieldAccessFlags::PUBLIC,
                name_index,
                descriptor_index,
                field_type: FieldType::parse(fdesc)?,
                attributes: Vec::new(),
            });
        }
        let class = Class::from(
            None,
            ClassFile {
                version,
                access_flags: ClassAccessFlags::PUBLIC,
                constant_pool: pool,
                this_class,
                fields,
                ..Default::default()
            },
        )?;
        class.finalize_field_layout()?;
        Ok(class)
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "covers all FlatObjectView CAS, equality, hashing, string, and Display paths"
    )]
    fn test_object_view_cas_slots_equality_hash_and_display_errors() -> Result<()> {
        let gc = GarbageCollector::new();
        let all_fields_cls = make_class_with_fields(
            "AllFields",
            Version::Java21 { minor: 0 },
            &[
                ("z", "Z"),
                ("b", "B"),
                ("c", "C"),
                ("s", "S"),
                ("i", "I"),
                ("j", "J"),
                ("f", "F"),
                ("d", "D"),
                ("r", "Ljava/lang/Object;"),
            ],
        )?;
        let obj1 = GcObject::try_new_instance(&gc, &all_fields_cls)?;
        let obj2 = GcObject::try_new_instance(&gc, &all_fields_cls)?;
        let mut v1 = obj1.as_object_view()?;
        let v2 = obj2.as_object_view()?;

        assert!(!v1.header_ptr().is_null());
        assert!(v1.ptr_eq(&v1));
        assert!(!v1.ptr_eq(&v2));

        // Out-of-range slot errors on resolve_field, value_at_slot, set_value_at_slot,
        // referent_refers_to, and compare_exchange_ref_slot.
        assert!(v1.resolve_field(&all_fields_cls, 99).is_err());
        assert!(v1.value_at_slot(99).is_err());
        assert!(v1.set_value_at_slot(99, Value::Int(0)).is_err());
        assert!(
            v1.compare_exchange_ref_slot(99, &Value::Object(None), Value::Object(None))
                .is_err()
        );

        // compare_exchange_slot out-of-range expected values for boolean/byte/char/short.
        let (_, changed_z) = v1.compare_exchange_slot(0, &Value::Int(2), Value::Int(1))?;
        assert!(!changed_z);
        let (_, changed_b) = v1.compare_exchange_slot(1, &Value::Int(200), Value::Int(1))?;
        assert!(!changed_b);
        let (_, changed_c) = v1.compare_exchange_slot(2, &Value::Int(-1), Value::Int(65))?;
        assert!(!changed_c);
        let (_, changed_s) = v1.compare_exchange_slot(3, &Value::Int(40_000), Value::Int(1))?;
        assert!(!changed_s);

        // compare_exchange_int_slot across Int, Float, Short, Char, Byte, Boolean, and invalid Long/Ref.
        assert_eq!(v1.compare_exchange_int_slot(4, 0, 42, -1)?, 0);
        assert_eq!(v1.compare_exchange_int_slot(4, 99, 100, -1)?, 42);
        assert_eq!(v1.compare_exchange_int_slot(3, 0, 7, -1)?, 0);
        assert_eq!(v1.compare_exchange_int_slot(2, 0, 65, -1)?, 0);
        assert_eq!(v1.compare_exchange_int_slot(1, 0, 5, -1)?, 0);
        assert_eq!(v1.compare_exchange_int_slot(0, 0, 1, -1)?, 0);
        assert!(v1.compare_exchange_int_slot(5, 0, 1, -1).is_err());
        assert!(v1.compare_exchange_int_slot(8, 0, 1, -1).is_err());

        // compare_exchange_long_slot across Long, Double, and invalid Int.
        assert_eq!(v1.compare_exchange_long_slot(5, 0, 999)?, 0);
        assert_eq!(v1.compare_exchange_long_slot(5, 1, 2)?, 999);
        assert_eq!(v1.compare_exchange_long_slot(7, 0, 1234)?, 0);
        assert!(v1.compare_exchange_long_slot(4, 0, 1).is_err());

        // compare_exchange_ref_slot errors (non-ref slot, non-object replacement, non-object expected).
        assert!(
            v1.compare_exchange_ref_slot(4, &Value::Object(None), Value::Object(None))
                .is_err()
        );
        assert!(
            v1.compare_exchange_ref_slot(8, &Value::Object(None), Value::Int(1))
                .is_err()
        );
        let (_, changed_ref) =
            v1.compare_exchange_ref_slot(8, &Value::Int(1), Value::Object(None))?;
        assert!(!changed_ref);

        // Equality (same header, cyclic reference, different field value, different class) & Hash.
        assert_eq!(v1, v1);
        assert_ne!(v1, v2);
        let mut h = DefaultHasher::new();
        v1.hash(&mut h);
        // Self-cycle equality between two distinct instances pointing at themselves.
        let cycle_cls = make_class_with_fields(
            "CycleNode",
            Version::Java21 { minor: 0 },
            &[("next", "LCycleNode;")],
        )?;
        let c1 = GcObject::try_new_instance(&gc, &cycle_cls)?;
        let c2 = GcObject::try_new_instance(&gc, &cycle_cls)?;
        c1.as_object_view()?
            .set_value("next", Value::Object(Some(c1.clone())))?;
        c2.as_object_view()?
            .set_value("next", Value::Object(Some(c2.clone())))?;
        assert_eq!(c1.as_object_view()?, c2.as_object_view()?);
        assert_ne!(v1, c1.as_object_view()?);

        // Display error branches for all boxed wrapper classes lacking `value` / `name` fields,
        // plus invalid char surrogate and Java 8 / Java 21 wrong String backing arrays.
        for wrapper_name in [
            "java/lang/Boolean",
            "java/lang/Character",
            "java/lang/Byte",
            "java/lang/Short",
            "java/lang/Integer",
            "java/lang/Long",
            "java/lang/Float",
            "java/lang/Double",
            "java/lang/String",
            "java/lang/Class",
        ] {
            let empty_cls =
                make_class_with_fields(wrapper_name, Version::Java21 { minor: 0 }, &[])?;
            let inst = GcObject::try_new_instance(&gc, &empty_cls)?;
            let text = format!("{}", inst.as_object_view()?);
            assert_ne!(text, "");
        }

        // java/lang/Class with a `name` field set to non-String triggers inner Class Display error.
        let bad_class_cls = make_class_with_fields(
            "java/lang/Class",
            Version::Java21 { minor: 0 },
            &[("name", "I")],
        )?;
        let bad_class_inst = GcObject::try_new_instance(&gc, &bad_class_cls)?;
        assert!(format!("{}", bad_class_inst.as_object_view()?).starts_with("Class("));

        // Invalid surrogate in java/lang/Character::as_char.
        let char_cls = make_class_with_fields(
            "java/lang/Character",
            Version::Java21 { minor: 0 },
            &[("value", "C")],
        )?;
        let char_inst = GcObject::try_new_instance(&gc, &char_cls)?;
        char_inst
            .as_object_view()?
            .set_value("value", Value::Int(0xD800))?;
        assert!(char_inst.as_object_view()?.as_char().is_err());

        // String as_string error branches: non-object value, wrong array on Java 8 & Java 21.
        let int_arr = GcObject::try_new_primitive_array(&gc, &BaseType::Int, 2)?;
        for version in [Version::Java8 { minor: 0 }, Version::Java21 { minor: 0 }] {
            let str_cls = make_class_with_fields(
                "java/lang/String",
                version,
                &[("value", "Ljava/lang/Object;")],
            )?;
            let s_inst = GcObject::try_new_instance(&gc, &str_cls)?;
            // Null value -> Expected an object field value.
            assert!(s_inst.as_object_view()?.as_string().is_err());
            // IntArray value -> Expected char/byte array value.
            s_inst
                .as_object_view()?
                .set_value("value", Value::Object(Some(int_arr.clone())))?;
            assert!(s_inst.as_object_view()?.as_string().is_err());
        }

        // Non-object target in referent_refers_to returns Ok(false); matching/null/non-ref class paths.
        let ref_cls = make_class_with_fields(
            "java/lang/ref/Reference",
            Version::Java21 { minor: 0 },
            &[("referent", "Ljava/lang/Object;")],
        )?;
        let ref_inst = GcObject::try_new_instance(&gc, &ref_cls)?;
        let view = ref_inst.as_object_view()?;
        assert!(!view.referent_refers_to(&Value::Int(1))?);
        assert!(view.referent_refers_to(&Value::Object(None))?);
        assert!(view.value_at_slot_ordered(99, Ordering::Relaxed).is_err());
        assert!(
            ref_inst
                .as_object_view()?
                .set_value_at_slot_ordered(99, Value::Int(1), Ordering::Relaxed)
                .is_err()
        );
        // compare_exchange_ref_slot: OOB, non-object replacement, non-object expected, success & mismatch.
        assert!(
            view.compare_exchange_ref_slot(99, &Value::Object(None), Value::Object(None))
                .is_err()
        );
        assert!(
            view.compare_exchange_ref_slot(0, &Value::Object(None), Value::Int(1))
                .is_err()
        );
        let (_, non_obj_ok) =
            view.compare_exchange_ref_slot(0, &Value::Int(1), Value::Object(None))?;
        assert!(!non_obj_ok);
        let target_obj = GcObject::try_new_instance(&gc, &char_cls)?;
        let (_, cas_ok) = view.compare_exchange_ref_slot(
            0,
            &Value::Object(None),
            Value::Object(Some(target_obj.clone())),
        )?;
        assert!(cas_ok);
        assert!(view.referent_refers_to(&Value::Object(Some(target_obj.clone())))?);
        let (_, cas_fail) =
            view.compare_exchange_ref_slot(0, &Value::Object(None), Value::Object(None))?;
        assert!(!cas_fail);
        // Non-ref slot CAS error + non-Reference referent_refers_to error.
        let char_view = target_obj.as_object_view()?;
        assert!(char_view.referent_refers_to(&Value::Object(None)).is_err());
        assert!(
            char_view
                .compare_exchange_ref_slot(0, &Value::Object(None), Value::Object(None))
                .is_err()
        );

        // Out-of-range Byte/Short unboxing errors (using an Int field named `value`).
        let bad_byte_cls = make_class_with_fields(
            "java/lang/Byte",
            Version::Java21 { minor: 0 },
            &[("value", "I")],
        )?;
        let bad_byte = GcObject::try_new_instance(&gc, &bad_byte_cls)?;
        bad_byte
            .as_object_view()?
            .set_value("value", Value::Int(1000))?;
        assert!(bad_byte.as_object_view()?.as_i8().is_err());
        let bad_short_cls = make_class_with_fields(
            "java/lang/Short",
            Version::Java21 { minor: 0 },
            &[("value", "I")],
        )?;
        let bad_short = GcObject::try_new_instance(&gc, &bad_short_cls)?;
        bad_short
            .as_object_view()?
            .set_value("value", Value::Int(100_000))?;
        assert!(bad_short.as_object_view()?.as_i16().is_err());

        // Java 21 UTF-16 odd byte length + invalid UTF-16 + Java 8 CharArray valid/invalid.
        let str21_cls = make_class_with_fields(
            "java/lang/String",
            Version::Java21 { minor: 0 },
            &[("value", "[B"), ("coder", "B")],
        )?;
        let s21 = GcObject::try_new_instance(&gc, &str21_cls)?;
        let odd_bytes = GcObject::try_from_primitive_slice(
            &gc,
            ristretto_gc::TYPE_ID_BYTE_ARRAY,
            &[1i8, 2, 3],
        )?;
        s21.as_object_view()?
            .set_value("value", Value::Object(Some(odd_bytes)))?;
        s21.as_object_view()?.set_value("coder", Value::Int(1))?;
        assert!(s21.as_object_view()?.as_string().is_err());
        let bad_u16_bytes = 0xD800u16.to_ne_bytes().map(u8::cast_signed);
        let bad_u16_arr = GcObject::try_from_primitive_slice(
            &gc,
            ristretto_gc::TYPE_ID_BYTE_ARRAY,
            &bad_u16_bytes,
        )?;
        s21.as_object_view()?
            .set_value("value", Value::Object(Some(bad_u16_arr)))?;
        assert!(s21.as_object_view()?.as_string().is_err());

        let str8_cls = make_class_with_fields(
            "java/lang/String",
            Version::Java8 { minor: 0 },
            &[("value", "[C")],
        )?;
        let s8 = GcObject::try_new_instance(&gc, &str8_cls)?;
        let ok_chars = GcObject::try_from_primitive_slice(
            &gc,
            ristretto_gc::TYPE_ID_CHAR_ARRAY,
            &[u16::from(b'o'), u16::from(b'k')],
        )?;
        s8.as_object_view()?
            .set_value("value", Value::Object(Some(ok_chars)))?;
        assert_eq!(s8.as_object_view()?.as_string()?, "ok");
        let bad_chars = GcObject::try_from_primitive_slice(
            &gc,
            ristretto_gc::TYPE_ID_CHAR_ARRAY,
            &[0xD800u16],
        )?;
        s8.as_object_view()?
            .set_value("value", Value::Object(Some(bad_chars)))?;
        assert!(s8.as_object_view()?.as_string().is_err());

        // equal_with_visited: cyclic self-reference, different class names, different field values.
        let node_cls = make_class_with_fields(
            "CycleNode",
            Version::Java21 { minor: 0 },
            &[("next", "Ljava/lang/Object;"), ("v", "I")],
        )?;
        let n1 = GcObject::try_new_instance(&gc, &node_cls)?;
        let n2 = GcObject::try_new_instance(&gc, &node_cls)?;
        n1.as_object_view()?
            .set_value("next", Value::Object(Some(n1.clone())))?;
        n2.as_object_view()?
            .set_value("next", Value::Object(Some(n2.clone())))?;
        assert_eq!(n1.as_object_view()?, n2.as_object_view()?);
        n2.as_object_view()?.set_value("v", Value::Int(5))?;
        assert_ne!(n1.as_object_view()?, n2.as_object_view()?);
        assert_ne!(n1.as_object_view()?, target_obj.as_object_view()?);
        Ok(())
    }
}
