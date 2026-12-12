//! Zero-lock slice, reference-array, and weak-handle wrapper views over flat Immix objects.

use super::{GcObject, flat_read_ref_elem_ordered, flat_write_ref_elem_ordered};
use crate::Error::InvalidValueType;
use crate::{Class, Result, Value};
use ristretto_gc::{GarbageCollector, HEADER_SIZE, HeapRef, ObjectHeader};
use std::fmt::{self, Debug, Display};
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;
use std::sync::atomic::{AtomicPtr, Ordering};

/// Host-side conditional weak handle to a flat Immix-allocated [`GcObject`].
#[derive(Clone, Debug)]
pub struct GcObjectWeak {
    pub(super) inner: ristretto_gc::FlatWeak,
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

    /// Returns true if `self` and `other` refer to the same heap object (or both have been
    /// cleared), without resurrecting either referent.
    #[must_use]
    pub fn same_target(&self, other: &Self) -> bool {
        self.inner.same_target(&other.inner)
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

    /// Returns the raw target `ObjectHeader` pointer if not cleared (for GC tracing hooks).
    #[must_use]
    pub fn target_header_raw(&self) -> *mut ObjectHeader {
        self.inner.target_header_raw()
    }

    /// Emits a SATB pre-write shade if concurrent marking is currently active.
    pub fn shade_for_satb(&self) {
        self.inner.shade_for_satb();
    }
}

/// A JVM [`Value`] stored either strongly or weakly depending on loader unloadability.
///
/// Built-in loaders and their classes store strong references; unloadable custom class loaders
/// store [`GcObjectWeak`] handles kept alive conditionally by GC reachability hooks per JLS §12.7.
#[derive(Clone, Debug)]
pub enum ClassValueSlot {
    /// Strongly rooted value (built-in class metadata, primitive, or `null`).
    Strong(Value),
    /// Non-rooting weak edge to a flat Immix heap object.
    Weak(GcObjectWeak),
}

impl ClassValueSlot {
    /// Constructs a slot from `value`, using a weak edge when `weak` is `true` and `value`
    /// holds a non-null heap object.
    #[must_use]
    pub fn from_value(value: Value, weak: bool) -> Self {
        if weak && let Value::Object(Some(obj)) = value {
            return Self::Weak(obj.downgrade());
        }
        Self::Strong(value)
    }

    /// Materializes a rooted [`Value`], returning `None` if a weak reference was cleared by GC.
    #[must_use]
    pub fn to_value(&self) -> Option<Value> {
        match self {
            Self::Strong(value) => Some(value.clone()),
            Self::Weak(weak) => weak.upgrade().map(|obj| Value::Object(Some(obj))),
        }
    }

    /// Returns the raw `ObjectHeader` pointer for a live weak edge, or null for strong/cleared slots.
    #[must_use]
    pub fn weak_header_raw(&self) -> *mut ObjectHeader {
        match self {
            Self::Strong(_) => std::ptr::null_mut(),
            Self::Weak(weak) => weak.target_header_raw(),
        }
    }

    /// Returns true if this slot holds a cleared weak reference.
    #[must_use]
    pub fn is_cleared(&self) -> bool {
        match self {
            Self::Strong(_) => false,
            Self::Weak(weak) => weak.is_cleared(),
        }
    }

