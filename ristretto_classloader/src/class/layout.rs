//! Flat Immix instance layout, static field storage, and GC type registration.

use super::Class;
use crate::Error::{FieldNotFound, InternalError, PoisonedLock};
use crate::{Field, GcObject, Result, Value};
use portable_atomic::AtomicU64;
use ristretto_classfile::{BaseType, FieldAccessFlags, FieldType};
use ristretto_gc::{
    FlatObjectKind, GarbageCollector, HEADER_SIZE, HeapRef, ObjectHeader, ReferenceKind,
    TYPE_ID_BOOLEAN_ARRAY, TYPE_ID_BYTE_ARRAY, TYPE_ID_CHAR_ARRAY, TYPE_ID_DOUBLE_ARRAY,
    TYPE_ID_FLOAT_ARRAY, TYPE_ID_INT_ARRAY, TYPE_ID_LONG_ARRAY, TYPE_ID_SHORT_ARRAY,
    TypeDescriptor, align_granule,
};
use std::borrow::Cow;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::Ordering;
use std::sync::{
    Arc, LockResult, Mutex, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard, Weak,
};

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
        Value::Object(Some(obj)) => obj.header_ptr().expose_provenance() as u64,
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

/// Lock-free mirrored storage for a single Java static field.
///
/// - Primitive static reads (`getstatic`) and writes (`putstatic`) operate directly on `raw`
///   without acquiring any lock, keeping JIT, interpreter, reflection, `Unsafe`, and `VarHandle`
///   100% coherent.
/// - Reference static reads (`getstatic`) from JIT load the raw `HeapRef` directly from `raw`.
///   Permanent/built-in classes keep a strong `Value::Object(Option<GcObject>)` root in `value`;
///   unloadable classes store only the raw header in `raw` and trace it conditionally during GC
///   marking while the declaring class mirror is reachable.
#[derive(Debug)]
pub struct StaticFieldStorage {
    raw: AtomicU64,
    kind: FlatFieldKind,
    unrooted: bool,
    collector: OnceLock<Weak<GarbageCollector>>,
    value: RwLock<Value>,
}

/// Read guard returned by [`StaticFieldStorage::read`].
#[derive(Debug)]
pub enum StaticFieldReadGuard<'a> {
    Inline(Value),
    Locked(RwLockReadGuard<'a, Value>),
}

impl Deref for StaticFieldReadGuard<'_> {
    type Target = Value;

    #[inline]
    fn deref(&self) -> &Value {
        match self {
            Self::Inline(v) => v,
            Self::Locked(g) => g,
        }
    }
}

/// Write guard returned by [`StaticFieldStorage::write`]; mirrors writes to `raw` on drop
/// while retaining the previous reference root until after `raw` has been updated.
#[derive(Debug)]
pub struct StaticFieldWriteGuard<'a> {
    raw: &'a AtomicU64,
    unrooted_ref: bool,
    collector: &'a OnceLock<Weak<GarbageCollector>>,
    guard: RwLockWriteGuard<'a, Value>,
    _old_root: Value,
}

impl Deref for StaticFieldWriteGuard<'_> {
    type Target = Value;

    #[inline]
    fn deref(&self) -> &Value {
        &self.guard
    }
}

impl DerefMut for StaticFieldWriteGuard<'_> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Value {
        &mut self.guard
    }
}

impl Drop for StaticFieldWriteGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        // Publish the updated value to `self.raw` with `SeqCst` BEFORE `self._old_root` drops
        // (unrooting the prior `GcObject` with SATB barrier), preventing any concurrent
        // lock-free JIT `getstatic` from observing a dangling or unmarked pointer.
        let encoded = encode_static_raw(&self.guard);
        if self.unrooted_ref {
            if let Value::Object(Some(obj)) = &*self.guard {
                let _ = self.collector.set(obj.collector());
                let header = obj.header_ptr();
                self.raw.store(encoded, Ordering::SeqCst);
                if let Some(gc) = self.collector.get().and_then(Weak::upgrade) {
                    gc.shade_flat_header(header);
                }
            } else {
                self.raw.store(0, Ordering::SeqCst);
            }
            // Drop the temporary rooted handle while keeping `raw` published for JIT & GC tracing.
            *self.guard = Value::Object(None);
        } else {
            self.raw.store(encoded, Ordering::SeqCst);
        }
    }
}

impl StaticFieldStorage {
    /// Creates a new strongly rooted mirrored static field storage cell.
    #[must_use]
    pub fn new(kind: FlatFieldKind, initial: Value) -> Self {
        let raw = AtomicU64::new(encode_static_raw(&initial));
        Self {
            raw,
            kind,
            unrooted: false,
            collector: OnceLock::new(),
            value: RwLock::new(initial),
        }
    }

    /// Creates a new unrooted static field storage cell for an unloadable class.
    #[must_use]
    pub fn new_unrooted(kind: FlatFieldKind, initial: Value) -> Self {
        let collector = OnceLock::new();
        let raw_bits = encode_static_raw(&initial);
        let initial_stored = if kind == FlatFieldKind::Reference {
            if let Value::Object(Some(obj)) = &initial {
                let _ = collector.set(obj.collector());
                if let Some(gc) = obj.collector().upgrade() {
                    gc.shade_flat_header(obj.header_ptr());
                }
            }
            Value::Object(None)
        } else {
            initial
        };
        Self {
            raw: AtomicU64::new(raw_bits),
            kind,
            unrooted: true,
            collector,
            value: RwLock::new(initial_stored),
        }
    }

