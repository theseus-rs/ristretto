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
    ///
    /// Takes `reference_processing_lock()` while SATB marking is active, so GC tracing hooks and
    /// callers holding locks acquired by GC class-unloading hooks must not call this method.
    #[must_use]
    pub fn refers_to(&self, target: &GcObject) -> bool {
        self.inner.refers_to(target.header)
    }

    /// Returns true if this weak handle has been cleared (explicitly or by GC).
    ///
    /// Takes `reference_processing_lock()` while SATB marking is active, so GC tracing hooks must
    /// read [`Self::target_header_raw`] instead, and mutators must not call this while holding any
    /// lock acquired by GC class-unloading hooks.
    #[must_use]
    pub fn is_cleared(&self) -> bool {
        self.inner.is_cleared()
    }

    /// Returns true if `self` and `other` refer to the same heap object (or both have been
    /// cleared), without resurrecting either referent.
    ///
    /// Takes `reference_processing_lock()` while SATB marking is active, so GC tracing hooks and
    /// callers holding locks acquired by GC class-unloading hooks must not call this method.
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

    /// Fires an off-heap SATB barrier before an unrooted metadata slot holding this handle is
    /// overwritten. Must not be called while holding any lock acquired during GC class-unloading
    /// tracing.
    pub fn write_barrier_overwrite(&self) {
        self.inner.write_barrier_overwrite();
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

/// Heap value stored in off-heap class or class-loader metadata.
///
/// Built-in/permanent classes store [`Self::Strong`] (`GlobalRootSlot` rooted for VM lifetime).
/// Unloadable classes (defined by custom `ClassLoader`s or weak hidden classes) store
/// [`Self::Unrooted`] for non-null managed objects so metadata tables do not pin dead classes or
/// loaders; liveness is instead propagated during GC marking through the class-unloading hook.
#[derive(Clone, Debug)]
pub enum ClassHeapValue {
    /// Strongly rooted value (or primitive / `null` value with no GC root).
    Strong(Value),
    /// Unrooted managed object reference guarded by a weak witness for safe upgrade and liveness.
    Unrooted {
        /// Raw object header pointer for lock-free GC marking traversal.
        header: HeapRef,
        /// Weak witness cleared when the target is reclaimed, providing SATB-safe upgrades.
        weak: GcObjectWeak,
    },
}

impl ClassHeapValue {
    /// Stores `value` strongly (no GC hook needed; built-in permanent classes).
    #[inline]
    #[must_use]
    pub const fn strong(value: Value) -> Self {
        Self::Strong(value)
    }

    /// Stores `value` without a permanent GC root when `value` is a non-null managed object.
    ///
    /// Executes an incremental SATB shade barrier on the target object if concurrent marking is
    /// active, and must be called outside any lock acquired by a GC class-unloading hook.
    #[inline]
    #[must_use]
    pub fn unrooted(value: Value) -> Self {
        match value {
            Value::Object(Some(obj)) => {
                if let Some(gc) = obj.collector().upgrade() {
                    gc.shade_flat_header(obj.header_ptr());
                }
                Self::Unrooted {
                    header: obj.heap_ref(),
                    weak: obj.downgrade(),
                }
            }
            other => Self::Strong(other),
        }
    }

    /// Selects [`Self::unrooted`] when `unrooted` is `true`, otherwise [`Self::strong`].
    #[inline]
    #[must_use]
    pub fn from_value(unrooted: bool, value: Value) -> Self {
        if unrooted {
            Self::unrooted(value)
        } else {
            Self::strong(value)
        }
    }

    /// Materializes a rooted [`Value`], returning `None` if an unrooted target has been collected.
    ///
    /// Must be called outside any lock acquired by a GC class-unloading hook.
    #[inline]
    #[must_use]
    pub fn to_value(&self) -> Option<Value> {
        match self {
            Self::Strong(value) => Some(value.clone()),
            Self::Unrooted { weak, .. } => weak.upgrade().map(|obj| Value::Object(Some(obj))),
        }
    }

    /// Returns the raw [`ObjectHeader`] pointer if this entry holds a non-null, uncleared object.
    ///
    /// GC class-unloading hooks call this while the collector may already hold `reference_lock`, so
    /// the cleared check stays lock-free.
    #[inline]
    #[must_use]
    pub fn raw_header(&self) -> *mut ObjectHeader {
        match self {
            Self::Strong(Value::Object(Some(obj))) => obj.header_ptr(),
            Self::Strong(_) => std::ptr::null_mut(),
            Self::Unrooted { header, weak } => {
                if weak.target_header_raw().is_null() {
                    std::ptr::null_mut()
                } else {
                    header.0
                }
            }
        }
    }

    /// Returns the raw [`ObjectHeader`] pointer if this entry holds an unrooted, uncleared object,
    /// or null for strong/cleared entries.
    ///
    /// GC class-unloading hooks call this while the collector may already hold `reference_lock`, so
    /// the cleared check stays lock-free.
    #[inline]
    #[must_use]
    pub fn unrooted_header_raw(&self) -> *mut ObjectHeader {
        match self {
            Self::Strong(_) => std::ptr::null_mut(),
            Self::Unrooted { header, weak } => {
                if weak.target_header_raw().is_null() {
                    std::ptr::null_mut()
                } else {
                    header.0
                }
            }
        }
    }

    /// Returns `true` if this entry holds an unrooted reference that has been cleared by GC.
    ///
    /// Takes `reference_processing_lock()` while SATB marking is active, so GC tracing hooks and
    /// callers holding locks acquired by GC class-unloading hooks must not call this method.
    #[inline]
    #[must_use]
    pub fn is_cleared(&self) -> bool {
        matches!(self, Self::Unrooted { weak, .. } if weak.is_cleared())
    }

    /// Fires an off-heap SATB barrier when overwriting an unrooted entry.
    ///
    /// Must be called outside any lock acquired by a GC class-unloading hook.
    #[inline]
    pub fn fire_overwrite_barrier(&self) {
        if let Self::Unrooted { weak, .. } = self {
            weak.write_barrier_overwrite();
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

#[cfg(all(test, not(target_family = "wasm")))]
mod unloading_hook_tests {
    use super::*;
    use ristretto_classfile::BaseType;
    use ristretto_gc::ClassUnloadingHook;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    struct ClassHeapValueHook {
        owner: GcObjectWeak,
        value: ClassHeapValue,
        young_calls: AtomicUsize,
        full_calls: AtomicUsize,
    }

    impl ClassUnloadingHook for ClassHeapValueHook {
        fn trace_all_for_young(&self, visit: &mut dyn FnMut(*mut ObjectHeader)) {
            self.young_calls.fetch_add(1, Ordering::Release);
            let h1 = self.value.raw_header();
            let h2 = self.value.unrooted_header_raw();
            assert_eq!(h1, h2);
            if !h1.is_null() {
                visit(h1);
            }
        }

        fn trace_marked_full(
            &self,
            _cycle_id: u64,
            is_live: &dyn Fn(*mut ObjectHeader) -> bool,
            visit: &mut dyn FnMut(*mut ObjectHeader),
        ) -> bool {
            self.full_calls.fetch_add(1, Ordering::Release);
            let owner_hdr = self.owner.target_header_raw();
            let h1 = self.value.raw_header();
            let h2 = self.value.unrooted_header_raw();
            assert_eq!(h1, h2);
            if !owner_hdr.is_null() && is_live(owner_hdr) && !h1.is_null() && !is_live(h1) {
                visit(h1);
                true
            } else {
                false
            }
        }

        fn on_full_sweep_complete(&self, _collector: &GarbageCollector) {}
    }

    #[test]
    fn test_class_heap_value_raw_header_in_class_unloading_hook_does_not_deadlock() {
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            let gc = GarbageCollector::new();
            let owner =
                GcObject::try_new_primitive_array(&gc, &BaseType::Byte, 8).expect("alloc owner");
            let obj =
                GcObject::try_new_primitive_array(&gc, &BaseType::Byte, 8).expect("alloc target");
            let expected_hdr = obj.header_ptr();
            let value = ClassHeapValue::unrooted(Value::Object(Some(obj)));
            assert_eq!(value.raw_header(), expected_hdr);
            assert_eq!(value.unrooted_header_raw(), expected_hdr);

            let hook = Arc::new(ClassHeapValueHook {
                owner: owner.downgrade(),
                value: value.clone(),
                young_calls: AtomicUsize::new(0),
                full_calls: AtomicUsize::new(0),
            });
            gc.register_class_unloading_hook(hook.clone());

            gc.collect_young();
            while hook.young_calls.load(Ordering::Acquire) == 0 {
                if !gc.step() {
                    std::thread::yield_now();
                }
            }
            // `owner` keeps `value` alive conditionally via `trace_marked_full` under `reference_lock`.
            gc.collect_full().expect("full gc with live owner");
            assert!(hook.young_calls.load(Ordering::Acquire) >= 1);
            assert!(hook.full_calls.load(Ordering::Acquire) >= 3);
            assert_eq!(value.raw_header(), expected_hdr);
            assert_eq!(value.unrooted_header_raw(), expected_hdr);

            // Drop `owner`; next Full GC must clear `value`'s weak witness without deadlocking.
            drop(owner);
            gc.collect_full().expect("full gc after dropping owner");
            // Second cycle ensures the hook also observes cleared entries cleanly under `reference_lock`.
            gc.collect_full().expect("full gc with cleared weak");
            assert!(value.raw_header().is_null());
            assert!(value.unrooted_header_raw().is_null());
            assert!(value.is_cleared());

            gc.stop().expect("stop gc");
            let _ = tx.send(());
        });

        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(()) => handle.join().expect("worker join"),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                handle.join().expect("worker thread panicked");
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                panic!(
                    "deadlocked calling ClassHeapValue::raw_header/unrooted_header_raw inside ClassUnloadingHook"
                );
            }
        }
    }

    #[test]
    fn test_wrappers_weak_guard_and_flat_object_array_edges() -> Result<()> {
        use crate::{Class, FlatReference};
        use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool};
        use ristretto_gc::GarbageCollector;

        let gc = GarbageCollector::new();
        let mut cp = ConstantPool::new();
        let obj_idx = cp.add_class("WrapObj")?;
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
        let mut rcp = ConstantPool::new();
        let r_idx = rcp.add_class("[LWrapObj;")?;
        let arr_cls = Class::from(
            None,
            ClassFile {
                constant_pool: rcp,
                this_class: r_idx,
                ..Default::default()
            },
        )?;

        let o1 = GcObject::try_new_instance(&gc, &obj_cls)?;
        let o2 = GcObject::try_new_instance(&gc, &obj_cls)?;

        // GcObjectWeak: same_target, shade_for_satb, write_barrier_overwrite.
        let w1a = o1.downgrade();
        let w1b = o1.downgrade();
        let w2 = o2.downgrade();
        assert!(w1a.same_target(&w1b));
        assert!(!w1a.same_target(&w2));
        w1a.shade_for_satb();
        w1a.write_barrier_overwrite();

        // ClassHeapValue Strong (non-unloadable) + Unrooted write_barrier_overwrite.
        let strong_val = ClassHeapValue::from_value(false, Value::Int(42));
        assert_eq!(strong_val.to_value(), Some(Value::Int(42)));
        let unrooted_val = ClassHeapValue::from_value(true, Value::Object(Some(o1.clone())));
        unrooted_val.fire_overwrite_barrier();

        // FlatGuard Display.
        let arr = GcObject::try_new_reference_array(&gc, &arr_cls, 2)?;
        let guard = arr.as_reference()?;
        let flat_guard = FlatGuard(&guard);
        assert_ne!(format!("{flat_guard}"), "");

        // FlatObjectArray Debug, header_ptr, OOB get/set/compare_exchange, non-object errors, mismatch witness.
        let FlatReference::Array(ref_arr) = &guard else {
            panic!("expected reference array");
        };
        assert!(format!("{ref_arr:?}").contains("FlatObjectArray"));
        assert!(!ref_arr.header_ptr().is_null());
        assert!(ref_arr.get(99).is_none());
        assert!(ref_arr.set(99, Value::Object(None)).is_err());
        assert!(ref_arr.set(0, Value::Int(1)).is_err());
        assert!(
            ref_arr
                .compare_exchange(99, &Value::Object(None), Value::Object(None))
                .is_err()
        );
        assert!(
            ref_arr
                .compare_exchange(0, &Value::Object(None), Value::Int(1))
                .is_err()
        );
        // Non-object expected returns (current, false).
        let (_, changed_non_obj) =
            ref_arr.compare_exchange(0, &Value::Int(1), Value::Object(Some(o1.clone())))?;
        assert!(!changed_non_obj);
        // Set o1 at index 0, then fail CAS expecting o2 -> returns witness o1.
        ref_arr.set(0, Value::Object(Some(o1.clone())))?;
        let (witness, changed_mismatch) =
            ref_arr.compare_exchange(0, &Value::Object(Some(o2.clone())), Value::Object(None))?;
        assert!(!changed_mismatch);
        assert!(matches!(witness, Value::Object(Some(_))));
        // Succeed CAS replacing o1 with o2 (triggers write barrier for non-null old_ptr).
        let (_, changed_ok) = ref_arr.compare_exchange(
            0,
            &Value::Object(Some(o1.clone())),
            Value::Object(Some(o2.clone())),
        )?;
        assert!(changed_ok);

        // Foreign-collector element write/read/overwrite-clear + ClassHeapValue::raw_header on Strong object/int + FlatRefArrayWriteGuard drop.
        let strong_obj_val = ClassHeapValue::from_value(false, Value::Object(Some(o1.clone())));
        assert_eq!(strong_obj_val.raw_header(), o1.header_ptr());
        assert!(strong_obj_val.unrooted_header_raw().is_null());
        assert!(strong_val.raw_header().is_null());

        let foreign_gc = GarbageCollector::new();
        let foreign_obj = GcObject::try_new_instance(&foreign_gc, &obj_cls)?;
        ref_arr.set(1, Value::Object(Some(foreign_obj)))?;
        assert!(gc.has_foreign_slots());
        let got_foreign = ref_arr.get(1);
        assert!(matches!(got_foreign, Some(Value::Object(Some(_)))));
        let elems_vec = ref_arr.to_vec();
        assert_eq!(elems_vec.len(), 2);
        ref_arr.set(1, Value::Object(Some(o2)))?;
        assert!(!gc.has_foreign_slots());

        {
            let arr_val = Value::Object(Some(arr.clone()));
            let (_, mut write_guard) = arr_val.as_class_vec_mut()?;
            assert_eq!(write_guard.len(), 2);
            write_guard[0] = Value::Object(None);
            write_guard[1] = Value::Object(Some(o1));
        }
        assert!(matches!(ref_arr.get(0), Some(Value::Object(None))));
        Ok(())
    }
}