    /// Emits a SATB pre-write shade when replacing a weak slot during concurrent marking.
    pub fn shade_for_satb(&self) {
        if let Self::Weak(weak) = self {
            weak.shade_for_satb();
        }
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
pub struct FlatSliceRef<'a, T>(pub(super) &'a [T]);

impl<T> Deref for FlatSliceRef<'_, T> {
    type Target = [T];
    #[inline]
    fn deref(&self) -> &[T] {
        self.0
    }
}

/// Zero-lock mutable slice view directly into inline Immix array payload memory.
#[derive(Debug)]
pub struct FlatSliceMut<'a, T>(pub(super) &'a mut [T]);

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
    pub(super) header: *mut ObjectHeader,
    pub(super) len: usize,
    pub(super) gc: Arc<GarbageCollector>,
    pub class: Arc<Class>,
    pub(super) _marker: PhantomData<&'a GcObject>,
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
pub(super) unsafe fn write_ref_elem_with_foreign_ordered(
    gc: &Arc<GarbageCollector>,
    owner: *mut ObjectHeader,
    index: usize,
    value: Option<&GcObject>,
    ordering: Ordering,
) {
    let byte_offset = HEADER_SIZE + index * size_of::<HeapRef>();
    if let Some(child) = value
        && !child.belongs_to(gc)
    {
        // SAFETY: caller guarantees `index` is in bounds of `owner`.
        unsafe {
            flat_write_ref_elem_ordered(gc, owner, index, HeapRef::NULL, ordering);
        }
        gc.set_foreign_slot(owner, byte_offset, Arc::new(child.rooted_clone()));
        return;
    }
    let href = value.map_or(HeapRef::NULL, GcObject::heap_ref);
    // SAFETY: caller guarantees `index` is in bounds of `owner`.
    unsafe {
        flat_write_ref_elem_ordered(gc, owner, index, href, ordering);
    }
    if gc.has_foreign_slots() {
        gc.clear_foreign_slot(owner, byte_offset);
    }
}

#[inline]
pub(super) unsafe fn write_ref_elem_with_foreign(
    gc: &Arc<GarbageCollector>,
    owner: *mut ObjectHeader,
    index: usize,
    value: Option<&GcObject>,
) {
    // SAFETY: caller guarantees `index` is in bounds of `owner`.
    unsafe {
        write_ref_elem_with_foreign_ordered(gc, owner, index, value, Ordering::Release);
    }
}

#[inline]
unsafe fn read_ref_elem_with_foreign_ordered(
    gc: &Arc<GarbageCollector>,
    owner: *mut ObjectHeader,
    index: usize,
    ordering: Ordering,
) -> Option<GcObject> {
    // SAFETY: caller guarantees `index` is in bounds of `owner`.
    let href = unsafe { flat_read_ref_elem_ordered(owner, index, ordering) };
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

#[inline]
unsafe fn read_ref_elem_with_foreign(
    gc: &Arc<GarbageCollector>,
    owner: *mut ObjectHeader,
    index: usize,
) -> Option<GcObject> {
    // SAFETY: caller guarantees `index` is in bounds of `owner`.
    unsafe { read_ref_elem_with_foreign_ordered(gc, owner, index, Ordering::Acquire) }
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
        self.get_ordered(index, Ordering::Acquire)
    }

    /// Reads element `index` as a rooted [`Value`] with at least `ordering` memory ordering.
    #[inline]
    #[must_use]
    pub fn get_ordered(&self, index: usize, ordering: Ordering) -> Option<Value> {
        if index >= self.len {
            return None;
        }
        // SAFETY: `index < self.len` inside live rooted array.
        Some(Value::Object(unsafe {
            read_ref_elem_with_foreign_ordered(&self.gc, self.header, index, ordering)
        }))
    }

    /// Writes element `index` with SATB + generational card barrier.
    ///
    /// # Errors
    /// Returns an error if `index` is out of bounds or `value` is not an object reference.
    #[inline]
    pub fn set(&self, index: usize, value: Value) -> Result<()> {
        self.set_ordered(index, value, Ordering::Release)
    }

    /// Writes element `index` with SATB + generational card barrier and at least `ordering`
    /// memory ordering.
    ///
    /// # Errors
    /// Returns an error if `index` is out of bounds or `value` is not an object reference.
    #[inline]
    pub fn set_ordered(&self, index: usize, value: Value, ordering: Ordering) -> Result<()> {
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
            write_ref_elem_with_foreign_ordered(
                &self.gc,
                self.header,
                index,
                opt.as_ref(),
                ordering,
            );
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
                let cur = self.get(index).unwrap_or_else(Value::null);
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
    pub(super) array: FlatObjectArray<'a>,
    pub(super) original: Vec<Value>,
    pub(super) values: Vec<Value>,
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