    #[inline]
    fn materialize_unrooted_ref(&self) -> Value {
        let bits = self.raw.load(Ordering::Acquire);
        if bits == 0 {
            return Value::Object(None);
        }
        let Some(gc) = self.collector.get().and_then(Weak::upgrade) else {
            return Value::Object(None);
        };
        #[expect(
            clippy::cast_possible_truncation,
            reason = "header pointer width is at most 64 bits"
        )]
        let header: *mut ObjectHeader = std::ptr::with_exposed_provenance_mut(bits as usize);
        gc.shade_flat_header(header);
        Value::Object(Some(GcObject::from_live_header_rooted(&gc, header)))
    }

    /// Reads the current static field value with the specified memory [`Ordering`].
    ///
    /// Primitive static fields load directly from `self.raw` without locking. Reference static
    /// fields emit a `SeqCst` fence prior to reading when `Ordering::SeqCst` is requested so
    /// Dekker / Store-Buffering holds across `static volatile` fields.
    ///
    /// # Errors
    /// Returns a lock poison error if the backing reference lock was poisoned.
    #[inline]
    pub fn load_ordered(&self, ordering: Ordering) -> Result<Value> {
        let load_ord = match ordering {
            Ordering::SeqCst => Ordering::SeqCst,
            Ordering::Acquire | Ordering::AcqRel => Ordering::Acquire,
            _ => Ordering::Relaxed,
        };
        if self.kind != FlatFieldKind::Reference {
            let bits = self.raw.load(load_ord);
            return Ok(decode_static_primitive(self.kind, bits));
        }
        if matches!(load_ord, Ordering::SeqCst) {
            std::sync::atomic::fence(Ordering::SeqCst);
        }
        if self.unrooted {
            let _guard = self
                .value
                .read()
                .map_err(|error| PoisonedLock(error.to_string()))?;
            return Ok(self.materialize_unrooted_ref());
        }
        let guard = self
            .value
            .read()
            .map_err(|error| PoisonedLock(error.to_string()))?;
        Ok(guard.clone())
    }

    /// Writes `value` into this static field with the specified memory [`Ordering`].
    ///
    /// Primitive static fields store directly to `self.raw` without locking. Reference static
    /// fields update `self.raw` with `Ordering::SeqCst` while holding the backing write lock and
    /// keep the overwritten `GcObject` rooted until AFTER `self.raw` has been published, then drop
    /// it outside the lock so `GcObject::drop` runs the GC SATB pre-write barrier before unrooting.
    ///
    /// # Errors
    /// Returns a lock poison error if the backing reference lock was poisoned.
    #[inline]
    pub fn store_ordered(&self, value: Value, ordering: Ordering) -> Result<()> {
        let store_ord = match ordering {
            Ordering::SeqCst => Ordering::SeqCst,
            Ordering::Release | Ordering::AcqRel => Ordering::Release,
            _ => Ordering::Relaxed,
        };
        if self.kind != FlatFieldKind::Reference {
            self.raw.store(encode_static_raw(&value), store_ord);
            return Ok(());
        }
        let new_raw = encode_static_raw(&value);
        if self.unrooted {
            let old = {
                let mut guard = self
                    .value
                    .write()
                    .map_err(|error| PoisonedLock(error.to_string()))?;
                let old = self.materialize_unrooted_ref();
                if let Value::Object(Some(obj)) = &value {
                    let _ = self.collector.set(obj.collector());
                    let header = obj.header_ptr();
                    self.raw.store(new_raw, Ordering::SeqCst);
                    if let Some(gc) = self.collector.get().and_then(Weak::upgrade) {
                        gc.shade_flat_header(header);
                    }
                } else {
                    self.raw.store(0, Ordering::SeqCst);
                }
                *guard = Value::Object(None);
                old
            };
            drop(old);
            drop(value);
            return Ok(());
        }
        let old = {
            let mut guard = self
                .value
                .write()
                .map_err(|error| PoisonedLock(error.to_string()))?;
            let old = std::mem::replace(&mut *guard, value);
            // Publish `new_raw` with `SeqCst` BEFORE releasing the lock and BEFORE dropping `old`
            // so lock-free JIT `getstatic` readers never observe an unrooted pointer and Dekker
            // StoreLoad ordering holds for `static volatile` references.
            self.raw.store(new_raw, Ordering::SeqCst);
            old
        };
        drop(old);
        Ok(())
    }

    /// Performs an atomic compare-and-exchange on this static field with `Ordering::SeqCst`.
    ///
    /// Primitive static fields execute lock-free hardware CAS directly on `self.raw` so `Unsafe`
    /// and `VarHandle` CAS synchronize seamlessly with lock-free JIT `putstatic`/`getstatic`.
    /// Reference static fields update `self.raw` with `Ordering::SeqCst` before releasing the lock
    /// and return the overwritten rooted `Value` as the witness.
    ///
    /// # Errors
    /// Returns an error if `replacement` has an incompatible type or the reference lock is poisoned.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::too_many_lines,
        reason = "handles lock-free hardware CAS across all 8 primitive static kinds plus references"
    )]
    pub fn compare_exchange(&self, expected: &Value, replacement: Value) -> Result<(Value, bool)> {
        if self.kind != FlatFieldKind::Reference {
            let (exp_bits, rep_bits) = match self.kind {
                FlatFieldKind::Boolean => {
                    let new_val = i32::from((replacement.as_i32()? & 1) != 0);
                    let Value::Int(exp_i32) = *expected else {
                        let cur =
                            decode_static_primitive(self.kind, self.raw.load(Ordering::SeqCst));
                        return Ok((cur, false));
                    };
                    if exp_i32 != 0 && exp_i32 != 1 {
                        let cur =
                            decode_static_primitive(self.kind, self.raw.load(Ordering::SeqCst));
                        return Ok((cur, false));
                    }
                    (i64::from(exp_i32) as u64, i64::from(new_val) as u64)
                }
                FlatFieldKind::Byte => {
                    let new_val = replacement.as_i32()? as i8;
                    let Value::Int(exp_i32) = *expected else {
                        let cur =
                            decode_static_primitive(self.kind, self.raw.load(Ordering::SeqCst));
                        return Ok((cur, false));
                    };
                    let Ok(exp_val) = i8::try_from(exp_i32) else {
                        let cur =
                            decode_static_primitive(self.kind, self.raw.load(Ordering::SeqCst));
                        return Ok((cur, false));
                    };
                    (i64::from(exp_val) as u64, i64::from(new_val) as u64)
                }
                FlatFieldKind::Char => {
                    let new_val = replacement.as_i32()? as u16;
                    let Value::Int(exp_i32) = *expected else {
                        let cur =
                            decode_static_primitive(self.kind, self.raw.load(Ordering::SeqCst));
                        return Ok((cur, false));
                    };
                    let Ok(exp_val) = u16::try_from(exp_i32) else {
                        let cur =
                            decode_static_primitive(self.kind, self.raw.load(Ordering::SeqCst));
                        return Ok((cur, false));
                    };
                    (u64::from(exp_val), u64::from(new_val))
                }
                FlatFieldKind::Short => {
                    let new_val = replacement.as_i32()? as i16;
                    let Value::Int(exp_i32) = *expected else {
                        let cur =
                            decode_static_primitive(self.kind, self.raw.load(Ordering::SeqCst));
                        return Ok((cur, false));
                    };
                    let Ok(exp_val) = i16::try_from(exp_i32) else {
                        let cur =
                            decode_static_primitive(self.kind, self.raw.load(Ordering::SeqCst));
                        return Ok((cur, false));
                    };
                    (i64::from(exp_val) as u64, i64::from(new_val) as u64)
                }
                FlatFieldKind::Int => {
                    let new_val = replacement.as_i32()?;
                    let Value::Int(exp_val) = *expected else {
                        let cur =
                            decode_static_primitive(self.kind, self.raw.load(Ordering::SeqCst));
                        return Ok((cur, false));
                    };
                    (i64::from(exp_val) as u64, i64::from(new_val) as u64)
                }
                FlatFieldKind::Float => {
                    let new_bits = u64::from(replacement.as_f32()?.to_bits());
                    let Value::Float(exp_val) = *expected else {
                        let cur =
                            decode_static_primitive(self.kind, self.raw.load(Ordering::SeqCst));
                        return Ok((cur, false));
                    };
                    (u64::from(exp_val.to_bits()), new_bits)
                }
                FlatFieldKind::Long => {
                    let new_val = replacement.as_i64()?;
                    let Value::Long(exp_val) = *expected else {
                        let cur =
                            decode_static_primitive(self.kind, self.raw.load(Ordering::SeqCst));
                        return Ok((cur, false));
                    };
                    (exp_val as u64, new_val as u64)
                }
                FlatFieldKind::Double => {
                    let new_bits = replacement.as_f64()?.to_bits();
                    let Value::Double(exp_val) = *expected else {
                        let cur =
                            decode_static_primitive(self.kind, self.raw.load(Ordering::SeqCst));
                        return Ok((cur, false));
                    };
                    (exp_val.to_bits(), new_bits)
                }
                FlatFieldKind::Reference => {
                    return Err(crate::Error::InvalidValueType(
                        "Unexpected reference kind in primitive static CAS".to_owned(),
                    ));
                }
            };
            return match self.raw.compare_exchange(
                exp_bits,
                rep_bits,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(old) => Ok((decode_static_primitive(self.kind, old), true)),
                Err(old) => Ok((decode_static_primitive(self.kind, old), false)),
            };
        }
        std::sync::atomic::fence(Ordering::SeqCst);
        let mut guard = self
            .value
            .write()
            .map_err(|error| PoisonedLock(error.to_string()))?;
        if self.unrooted {
            let current = self.materialize_unrooted_ref();
            let matches = match (&current, expected) {
                (Value::Object(Some(a)), Value::Object(Some(b))) => a.ptr_eq(b),
                (Value::Object(None), Value::Object(None)) => true,
                _ => false,
            };
            if !matches {
                drop(guard);
                return Ok((current, false));
            }
            let new_raw = encode_static_raw(&replacement);
            if let Value::Object(Some(obj)) = &replacement {
                let _ = self.collector.set(obj.collector());
                let header = obj.header_ptr();
                self.raw.store(new_raw, Ordering::SeqCst);
                if let Some(gc) = self.collector.get().and_then(Weak::upgrade) {
                    gc.shade_flat_header(header);
                }
            } else {
                self.raw.store(0, Ordering::SeqCst);
            }
            *guard = Value::Object(None);
            drop(guard);
            drop(replacement);
            return Ok((current, true));
        }
        let matches = match (&*guard, expected) {
            (Value::Object(Some(a)), Value::Object(Some(b))) => a.ptr_eq(b),
            (Value::Object(None), Value::Object(None)) => true,
            _ => false,
        };
        if !matches {
            let current = guard.clone();
            drop(guard);
            return Ok((current, false));
        }
        let new_raw = encode_static_raw(&replacement);
        let old = std::mem::replace(&mut *guard, replacement);
        self.raw.store(new_raw, Ordering::SeqCst);
        drop(guard);
        Ok((old, true))
    }

    /// Lock-free hardware atomic CAS on a static `boolean`/`byte`/`char`/`short`/`int`/`float`
    /// field with bitmask `mask` (for `Unsafe.compareAndExchange{Byte,Short,Int}`).
    ///
    /// # Errors
    /// Returns an error if this static field is not an integer/float/subword kind.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "subword atomic CAS bit reinterpretation on 64-bit static cell"
    )]
    pub fn compare_exchange_int_masked(&self, expected: i32, new: i32, mask: i32) -> Result<i32> {
        if !matches!(
            self.kind,
            FlatFieldKind::Boolean
                | FlatFieldKind::Byte
                | FlatFieldKind::Char
                | FlatFieldKind::Short
                | FlatFieldKind::Int
                | FlatFieldKind::Float
        ) {
            return Err(crate::Error::InvalidValueType(format!(
                "Invalid integer atomic static field kind {:?}",
                self.kind
            )));
        }
        let mut cur = self.raw.load(Ordering::SeqCst);
        loop {
            let cur_i32 = cur as i32;
            if (cur_i32 & mask) != (expected & mask) {
                return Ok(cur_i32);
            }
            let next_i32 = (cur_i32 & !mask) | (new & mask);
            let next_bits = match self.kind {
                FlatFieldKind::Boolean => u64::from((next_i32 & 1) != 0),
                FlatFieldKind::Byte => i64::from(next_i32 as i8) as u64,
                FlatFieldKind::Char => u64::from(next_i32 as u16),
                FlatFieldKind::Short => i64::from(next_i32 as i16) as u64,
                FlatFieldKind::Int => i64::from(next_i32) as u64,
                FlatFieldKind::Float => u64::from(next_i32 as u32),
                _ => {
                    return Err(crate::Error::InvalidValueType(format!(
                        "Invalid integer atomic static field kind {:?}",
                        self.kind
                    )));
                }
            };
            match self
                .raw
                .compare_exchange_weak(cur, next_bits, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return Ok(cur_i32),
                Err(obs) => cur = obs,
            }
        }
    }

    /// Lock-free hardware atomic CAS on a static `long` or `double` field (for
    /// `Unsafe.compareAndExchangeLong`).
    ///
    /// # Errors
    /// Returns an error if this static field is not `Long` or `Double`.
    #[expect(
        clippy::cast_sign_loss,
        clippy::cast_possible_wrap,
        reason = "two's-complement bit preservation for 64-bit static CAS"
    )]
    pub fn compare_exchange_long(&self, expected: i64, new: i64) -> Result<i64> {
        if !matches!(self.kind, FlatFieldKind::Long | FlatFieldKind::Double) {
            return Err(crate::Error::InvalidValueType(format!(
                "Expected long/double static field, found {:?}",
                self.kind
            )));
        }
        match self.raw.compare_exchange(
            expected as u64,
            new as u64,
            Ordering::SeqCst,
            Ordering::SeqCst,
        ) {
            Ok(old) | Err(old) => Ok(old as i64),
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
            return Ok(StaticFieldReadGuard::Inline(decode_static_primitive(
                self.kind, bits,
            )));
        }
        if self.unrooted {
            return match self.value.read() {
                Ok(_guard) => Ok(StaticFieldReadGuard::Inline(
                    self.materialize_unrooted_ref(),
                )),
                Err(_poisoned) => Err(std::sync::PoisonError::new(StaticFieldReadGuard::Inline(
                    self.materialize_unrooted_ref(),
                ))),
            };
        }
        match self.value.read() {
            Ok(g) => Ok(StaticFieldReadGuard::Locked(g)),
            Err(e) => Err(std::sync::PoisonError::new(StaticFieldReadGuard::Locked(
                e.into_inner(),
            ))),
        }
    }

    /// Acquires exclusive mutable access to the static field, syncing the raw mirror on drop
    /// while retaining the previous reference root until after `raw` is updated.
    ///
    /// # Errors
    /// Returns a lock poison error if the backing lock was poisoned.
    #[inline]
    pub fn write(&self) -> LockResult<StaticFieldWriteGuard<'_>> {
        let unrooted_ref = self.unrooted && self.kind == FlatFieldKind::Reference;
        match self.value.write() {
            Ok(mut guard) => {
                let old_root = if self.kind != FlatFieldKind::Reference {
                    *guard = decode_static_primitive(self.kind, self.raw.load(Ordering::Acquire));
                    Value::Unused
                } else if unrooted_ref {
                    let materialized = self.materialize_unrooted_ref();
                    let old_root = materialized.clone();
                    *guard = materialized;
                    old_root
                } else {
                    guard.clone()
                };
                Ok(StaticFieldWriteGuard {
                    raw: &self.raw,
                    unrooted_ref,
                    collector: &self.collector,
                    guard,
                    _old_root: old_root,
                })
            }
            Err(e) => {
                let mut guard = e.into_inner();
                let old_root = if self.kind != FlatFieldKind::Reference {
                    *guard = decode_static_primitive(self.kind, self.raw.load(Ordering::Acquire));
                    Value::Unused
                } else if unrooted_ref {
                    let materialized = self.materialize_unrooted_ref();
                    let old_root = materialized.clone();
                    *guard = materialized;
                    old_root
                } else {
                    guard.clone()
                };
                Err(std::sync::PoisonError::new(StaticFieldWriteGuard {
                    raw: &self.raw,
                    unrooted_ref,
                    collector: &self.collector,
                    guard,
                    _old_root: old_root,
                }))
            }
        }
    }

    /// Returns the raw [`ObjectHeader`] pointer held by an unrooted reference static field for
    /// lock-free GC marking, or null for primitives, strongly rooted statics, or `null` values.
    #[inline]
    #[must_use]
    pub fn raw_header_for_gc(&self) -> *mut ObjectHeader {
        if !self.unrooted || self.kind != FlatFieldKind::Reference {
            return std::ptr::null_mut();
        }
        let bits = self.raw.load(Ordering::Acquire);
        if bits == 0 {
            std::ptr::null_mut()
        } else {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "header pointer width is at most 64 bits"
            )]
            std::ptr::with_exposed_provenance_mut(bits as usize)
        }
    }

    /// Clears a reference static field during class unloading or VM teardown without re-rooting any
    /// previously stored object.
    pub fn clear_for_unload(&self) {
        if self.kind != FlatFieldKind::Reference {
            return;
        }
        let mut guard = self
            .value
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.raw.store(0, Ordering::Release);
        *guard = Value::Object(None);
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

/// Immutable Cohen primary superclass display and flattened transitive superinterface table
/// frozen once when linking a [`Class`].
///
/// Stores raw `*const Class` addresses (`usize`) of superclasses and interfaces that are already
/// kept strongly alive by `Class::parent` and `Class::interfaces` for the entire lifetime of the
/// owning `Class`, enabling O(1) lock-free, zero-allocation subtype tests without `RwLock` or
/// `Arc` refcount churn.
#[derive(Clone, Debug, Default)]
pub struct SubtypeDisplay {
    /// Direct superclass retained by `Class::parent` (frozen on link for zero-lock borrowed access).
    pub direct_super: Option<Arc<Class>>,
    /// Primary superclass `*const Class` chain from `java/lang/Object` (index `0`) down to `self`
    /// (index `primary_supers.len() - 1`). Empty for interfaces.
    pub primary_supers: Box<[usize]>,
    /// Deduplicated transitive superinterfaces (`*const Class`) implemented by this class or any
    /// ancestor/superinterface (includes `self` when `self` is an interface).
    pub secondary_supers: Box<[usize]>,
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
    /// Whether this class or any non-`java/lang/Object` ancestor declares a non-empty `finalize()V`.
    pub has_finalizer: bool,
    /// Whether this class (or an ancestor/superinterface) implements `java/lang/Cloneable`.
    pub is_cloneable: bool,
}

impl InstanceLayout {
    /// Resolves a flat in-object byte offset (`>= HEADER_SIZE`) back to its logical field slot.
    #[inline]
    #[must_use]
    pub fn slot_for_byte_offset(&self, byte_offset: usize) -> Option<usize> {
        let target = u32::try_from(byte_offset).ok()?;
        self.slot_offsets.iter().position(|&off| off == target)
    }
}

/// Shared zero-field [`InstanceLayout`] reused by `java/lang/Object`, interfaces, and empty
/// root classes without per-class slice allocations.
static EMPTY_INSTANCE_LAYOUT: std::sync::LazyLock<Arc<InstanceLayout>> =
    std::sync::LazyLock::new(|| {
        Arc::new(InstanceLayout {
            fields: Box::new([]),
            slot_offsets: Box::new([]),
            slot_kinds: Box::new([]),
            ref_offsets: Box::new([]),
            raw_instance_end: u32::try_from(HEADER_SIZE).unwrap_or(16),
            instance_size: u32::try_from(align_granule(HEADER_SIZE)).unwrap_or(16),
            reference_kind: None,
            reference_fields: None,
            referent_byte_offset: None,
            has_finalizer: false,
            is_cloneable: false,
        })
    });

/// Pack a class's declared fields starting at `start_offset`, preserving inherited offsets verbatim.
fn pack_class_fields(
    parent_layout: Option<&InstanceLayout>,
    declared_fields: &[Arc<Field>],
) -> (Vec<u32>, Vec<FlatFieldKind>, Vec<u32>, u32, u32) {
    let inherited = parent_layout.map_or(0, |l| l.slot_offsets.len());
    let total = inherited + declared_fields.len();
    let mut slot_offsets = Vec::with_capacity(total);
    let mut slot_kinds = Vec::with_capacity(total);
    let mut ref_offsets = parent_layout.map_or_else(Vec::new, |l| l.ref_offsets.to_vec());
    if let Some(layout) = parent_layout {
        slot_offsets.extend_from_slice(&layout.slot_offsets);
        slot_kinds.extend_from_slice(&layout.slot_kinds);
    }
    let mut cursor = parent_layout.map_or(HEADER_SIZE, |l| l.raw_instance_end as usize);

    if declared_fields.len() == 1 {
        if let Some(field) = declared_fields.first() {
            let kind = FlatFieldKind::from_field_type(field.field_type());
            let align = kind.byte_size();
            let offset = (cursor + align - 1) & !(align - 1);
            let offset_u32 = u32::try_from(offset).unwrap_or(u32::MAX);
            slot_offsets.push(offset_u32);
            slot_kinds.push(kind);
            if kind == FlatFieldKind::Reference {
                ref_offsets.push(offset_u32);
            }
            cursor = offset + align;
        }
    } else if !declared_fields.is_empty() {
        slot_offsets.resize(total, 0);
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
    #[expect(
        clippy::too_many_lines,
        reason = "layout finalization computes packed field offsets, reference slots, and Bloom filters"
    )]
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
        let parent_layout_arc = parent
            .as_ref()
            .map(|parent| {
                parent
                    .field_layout
                    .get()
                    .ok_or_else(|| InternalError(["Unlinked parent of ", self.name()].concat()))
            })
            .transpose()?;
        let parent_bloom = parent
            .as_ref()
            .map_or(0, |p| p.inherited_final_methods_bloom());
        self.inherited_final_methods_bloom
            .store(parent_bloom | self.final_methods_bloom, Ordering::Release);
        let is_magic = parent.as_ref().is_some_and(|p| {
            matches!(
                p.name(),
                "sun/reflect/MagicAccessorImpl" | "jdk/internal/reflect/MagicAccessorImpl"
            ) || p.is_magic_accessor()
        });
        self.magic_accessor
            .store(if is_magic { 2 } else { 1 }, Ordering::Release);

        let parent_has_finalizer = parent_layout_arc.is_some_and(|layout| layout.has_finalizer);
        let has_finalizer = if self.declares_finalizer {
            true
        } else if parent_has_finalizer && self.declares_empty_finalizer() {
            // A subclass overriding a finalizable parent with an empty `finalize() {}`
            // suppresses finalization for instances of this subclass.
            false
        } else {
            parent_has_finalizer
        };

        let is_cloneable = self.name() == "java/lang/Cloneable"
            || parent_layout_arc.is_some_and(|layout| layout.is_cloneable)
            || interfaces.iter().any(|iface| {
                iface
                    .field_layout
                    .get()
                    .is_some_and(|layout| layout.is_cloneable)
            });

        let _ = self.subtype_display.set(Box::new(
            self.build_subtype_display(parent.as_ref(), &interfaces),
        ));

        // Zero-copy layout sharing for interfaces and field-less subclasses whose metadata matches
        // their parent verbatim.
        if self.object_fields.is_empty()
            && self.declared_reference_kind().is_none()
            && self.name() != "java/lang/ref/Reference"
        {
            match parent_layout_arc {
                Some(parent_arc)
                    if parent_arc.has_finalizer == has_finalizer
                        && parent_arc.is_cloneable == is_cloneable =>
                {
                    let _ = self.field_layout.set(Arc::clone(parent_arc));
                    return Ok(());
                }
                None if !has_finalizer && !is_cloneable => {
                    let _ = self.field_layout.set(Arc::clone(&EMPTY_INSTANCE_LAYOUT));
                    return Ok(());
                }
                _ => {}
            }
        }

        let parent_layout = parent_layout_arc.map(Arc::as_ref);
        let mut fields = Vec::with_capacity(
            parent_layout.map_or(0, |l| l.fields.len()) + self.object_fields.len(),
        );
        if let Some(layout) = parent_layout {
            fields.extend(layout.fields.iter().cloned());
        }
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
        let _ = self.field_layout.set(Arc::new(InstanceLayout {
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
            is_cloneable,
        }));
        Ok(())
    }

    fn build_subtype_display(
        &self,
        parent: Option<&Arc<Self>>,
        interfaces: &[Arc<Self>],
    ) -> SubtypeDisplay {
        let self_ptr = std::ptr::from_ref(self) as usize;
        let parent_display = parent.and_then(|p| p.subtype_display.get());
        let primary_supers: Box<[usize]> = if self.is_interface() {
            Box::new([])
        } else {
            let mut primary = parent_display.map_or_default(|d| d.primary_supers.to_vec());
            primary.push(self_ptr);
            primary.into_boxed_slice()
        };
        let mut secondary: Vec<usize> =
            parent_display.map_or_default(|d| d.secondary_supers.to_vec());
        if self.is_interface() && !secondary.contains(&self_ptr) {
            secondary.push(self_ptr);
        }
        for iface in interfaces {
            if let Some(iface_display) = iface.subtype_display.get() {
                for &ptr in &iface_display.secondary_supers {
                    if !secondary.contains(&ptr) {
                        secondary.push(ptr);
                    }
                }
            } else {
                let ptr = Arc::as_ptr(iface) as usize;
                if !secondary.contains(&ptr) {
                    secondary.push(ptr);
                }
            }
        }
        SubtypeDisplay {
            direct_super: parent.cloned(),
            primary_supers,
            secondary_supers: secondary.into_boxed_slice(),
        }
    }

    fn implements_cloneable_interface(&self) -> bool {
        let mut stack = Vec::new();
        if self.name() == "java/lang/Cloneable" {
            return true;
        }
        if let Ok(ifaces) = self.interfaces() {
            stack.extend(ifaces);
        }
        while let Some(iface) = stack.pop() {
            if iface.name() == "java/lang/Cloneable"
                || iface.field_layout.get().is_some_and(|l| l.is_cloneable)
            {
                return true;
            }
            if let Ok(parents) = iface.interfaces() {
                stack.extend(parents);
            }
        }
        false
    }

    fn reference_slots_for(object_fields: &[Arc<Field>], inherited: usize) -> Arc<ReferenceSlots> {
        use JavaReferenceField::{Discovered, Queue, Referent};
        let slot = |member: JavaReferenceField| {
            member
                .declared_index(object_fields)
                .map(|index| inherited + index)
        };
        Arc::new(ReferenceSlots {
            referent: slot(Referent),
            discovered: slot(Discovered),
            queue: slot(Queue),
        })
    }

    /// Borrow the packed flat instance layout of a linked class, or compute it for unlinked classes.
    ///
    /// # Errors
    /// Returns an error if a hierarchy lock is poisoned.
    pub fn instance_layout(&self) -> Result<Cow<'_, InstanceLayout>> {
        if let Some(layout) = self.field_layout.get() {
            return Ok(Cow::Borrowed(layout.as_ref()));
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
        let mut is_cloneable = false;
        for ancestor in &chain {
            let (slot_offsets, slot_kinds, ref_offsets, raw_instance_end, instance_size) =
                pack_class_fields(layout.as_ref(), ancestor.object_fields());
            let inherited = fields.len();
            fields.extend(ancestor.object_fields().iter().cloned());
            if let Some(k) = ancestor.declared_reference_kind() {
                ref_kind = Some(k);
            }
            if let Some(overrides) = ancestor.finalizer_override() {
                has_finalizer = overrides;
            }
            if !is_cloneable {
                is_cloneable = ancestor.implements_cloneable_interface();
            }
            if ancestor.name() == "java/lang/ref/Reference" {
                ref_fields = Some(Self::reference_slots_for(
                    ancestor.object_fields(),
                    inherited,
                ));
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
                is_cloneable,
            });
        }
        if let Some(overrides) = self.finalizer_override() {
            has_finalizer = overrides;
        }
        if !is_cloneable {
            is_cloneable = self.implements_cloneable_interface();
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
            ref_fields = Some(Self::reference_slots_for(&self.object_fields, inherited));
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
            is_cloneable,
        }))
    }

    /// Returns this linked non-interface, non-array class's primary superclass depth (`0` =
    /// `java/lang/Object`, `1` = direct subclass, ...) if `< FAST_PRIMARY_DISPLAY_DEPTH`.
    #[inline]
    #[must_use]
    pub fn primary_depth_fast(&self) -> Option<u8> {
        if self.is_interface() || self.is_array() || self.is_primitive() {
            return None;
        }
        let len = self.subtype_display.get()?.primary_supers.len();
        let depth = len.checked_sub(1)?;
        (depth < ristretto_gc::FAST_PRIMARY_DISPLAY_DEPTH)
            .then(|| u8::try_from(depth).ok())
            .flatten()
    }

    /// Lock-free borrowed direct superclass reference for a linked non-interface class
    /// (`Some(None)` for `java/lang/Object`, `None` if unlinked or an interface).
    #[inline]
    #[must_use]
    pub fn superclass_ref_fast(&self) -> Option<Option<&Self>> {
        if self.is_interface() || self.is_primitive() {
            return Some(None);
        }
        Some(self.subtype_display.get()?.direct_super.as_deref())
    }

    /// Lock-free, zero-allocation O(1)/flat-slice assignability test for two linked, non-array
    /// classes (`self` = target, `source` = candidate).
    ///
    /// Returns `Some(bool)` whenever both classes are linked non-array non-primitive classes (or
    /// trivial identity/`Object`/primitive cases), and `None` when array logic or unlinked fallback
    /// is required.
    #[inline]
    #[must_use]
    pub fn is_assignable_from_linked_non_array(&self, source: &Self) -> Option<bool> {
        if std::ptr::eq(self, source) {
            return Some(true);
        }
        if self.is_primitive() || source.is_primitive() {
            return Some(
                self.is_primitive() && source.is_primitive() && self.name() == source.name(),
            );
        }
        if self.name() == "java/lang/Object" {
            return Some(true);
        }
        if self.is_array() || source.is_array() {
            return None;
        }
        let target_display = self.subtype_display.get()?;
        let source_display = source.subtype_display.get()?;
        let target_ptr = std::ptr::from_ref(self) as usize;
        if self.is_interface() {
            return Some(source_display.secondary_supers.contains(&target_ptr));
        }
        let depth = target_display.primary_supers.len().checked_sub(1)?;
        Some(source_display.primary_supers.get(depth).copied() == Some(target_ptr))
    }

    /// Returns `Some(true)` if this class declares a non-empty instance `finalize()V`,
    /// `Some(false)` if it declares an empty instance `finalize()V` (suppressing any inherited
    /// finalizer), or `None` if it does not declare `finalize()V` (or is `java/lang/Object`).
    fn finalizer_override(&self) -> Option<bool> {
        if self.name() == "java/lang/Object" {
            return None;
        }
        let method = self.method("finalize", "()V")?;
        (!method.is_static() && !method.is_private()).then(|| !method.is_empty_void_return())
    }

    fn declares_empty_finalizer(&self) -> bool {
        self.finalizer_override() == Some(false)
    }

    /// Returns whether this linked class or an ancestor overrides `java/lang/Object.finalize()V`
    /// with a non-empty body, or `None` if the class layout has not been linked yet.
    #[inline]
    #[must_use]
    pub fn has_finalizer_fast(&self) -> Option<bool> {
        self.field_layout.get().map(|layout| layout.has_finalizer)
    }

    /// Returns whether this linked class implements `java/lang/Cloneable`,
    /// or `None` if the class layout has not been linked yet.
    #[inline]
    #[must_use]
    pub fn is_cloneable_fast(&self) -> Option<bool> {
        self.field_layout.get().map(|layout| layout.is_cloneable)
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

    /// Zero-allocation lookup of `(byte_offset, field_kind)` for an instance field by name on a
    /// linked class (searching from most-derived class upward to match JVMS field shadowing).
    #[inline]
    #[must_use]
    pub fn instance_field_offset_fast(&self, name: &str) -> Option<(u32, FlatFieldKind)> {
        let layout = self.field_layout.get()?;
        let slot = layout.fields.iter().rposition(|f| f.name() == name)?;
        Some((
            *layout.slot_offsets.get(slot)?,
            *layout.slot_kinds.get(slot)?,
        ))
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

    /// Freezes `self` and every currently attached ancestor superclass so subsequent `set_parent`
    /// calls cannot alter inherited field offsets or reference maps behind an already-registered
    /// GC `TypeDescriptor`.
    fn freeze_hierarchy_for_gc_type(&self) -> Result<()> {
        self.layout_frozen.store(true, Ordering::Release);
        let mut cur = self.parent()?;
        while let Some(ancestor) = cur {
            ancestor.layout_frozen.store(true, Ordering::Release);
            cur = ancestor.parent()?;
        }
        Ok(())
    }

    #[cold]
    fn register_gc_type_id_slow(
        self: &Arc<Self>,
        collector: &GarbageCollector,
        gc_addr: usize,
    ) -> Result<u32> {
        // Resolve ancestor `type_id`s BEFORE locking `self.extra_type_ids` so lock order is
        // acyclic and `fast_primary_displays[id]` is populated before `id` is returned.
        let mut parent_tids = Vec::new();
        if !self.is_array() && !self.is_interface() {
            let mut chain = Vec::new();
            let mut cur = self.parent()?;
            while let Some(parent) = cur {
                chain.push(parent.clone());
                cur = parent.parent()?;
            }
            chain.reverse();
            for ancestor in chain.iter().take(ristretto_gc::FAST_PRIMARY_DISPLAY_DEPTH) {
                parent_tids.push(ancestor.gc_type_id(collector)?);
            }
        }
        let map = self
            .extra_type_ids
            .get_or_init(|| Box::new(Mutex::new(Vec::new())));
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
            if !self.is_linked() {
                self.freeze_hierarchy_for_gc_type()?;
            }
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
        let id = collector.register_type(descriptor);
        if !self.is_array() && !self.is_interface() {
            let mut display = [0u32; ristretto_gc::FAST_PRIMARY_DISPLAY_DEPTH];
            for (slot, &tid) in display.iter_mut().zip(parent_tids.iter()) {
                *slot = tid;
            }
            if let Some(slot) = display.get_mut(parent_tids.len()) {
                *slot = id;
            }
            collector.types().set_primary_display(id, &display);
        }
        let cached_mirror = self.mirror_header.load(Ordering::Acquire);
        if !cached_mirror.is_null() {
            collector.types().set_fast_class_mirror(id, cached_mirror);
            crate::gc_object::stamp_class_mirror_target_type_id(collector, cached_mirror, id);
        }
        if self.unloadable {
            let (mirror, base) = self.type_table_mirrors();
            collector.set_type_unloadable_mirrors(id, mirror, base);
        } else {
            collector.register_heap_owner(self);
        }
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

    /// Computes `(mirror_header, base_or_loader_header)` to store in the GC `TypeTable` entry
    /// so any live instance or array of this unloadable class marks its defining class mirror
    /// and/or defining `ClassLoader`.
    pub(super) fn type_table_mirrors(&self) -> (*mut ObjectHeader, *mut ObjectHeader) {
        let mirror = self.mirror_header.load(Ordering::Acquire);
        let base_or_loader = if let Some(base) = &self.array_base_class {
            let base_mirror = base.mirror_header.load(Ordering::Acquire);
            if !base_mirror.is_null() {
                base_mirror
            } else if !self.weak_hidden {
                self.class_loader
                    .as_ref()
                    .and_then(Weak::upgrade)
                    .map_or(std::ptr::null_mut(), |loader| loader.object_header_raw())
            } else {
                std::ptr::null_mut()
            }
        } else if !self.weak_hidden {
            self.class_loader
                .as_ref()
                .and_then(Weak::upgrade)
                .map_or(std::ptr::null_mut(), |loader| loader.object_header_raw())
        } else {
            std::ptr::null_mut()
        };
        (mirror, base_or_loader)
    }

    /// Returns this class's already-registered `TypeTable` ID in `collector`, if any (without
    /// allocating a new ID).
    #[must_use]
    pub fn registered_type_id(&self, collector: &GarbageCollector) -> Option<u32> {
        let gc_addr = std::ptr::from_ref(collector) as usize;
        if self.cached_collector.load(Ordering::Acquire) == gc_addr {
            let id = self.cached_type_id.load(Ordering::Relaxed);
            if id != 0 {
                return Some(id);
            }
        }
        if let Some(map) = self.extra_type_ids.get() {
            let entries = map
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for &(addr, id) in entries.iter() {
                if addr == gc_addr {
                    return Some(id);
                }
            }
        }
        None
    }

    /// Updates `collector`'s `TypeTable` mirror pointers (both the flat `Object.getClass()` fast
    /// table and unloadable-class GC reachability entries) after this class's `java.lang.Class`
    /// mirror or defining loader is attached.
    pub fn sync_type_table_mirrors(&self, collector: &GarbageCollector) {
        let mirror = self.mirror_header.load(Ordering::Acquire);
        let type_id = self
            .registered_type_id(collector)
            .or_else(|| match self.name() {
                "[Z" => Some(TYPE_ID_BOOLEAN_ARRAY),
                "[B" => Some(TYPE_ID_BYTE_ARRAY),
                "[C" => Some(TYPE_ID_CHAR_ARRAY),
                "[S" => Some(TYPE_ID_SHORT_ARRAY),
                "[I" => Some(TYPE_ID_INT_ARRAY),
                "[J" => Some(TYPE_ID_LONG_ARRAY),
                "[F" => Some(TYPE_ID_FLOAT_ARRAY),
                "[D" => Some(TYPE_ID_DOUBLE_ARRAY),
                _ => None,
            });
        if let Some(id) = type_id {
            collector.types().set_fast_class_mirror(id, mirror);
            crate::gc_object::stamp_class_mirror_target_type_id(collector, mirror, id);
            if self.unloadable {
                let (_, base) = self.type_table_mirrors();
                collector.set_type_unloadable_mirrors(id, mirror, base);
            }
        }
    }

    /// Clears the cached `TypeTable` registration for `collector` when unloading this class.
    pub fn clear_registered_type_id(&self, collector: &GarbageCollector) {
        let gc_addr = std::ptr::from_ref(collector) as usize;
        if self.cached_collector.load(Ordering::Acquire) == gc_addr {
            self.cached_type_id.store(0, Ordering::Relaxed);
            self.cached_collector.store(0, Ordering::Release);
        }
        if let Some(map) = self.extra_type_ids.get() {
            let mut entries = map
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            entries.retain(|&(addr, _)| addr != gc_addr);
        }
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

    /// Returns the flat in-object byte offset (`>= HEADER_SIZE`) of an already resolved instance
    /// field for `Unsafe.objectFieldOffset` and `MethodHandleNatives.objectFieldOffset`.
    ///
    /// # Errors
    /// Returns an error if the field is static or missing from the instance layout.
    pub fn field_byte_offset_for(&self, field: &Arc<Field>) -> Result<usize> {
        let slot = self.field_storage_slot(field)?;
        let (byte_offset, _) = self.field_byte_offset(slot)?;
        Ok(byte_offset as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool};

    fn dummy_class(name: &str) -> Result<Arc<Class>> {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class(name)?;
        Class::from(
            None,
            ClassFile {
                constant_pool: pool,
                access_flags: ClassAccessFlags::PUBLIC,
                this_class,
                ..Default::default()
            },
        )
    }

    #[test]
    fn test_unrooted_static_field_storage_ordered_and_cas() -> Result<()> {
        let gc = GarbageCollector::new();
        let obj1 = GcObject::try_new_primitive_array(&gc, &BaseType::Byte, 4)?;
        let obj2 = GcObject::try_new_primitive_array(&gc, &BaseType::Byte, 4)?;
        let cell = StaticFieldStorage::new_unrooted(
            FlatFieldKind::Reference,
            Value::Object(Some(obj1.clone())),
        );
        cell.store_ordered(Value::Object(Some(obj1.clone())), Ordering::SeqCst)?;
        assert_eq!(
            cell.load_ordered(Ordering::SeqCst)?,
            Value::Object(Some(obj1.clone()))
        );
        let (prev, swapped) =
            cell.compare_exchange(&Value::Object(None), Value::Object(Some(obj2.clone())))?;
        assert!(!swapped);
        assert_eq!(prev, Value::Object(Some(obj1.clone())));
        let (prev, swapped) = cell.compare_exchange(
            &Value::Object(Some(obj1.clone())),
            Value::Object(Some(obj2.clone())),
        )?;
        assert!(swapped);
        assert_eq!(prev, Value::Object(Some(obj1)));
        assert_eq!(
            cell.load_ordered(Ordering::Acquire)?,
            Value::Object(Some(obj2.clone()))
        );
        cell.store_ordered(Value::Object(None), Ordering::SeqCst)?;
        assert!(cell.raw_header_for_gc().is_null());
        cell.store_ordered(Value::Object(Some(obj2.clone())), Ordering::SeqCst)?;
        let (prev, swapped) =
            cell.compare_exchange(&Value::Object(Some(obj2.clone())), Value::Object(None))?;
        assert!(swapped);
        assert_eq!(prev, Value::Object(Some(obj2)));
        assert!(cell.raw_header_for_gc().is_null());
        Ok(())
    }

    #[tokio::test]
    async fn test_unrooted_static_field_storage_and_multi_gc_type_ids() -> Result<()> {
        let gc1 = GarbageCollector::new();
        let gc2 = GarbageCollector::new();
        let obj1 = GcObject::try_new_primitive_array(&gc1, &BaseType::Byte, 4)?;
        let obj2 = GcObject::try_new_primitive_array(&gc1, &BaseType::Byte, 4)?;

        let cell = StaticFieldStorage::new_unrooted(
            FlatFieldKind::Reference,
            Value::Object(Some(obj1.clone())),
        );
        assert!(!cell.raw_header_for_gc().is_null());
        assert_eq!(*cell.read().expect("read"), Value::Object(Some(obj1)));
        {
            let mut guard = cell.write().expect("write");
            *guard = Value::Object(Some(obj2.clone()));
        }
        assert_eq!(*cell.read().expect("read"), Value::Object(Some(obj2)));
        {
            let mut guard = cell.write().expect("write");
            *guard = Value::Object(None);
        }
        assert!(cell.raw_header_for_gc().is_null());

        // Exercise primary `cached_collector` AND overflow `extra_type_ids` registration/clear.
        let cls = dummy_class("MultiGcType")?;
        assert!(cls.registered_type_id(&gc1).is_none());
        let id1 = cls.gc_type_id(&gc1)?;
        let id2 = cls.gc_type_id(&gc2)?;
        assert_eq!(cls.registered_type_id(&gc1), Some(id1));
        assert_eq!(cls.registered_type_id(&gc2), Some(id2));
        cls.sync_type_table_mirrors(&gc1);
        cls.clear_registered_type_id(&gc1);
        assert!(cls.registered_type_id(&gc1).is_none());
        assert_eq!(cls.registered_type_id(&gc2), Some(id2));
        cls.clear_registered_type_id(&gc2);
        assert!(cls.registered_type_id(&gc2).is_none());

        // Exercise `type_table_mirrors` on unloadable array classes when base mirror is null
        // (both normal custom-loader array and weak-hidden array).
        let custom_loader =
            crate::ClassLoader::new_custom("layout_test", crate::ClassPath::new(Vec::new()));
        let make_cf = |name: &str| -> Result<ClassFile<'static>> {
            let mut pool = ConstantPool::default();
            let this_class = pool.add_class(name)?;
            Ok(ClassFile {
                constant_pool: pool,
                access_flags: ClassAccessFlags::PUBLIC,
                this_class,
                ..Default::default()
            })
        };
        let base_norm = Class::from(
            Some(Arc::downgrade(&custom_loader)),
            make_cf("UnloadArrBase")?,
        )?;
        let arr_norm = custom_loader.array_class(&base_norm, 1).await?;
        assert!(arr_norm.type_table_mirrors().1.is_null());

        let base_hidden = Class::from_hidden(
            Some(Arc::downgrade(&custom_loader)),
            make_cf("UnloadHiddenBase")?,
            1,
        )?;
        let arr_hidden = custom_loader.array_class(&base_hidden, 1).await?;
        assert!(arr_hidden.type_table_mirrors().1.is_null());

        // Reading an unrooted static ref after its collector has been dropped returns null.
        let ephemeral_cell = {
            let tmp_gc = GarbageCollector::new();
            let tmp_obj = GcObject::try_new_primitive_array(&tmp_gc, &BaseType::Byte, 2)?;
            StaticFieldStorage::new_unrooted(FlatFieldKind::Reference, Value::Object(Some(tmp_obj)))
        };
        assert_eq!(
            *ephemeral_cell.read().expect("read ephemeral"),
            Value::Object(None)
        );

        // Exercise type_table_mirrors with non-null base mirror & non-null loader object + weak hidden non-array.
        let loader_obj = GcObject::try_new_primitive_array(&gc1, &BaseType::Byte, 2)?;
        custom_loader
            .set_object(Some(Value::Object(Some(loader_obj))))
            .await;
        assert!(!base_norm.type_table_mirrors().1.is_null());
        assert!(!arr_norm.type_table_mirrors().1.is_null());
        let base_mirror = GcObject::try_new_primitive_array(&gc1, &BaseType::Byte, 2)?;
        base_norm.set_object(Some(Value::Object(Some(base_mirror))))?;
        assert!(!arr_norm.type_table_mirrors().1.is_null());
        assert!(base_hidden.type_table_mirrors().1.is_null());
        Ok(())
    }

    #[expect(clippy::unwrap_in_result)]
    #[test]
    fn test_static_field_storage_ordered_and_write_guard() -> Result<()> {
        let gc = GarbageCollector::new();
        let prim_cases = [
            (FlatFieldKind::Boolean, Value::Int(0), Value::Int(1)),
            (FlatFieldKind::Byte, Value::Int(1), Value::Int(-5)),
            (FlatFieldKind::Char, Value::Int(65), Value::Int(90)),
            (FlatFieldKind::Short, Value::Int(10), Value::Int(-200)),
            (FlatFieldKind::Int, Value::Int(42), Value::Int(99)),
            (FlatFieldKind::Float, Value::Float(1.25), Value::Float(2.5)),
            (FlatFieldKind::Long, Value::Long(7), Value::Long(-1234)),
            (
                FlatFieldKind::Double,
                Value::Double(1.5),
                Value::Double(-3.25),
            ),
        ];

        for (kind, initial, updated) in prim_cases {
            let cell = StaticFieldStorage::new(kind, initial.clone());
            assert_eq!(cell.kind(), kind);
            assert_eq!(cell.load_ordered(Ordering::Relaxed)?, initial);
            assert_eq!(cell.load_ordered(Ordering::Acquire)?, initial);
            assert_eq!(cell.load_ordered(Ordering::AcqRel)?, initial);
            assert_eq!(cell.load_ordered(Ordering::SeqCst)?, initial);

            cell.store_ordered(updated.clone(), Ordering::Relaxed)?;
            assert_eq!(cell.load_ordered(Ordering::Acquire)?, updated);
            cell.store_ordered(initial.clone(), Ordering::Release)?;
            assert_eq!(cell.load_ordered(Ordering::SeqCst)?, initial);
            cell.store_ordered(updated.clone(), Ordering::AcqRel)?;
            assert_eq!(cell.load_ordered(Ordering::Relaxed)?, updated);
            cell.store_ordered(initial.clone(), Ordering::SeqCst)?;

            {
                let mut guard = cell.write().expect("write");
                assert_eq!(*guard, initial);
                *guard = updated.clone();
            }
            assert_eq!(*cell.read().expect("read"), updated);
        }

        let obj1 = GcObject::try_new_primitive_array(&gc, &BaseType::Byte, 4)?;
        let obj2 = GcObject::try_new_primitive_array(&gc, &BaseType::Byte, 4)?;
        let ref_cell = StaticFieldStorage::new(FlatFieldKind::Reference, Value::Object(None));
        assert_eq!(
            ref_cell.load_ordered(Ordering::SeqCst)?,
            Value::Object(None)
        );
        assert_eq!(
            ref_cell.load_ordered(Ordering::Relaxed)?,
            Value::Object(None)
        );
        ref_cell.store_ordered(Value::Object(Some(obj1.clone())), Ordering::SeqCst)?;
        assert_eq!(
            ref_cell.load_ordered(Ordering::Acquire)?,
            Value::Object(Some(obj1))
        );
        {
            let mut guard = ref_cell.write().expect("write ref");
            *guard = Value::Object(Some(obj2.clone()));
        }
        assert_eq!(
            ref_cell.load_ordered(Ordering::SeqCst)?,
            Value::Object(Some(obj2))
        );
        Ok(())
    }

    #[test]
    fn test_static_field_storage_compare_exchange_primitives() -> Result<()> {
        let cases: [(FlatFieldKind, Value, Value, Value); 8] = [
            (
                FlatFieldKind::Boolean,
                Value::Int(0),
                Value::Int(1),
                Value::Int(0),
            ),
            (
                FlatFieldKind::Byte,
                Value::Int(10),
                Value::Int(-12),
                Value::Int(99),
            ),
            (
                FlatFieldKind::Char,
                Value::Int(65),
                Value::Int(66),
                Value::Int(67),
            ),
            (
                FlatFieldKind::Short,
                Value::Int(100),
                Value::Int(-200),
                Value::Int(300),
            ),
            (
                FlatFieldKind::Int,
                Value::Int(1000),
                Value::Int(2000),
                Value::Int(3000),
            ),
            (
                FlatFieldKind::Float,
                Value::Float(1.0),
                Value::Float(2.0),
                Value::Float(3.0),
            ),
            (
                FlatFieldKind::Long,
                Value::Long(10),
                Value::Long(20),
                Value::Long(30),
            ),
            (
                FlatFieldKind::Double,
                Value::Double(1.5),
                Value::Double(2.5),
                Value::Double(3.5),
            ),
        ];

        for (kind, initial, replacement, wrong_val) in cases {
            let cell = StaticFieldStorage::new(kind, initial.clone());
            // Wrong Value variant fails without mutating.
            let (witness, ok) = cell.compare_exchange(&Value::Object(None), replacement.clone())?;
            assert!(!ok);
            assert_eq!(witness, initial);
            // Matching CAS succeeds.
            let (witness, ok) = cell.compare_exchange(&initial, replacement.clone())?;
            assert!(ok);
            assert_eq!(witness, initial);
            assert_eq!(cell.load_ordered(Ordering::SeqCst)?, replacement);
            // Mismatched value fails and returns current witness.
            let (witness, ok) = cell.compare_exchange(&wrong_val, initial)?;
            assert!(!ok);
            assert_eq!(witness, replacement);
        }

        // Out-of-range expected values for subword kinds return (current, false).
        let subword_oob = [
            (FlatFieldKind::Boolean, Value::Int(1), Value::Int(2)),
            (FlatFieldKind::Byte, Value::Int(1), Value::Int(200)),
            (FlatFieldKind::Char, Value::Int(1), Value::Int(-1)),
            (FlatFieldKind::Short, Value::Int(1), Value::Int(40_000)),
        ];
        for (kind, initial, oob_expected) in subword_oob {
            let cell = StaticFieldStorage::new(kind, initial.clone());
            let (witness, ok) = cell.compare_exchange(&oob_expected, Value::Int(0))?;
            assert!(!ok);
            assert_eq!(witness, initial);
        }
        Ok(())
    }

    #[test]
    fn test_static_field_storage_compare_exchange_reference() -> Result<()> {
        let gc = GarbageCollector::new();
        let obj1 = GcObject::try_new_primitive_array(&gc, &BaseType::Byte, 4)?;
        let obj2 = GcObject::try_new_primitive_array(&gc, &BaseType::Byte, 4)?;
        let ref_cell = StaticFieldStorage::new(FlatFieldKind::Reference, Value::Object(None));

        let (witness, ok) =
            ref_cell.compare_exchange(&Value::Object(None), Value::Object(Some(obj1.clone())))?;
        assert!(ok);
        assert_eq!(witness, Value::Object(None));

        let (witness, ok) =
            ref_cell.compare_exchange(&Value::Object(None), Value::Object(Some(obj2.clone())))?;
        assert!(!ok);
        assert_eq!(witness, Value::Object(Some(obj1.clone())));

        let (witness, ok) =
            ref_cell.compare_exchange(&Value::Object(Some(obj2.clone())), Value::Object(None))?;
        assert!(!ok);
        assert_eq!(witness, Value::Object(Some(obj1.clone())));

        let (witness, ok) = ref_cell.compare_exchange(
            &Value::Object(Some(obj1.clone())),
            Value::Object(Some(obj2.clone())),
        )?;
        assert!(ok);
        assert_eq!(witness, Value::Object(Some(obj1)));

        let (witness, ok) =
            ref_cell.compare_exchange(&Value::Object(Some(obj2.clone())), Value::Object(None))?;
        assert!(ok);
        assert_eq!(witness, Value::Object(Some(obj2)));
        Ok(())
    }

    #[test]
    fn test_static_field_storage_compare_exchange_masked_and_long() -> Result<()> {
        // Masked subword/int/float CAS across all valid kinds and error on invalid kinds.
        let masked_cases = [
            (FlatFieldKind::Boolean, Value::Int(0), 0, 1, 1, 1),
            (
                FlatFieldKind::Byte,
                Value::Int(0x12),
                0x12,
                0x34,
                0xFF,
                0x34,
            ),
            (
                FlatFieldKind::Char,
                Value::Int(0x0012),
                0x0012,
                0x0034,
                0xFFFF,
                0x0034,
            ),
            (
                FlatFieldKind::Short,
                Value::Int(0x0102),
                0x0102,
                0x0304,
                0xFFFF,
                0x0304,
            ),
            (
                FlatFieldKind::Int,
                Value::Int(0x1122_3344),
                0x1122_3344,
                0x5566_7788,
                -1,
                0x5566_7788,
            ),
            (
                FlatFieldKind::Float,
                Value::Float(1.0),
                1.0f32.to_bits().cast_signed(),
                2.0f32.to_bits().cast_signed(),
                -1,
                2.0f32.to_bits().cast_signed(),
            ),
        ];
        for (kind, initial, exp, new_val, mask, expected_after) in masked_cases {
            let cell = StaticFieldStorage::new(kind, initial);
            assert_eq!(cell.compare_exchange_int_masked(exp, new_val, mask)?, exp);
            // Second attempt with old expected mismatches and returns updated value.
            assert_eq!(
                cell.compare_exchange_int_masked(exp, new_val, mask)?,
                expected_after
            );
        }
        assert!(
            StaticFieldStorage::new(FlatFieldKind::Long, Value::Long(0))
                .compare_exchange_int_masked(0, 1, -1)
                .is_err()
        );
        assert!(
            StaticFieldStorage::new(FlatFieldKind::Reference, Value::Object(None))
                .compare_exchange_int_masked(0, 1, -1)
                .is_err()
        );

        // Long / Double CAS and error on invalid kind.
        let long_cell = StaticFieldStorage::new(FlatFieldKind::Long, Value::Long(10));
        assert_eq!(long_cell.compare_exchange_long(10, 20)?, 10);
        assert_eq!(long_cell.compare_exchange_long(10, 30)?, 20);
        let dbl_bits_a = 1.5f64.to_bits().cast_signed();
        let dbl_bits_b = 2.5f64.to_bits().cast_signed();
        let dbl_cell = StaticFieldStorage::new(FlatFieldKind::Double, Value::Double(1.5));
        assert_eq!(
            dbl_cell.compare_exchange_long(dbl_bits_a, dbl_bits_b)?,
            dbl_bits_a
        );
        assert_eq!(dbl_cell.compare_exchange_long(dbl_bits_a, 0)?, dbl_bits_b);
        assert!(
            StaticFieldStorage::new(FlatFieldKind::Int, Value::Int(0))
                .compare_exchange_long(0, 1)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn private_finalize_does_not_mark_has_finalizer() -> Result<()> {
        use ristretto_classfile::attributes::{Attribute, Instruction};
        use ristretto_classfile::{
            ClassAccessFlags, ClassFile, ConstantPool, Method as ClassFileMethod, MethodAccessFlags,
        };

        let mut cp = ConstantPool::default();
        let this_class = cp.add_class("PrivateFinalizeTest")?;
        let fin_name = cp.add_utf8("finalize")?;
        let fin_desc = cp.add_utf8("()V")?;
        let code_name = cp.add_utf8("Code")?;
        let cf = ClassFile {
            constant_pool: cp,
            access_flags: ClassAccessFlags::PUBLIC,
            this_class,
            methods: vec![ClassFileMethod {
                access_flags: MethodAccessFlags::PRIVATE,
                name_index: fin_name,
                descriptor_index: fin_desc,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 1,
                    max_locals: 1,
                    code: vec![Instruction::Iconst_1, Instruction::Pop, Instruction::Return],
                    exception_table: vec![],
                    attributes: vec![],
                }],
            }],
            ..Default::default()
        };
        let class = Class::from(None, cf)?;
        assert!(!class.declares_finalizer());
        assert!(!class.instance_layout()?.has_finalizer);
        Ok(())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "exercises layout metadata, Cloneable hierarchy, and poisoned static storage guards"
    )]
    fn test_layout_helpers_cloneable_static_cas_errors_and_poison_guards() -> Result<()> {
        use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool};

        // decode_static_primitive(Reference, 0) -> Object(None).
        assert_eq!(
            decode_static_primitive(FlatFieldKind::Reference, 0),
            Value::Object(None)
        );

        // StaticFieldStorage error paths & unrooted None==None CAS.
        let ref_storage =
            StaticFieldStorage::new_unrooted(FlatFieldKind::Reference, Value::Object(None));
        assert!(ref_storage.compare_exchange_int_masked(0, 1, -1).is_err());
        let (_, changed_none) =
            ref_storage.compare_exchange(&Value::Object(None), Value::Object(None))?;
        assert!(changed_none);

        // Poisoned StaticFieldStorage read/write guard recovery (primitive + unrooted ref + strong ref).
        #[cfg(panic = "unwind")]
        {
            for storage in [
                StaticFieldStorage::new(FlatFieldKind::Int, Value::Int(7)),
                StaticFieldStorage::new_unrooted(FlatFieldKind::Reference, Value::Object(None)),
                StaticFieldStorage::new(FlatFieldKind::Reference, Value::Object(None)),
            ] {
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _w = storage.write().expect("lock");
                    std::panic::resume_unwind(Box::new(()));
                }));
                assert!(res.is_err());
                // Primitives bypass the RwLock on `read()`; Reference acquires the poisoned RwLock.
                match storage.read() {
                    Ok(g) => {
                        let _val = &*g;
                    }
                    Err(e) => {
                        let _val = &*e.into_inner();
                    }
                }
                let write_err = storage.write().expect_err("poisoned write");
                drop(write_err.into_inner());
                let _ = storage.load_ordered(Ordering::Acquire);
                let _ = storage.store_ordered(Value::Int(1), Ordering::Release);
            }
        }

        // Class layout metadata helpers: instance_size, is_reference_class, referent_byte_offset,
        // field_byte_offset OOB, Cloneable interface & sub-interface, interface fast checks.
        let mut cp_cloneable = ConstantPool::new();
        let c_idx = cp_cloneable.add_class("java/lang/Cloneable")?;
        let cloneable = Class::from(
            None,
            ClassFile {
                access_flags: ClassAccessFlags::PUBLIC
                    | ClassAccessFlags::INTERFACE
                    | ClassAccessFlags::ABSTRACT,
                constant_pool: cp_cloneable,
                this_class: c_idx,
                ..Default::default()
            },
        )?;
        assert!(cloneable.implements_cloneable_interface());
        assert_eq!(cloneable.is_cloneable_fast(), None);
        assert_eq!(cloneable.has_finalizer_fast(), None);
        cloneable.finalize_field_layout()?;

        let mut cp_sub_iface = ConstantPool::new();
        let si_idx = cp_sub_iface.add_class("SubCloneable")?;
        let si_parent_iface = cp_sub_iface.add_class("java/lang/Cloneable")?;
        let sub_iface = Class::from(
            None,
            ClassFile {
                access_flags: ClassAccessFlags::PUBLIC
                    | ClassAccessFlags::INTERFACE
                    | ClassAccessFlags::ABSTRACT,
                constant_pool: cp_sub_iface,
                this_class: si_idx,
                interfaces: vec![si_parent_iface],
                ..Default::default()
            },
        )?;
        sub_iface.set_interfaces(vec![cloneable])?;
        sub_iface.finalize_field_layout()?;

        // Class implementing sub_iface + many extra secondary interfaces (overflows inline slots).
        let mut cp_impl = ConstantPool::new();
        let impl_idx = cp_impl.add_class("CloneableImpl")?;
        let mut impl_iface_indices = vec![cp_impl.add_class("SubCloneable")?];
        let mut extra_ifaces = vec![sub_iface];
        for i in 0..8 {
            let iface_name = format!("ExtraIface{i}");
            impl_iface_indices.push(cp_impl.add_class(&iface_name)?);
            let mut icp = ConstantPool::new();
            let idx = icp.add_class(&iface_name)?;
            let extra = Class::from(
                None,
                ClassFile {
                    access_flags: ClassAccessFlags::PUBLIC
                        | ClassAccessFlags::INTERFACE
                        | ClassAccessFlags::ABSTRACT,
                    constant_pool: icp,
                    this_class: idx,
                    ..Default::default()
                },
            )?;
            extra.finalize_field_layout()?;
            extra_ifaces.push(extra);
        }
        let impl_cls = Class::from(
            None,
            ClassFile {
                access_flags: ClassAccessFlags::PUBLIC,
                constant_pool: cp_impl,
                this_class: impl_idx,
                interfaces: impl_iface_indices,
                ..Default::default()
            },
        )?;
        impl_cls.set_interfaces(extra_ifaces)?;
        // Query before and after finalize_field_layout to exercise both cache miss and cache hit paths.
        assert!(impl_cls.instance_size()? >= HEADER_SIZE);
        assert!(!impl_cls.is_reference_class()?);
        assert_eq!(impl_cls.referent_byte_offset()?, None);
        impl_cls.finalize_field_layout()?;
        assert!(impl_cls.instance_size()? >= HEADER_SIZE);
        assert!(!impl_cls.is_reference_class()?);
        assert_eq!(impl_cls.referent_byte_offset()?, None);
        assert!(impl_cls.field_byte_offset(99).is_err());
        assert_eq!(impl_cls.is_cloneable_fast(), Some(true));
        assert_eq!(impl_cls.has_finalizer_fast(), Some(false));
        Ok(())
    }
}
