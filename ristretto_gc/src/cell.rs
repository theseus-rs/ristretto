//! Managed `cell::RwLock<T>` compatibility facade for Rust `Gc<RwLock<T>>` payloads.
//!
//! Write guards demote newly stored `Gc` edges and trigger generational card-marking +
//! SATB barriers on release.

use crate::collector::{GarbageCollector, Trace, TraceProgress};
use std::cell::Cell;
use std::fmt;
use std::ops::{Deref, DerefMut};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{self, Weak};

std::thread_local! {
    static GUARD_DEPTH: Cell<usize> = const { Cell::new(0) };
}

/// Whether the current thread holds a managed cell lock guard.
#[must_use]
pub fn has_guards() -> bool {
    GUARD_DEPTH.try_with(|d| d.get() != 0).unwrap_or(false)
}

fn enter_guard() {
    let _ = GUARD_DEPTH.try_with(|d| d.set(d.get() + 1));
}

fn leave_guard() {
    let _ = GUARD_DEPTH.try_with(|d| d.set(d.get().saturating_sub(1)));
}

fn unpoison<G>(result: sync::LockResult<G>) -> G {
    match result {
        Ok(guard) => guard,
        Err(err) => err.into_inner(),
    }
}

fn try_unpoison<G>(result: sync::TryLockResult<G>) -> Option<G> {
    match result {
        Ok(guard) => Some(guard),
        Err(sync::TryLockError::Poisoned(err)) => Some(err.into_inner()),
        Err(sync::TryLockError::WouldBlock) => None,
    }
}

struct Hook<T: ?Sized> {
    collector: Weak<GarbageCollector>,
    owner_addr: usize,
    unroot_fn: unsafe fn(&mut T, crate::TraceOwner<'_>),
    root_fn: fn(&mut T),
    needs_barrier_fn: fn(&T) -> bool,
    skip_unroot_fn: fn(&T) -> bool,
    changed_edges_rooted_fn: fn(&T, crate::TraceOwner<'_>) -> bool,
}

/// Managed `RwLock<T>` whose write guards publish generational & SATB barriers on unlock.
pub struct RwLock<T: ?Sized> {
    hook: Option<Hook<T>>,
    trace_certified: AtomicBool,
    value: sync::RwLock<T>,
}

impl<T> RwLock<T> {
    pub const fn new(value: T) -> Self {
        Self {
            hook: None,
            trace_certified: AtomicBool::new(false),
            value: sync::RwLock::new(value),
        }
    }

    pub fn into_inner(self) -> T {
        unpoison(self.value.into_inner())
    }
}

impl<T: ?Sized> RwLock<T> {
    pub fn read(&self) -> RwLockReadGuard<'_, T> {
        let guard = unpoison(self.value.read());
        let managed = self.hook.is_some();
        if managed {
            enter_guard();
        }
        RwLockReadGuard { guard, managed }
    }

    pub fn try_read(&self) -> Option<RwLockReadGuard<'_, T>> {
        let guard = try_unpoison(self.value.try_read())?;
        let managed = self.hook.is_some();
        if managed {
            enter_guard();
        }
        Some(RwLockReadGuard { guard, managed })
    }

    pub fn write(&self) -> RwLockWriteGuard<'_, T> {
        let guard = unpoison(self.value.write());
        let managed = self.hook.is_some();
        if managed {
            enter_guard();
        }
        RwLockWriteGuard {
            guard,
            hook: self.hook.as_ref(),
            trace_certified: &self.trace_certified,
            certified: false,
            managed,
            rooted: false,
        }
    }

    pub fn try_write(&self) -> Option<RwLockWriteGuard<'_, T>> {
        let guard = try_unpoison(self.value.try_write())?;
        let managed = self.hook.is_some();
        if managed {
            enter_guard();
        }
        Some(RwLockWriteGuard {
            guard,
            hook: self.hook.as_ref(),
            trace_certified: &self.trace_certified,
            certified: false,
            managed,
            rooted: false,
        })
    }

    pub fn get_mut(&mut self) -> &mut T {
        unpoison(self.value.get_mut())
    }
}

fn finish_mutation<T: ?Sized>(value: &mut T, hook: Option<&Hook<T>>) {
    let Some(hook) = hook else {
        return;
    };
    // SAFETY: `value` is exclusively locked and belongs to `hook.owner_addr`.
    let owner = unsafe { crate::TraceOwner::new_unchecked(&hook.collector, hook.owner_addr) };
    let skip_owner_barrier = (hook.changed_edges_rooted_fn)(value, owner);
    // Dirty the owner's generational card and re-gray if marking BEFORE demoting child roots
    // so a concurrent Young/Full GC can never miss a child in the window between `unroot()`
    // dropping its global root and the parent's card becoming visible!
    let header_and_gc = if (hook.needs_barrier_fn)(value) {
        hook.collector.upgrade().and_then(|gc| {
            let hdr = gc.arena().header_from_payload_addr(hook.owner_addr)?;
            gc.record_owner_mutation_with_barrier(hdr, !skip_owner_barrier);
            Some((gc, hdr))
        })
    } else {
        None
    };
    if !(hook.skip_unroot_fn)(value) {
        // SAFETY: `owner` describes this cell's enclosing managed object.
        unsafe {
            (hook.unroot_fn)(value, owner);
        }
    }
    if let Some((gc, hdr)) = header_and_gc {
        gc.mark_owner_card_dirty(hdr);
    }
}

/// Read guard for [`RwLock<T>`].
pub struct RwLockReadGuard<'a, T: ?Sized> {
    guard: sync::RwLockReadGuard<'a, T>,
    managed: bool,
}

impl<'a, T: ?Sized> RwLockReadGuard<'a, T> {
    pub fn map<U: ?Sized, F>(s: Self, f: F) -> MappedRwLockReadGuard<'a, U, T>
    where
        F: FnOnce(&T) -> &U,
    {
        let value = NonNull::from(f(&s.guard));
        MappedRwLockReadGuard { guard: s, value }
    }

    pub fn try_map<U: ?Sized, F>(s: Self, f: F) -> Result<MappedRwLockReadGuard<'a, U, T>, Self>
    where
        F: FnOnce(&T) -> Option<&U>,
    {
        match f(&s.guard) {
            Some(v) => {
                let value = NonNull::from(v);
                Ok(MappedRwLockReadGuard { guard: s, value })
            }
            None => Err(s),
        }
    }
}

impl<T: ?Sized> Drop for RwLockReadGuard<'_, T> {
    fn drop(&mut self) {
        if self.managed {
            leave_guard();
        }
    }
}

impl<T: ?Sized> Deref for RwLockReadGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.guard
    }
}

impl<T: ?Sized + fmt::Debug> fmt::Debug for RwLockReadGuard<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (**self).fmt(f)
    }
}

impl<T: ?Sized + fmt::Display> fmt::Display for RwLockReadGuard<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (**self).fmt(f)
    }
}

/// Write guard for [`RwLock<T>`].
pub struct RwLockWriteGuard<'a, T: ?Sized> {
    guard: sync::RwLockWriteGuard<'a, T>,
    hook: Option<&'a Hook<T>>,
    trace_certified: &'a AtomicBool,
    certified: bool,
    managed: bool,
    rooted: bool,
}

impl<'a, T: ?Sized> RwLockWriteGuard<'a, T> {
    fn certify_trace(&mut self) {
        self.certified = true;
        self.trace_certified.store(true, Ordering::Release);
    }

    fn ensure_rooted(&mut self) {
        if !self.rooted {
            self.rooted = true;
            if let Some(hook) = self.hook {
                (hook.root_fn)(&mut *self.guard);
            }
        }
    }

    /// Mutable access without rooting every inner edge (caller must not move out unrooted edges).
    ///
    /// # Safety
    /// Caller must drop replaced edges in place or root any edge before moving it out.
    pub unsafe fn unrooted_mut(&mut self) -> &mut T {
        &mut self.guard
    }

    pub fn map<U: ?Sized, F>(mut s: Self, f: F) -> MappedRwLockWriteGuard<'a, U, T>
    where
        F: FnOnce(&mut T) -> &mut U,
    {
        s.ensure_rooted();
        let value = NonNull::from(f(&mut s.guard));
        MappedRwLockWriteGuard { guard: s, value }
    }

    pub fn try_map<U: ?Sized, F>(
        mut s: Self,
        f: F,
    ) -> Result<MappedRwLockWriteGuard<'a, U, T>, Self>
    where
        F: FnOnce(&mut T) -> Option<&mut U>,
    {
        s.ensure_rooted();
        let mapped = f(&mut s.guard).map(NonNull::from);
        match mapped {
            Some(value) => Ok(MappedRwLockWriteGuard { guard: s, value }),
            None => Err(s),
        }
    }

    /// Maps into a reference-free projection without rooting unrelated edges.
    ///
    /// # Safety
    /// Projected `U` must contain no managed GC references.
    pub unsafe fn try_map_trace_empty<U: ?Sized, F>(
        mut s: Self,
        f: F,
    ) -> Result<MappedRwLockWriteGuard<'a, U, T>, Self>
    where
        F: FnOnce(&mut T) -> Option<&mut U>,
    {
        let mapped = f(&mut s.guard).map(NonNull::from);
        match mapped {
            Some(value) => {
                s.certify_trace();
                Ok(MappedRwLockWriteGuard { guard: s, value })
            }
            None => Err(s),
        }
    }

    /// Maps into a projection after rooting all managed edges in the parent.
    ///
    /// # Safety
    /// Caller ensures all returned mutable elements remain rooted across the projection.
    pub unsafe fn try_map_trace_rooted<U: ?Sized, F>(
        mut s: Self,
        f: F,
    ) -> Result<MappedRwLockWriteGuard<'a, U, T>, Self>
    where
        F: FnOnce(&mut T) -> Option<&mut U>,
    {
        s.ensure_rooted();
        let mapped = f(&mut s.guard).map(NonNull::from);
        match mapped {
            Some(value) => {
                s.certify_trace();
                Ok(MappedRwLockWriteGuard { guard: s, value })
            }
            None => Err(s),
        }
    }
}

impl<T: ?Sized> Drop for RwLockWriteGuard<'_, T> {
    fn drop(&mut self) {
        if self.certified {
            self.trace_certified.store(false, Ordering::Release);
        }
        finish_mutation(&mut *self.guard, self.hook);
        if self.managed {
            leave_guard();
        }
    }
}

impl<T: ?Sized> Deref for RwLockWriteGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.guard
    }
}

impl<T: ?Sized> DerefMut for RwLockWriteGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        self.ensure_rooted();
        &mut self.guard
    }
}

impl<T: ?Sized + fmt::Debug> fmt::Debug for RwLockWriteGuard<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (**self).fmt(f)
    }
}

impl<T: ?Sized + fmt::Display> fmt::Display for RwLockWriteGuard<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (**self).fmt(f)
    }
}

/// Mapped read guard for [`RwLock<T>`].
pub struct MappedRwLockReadGuard<'a, T: ?Sized, P: ?Sized> {
    guard: RwLockReadGuard<'a, P>,
    value: NonNull<T>,
}

impl<'a, T: ?Sized, P: ?Sized> MappedRwLockReadGuard<'a, T, P> {
    pub fn map<U: ?Sized, F>(s: Self, f: F) -> MappedRwLockReadGuard<'a, U, P>
    where
        F: FnOnce(&T) -> &U,
    {
        // SAFETY: `s.guard` remains held across the projection.
        let value = NonNull::from(f(unsafe { s.value.as_ref() }));
        MappedRwLockReadGuard {
            guard: s.guard,
            value,
        }
    }

    pub fn try_map<U: ?Sized, F>(s: Self, f: F) -> Result<MappedRwLockReadGuard<'a, U, P>, Self>
    where
        F: FnOnce(&T) -> Option<&U>,
    {
        // SAFETY: `s.guard` remains held across the projection.
        let mapped = f(unsafe { s.value.as_ref() }).map(NonNull::from);
        match mapped {
            Some(value) => Ok(MappedRwLockReadGuard {
                guard: s.guard,
                value,
            }),
            None => Err(s),
        }
    }
}

impl<T: ?Sized, P: ?Sized> Deref for MappedRwLockReadGuard<'_, T, P> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: `guard` keeps the backing borrow live.
        unsafe { self.value.as_ref() }
    }
}

impl<T: ?Sized + fmt::Debug, P: ?Sized> fmt::Debug for MappedRwLockReadGuard<'_, T, P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (**self).fmt(f)
    }
}

impl<T: ?Sized + fmt::Display, P: ?Sized> fmt::Display for MappedRwLockReadGuard<'_, T, P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (**self).fmt(f)
    }
}

/// Mapped write guard for [`RwLock<T>`].
pub struct MappedRwLockWriteGuard<'a, T: ?Sized, P: ?Sized> {
    guard: RwLockWriteGuard<'a, P>,
    value: NonNull<T>,
}

impl<'a, T: ?Sized, P: ?Sized> MappedRwLockWriteGuard<'a, T, P> {
    pub fn map<U: ?Sized, F>(mut s: Self, f: F) -> MappedRwLockWriteGuard<'a, U, P>
    where
        F: FnOnce(&mut T) -> &mut U,
    {
        // SAFETY: `s.guard` holds exclusive mutable access to `P`.
        let value = NonNull::from(f(unsafe { s.value.as_mut() }));
        MappedRwLockWriteGuard {
            guard: s.guard,
            value,
        }
    }

    pub fn try_map<U: ?Sized, F>(
        mut s: Self,
        f: F,
    ) -> Result<MappedRwLockWriteGuard<'a, U, P>, Self>
    where
        F: FnOnce(&mut T) -> Option<&mut U>,
    {
        // SAFETY: `s.guard` holds exclusive mutable access to `P`.
        let mapped = f(unsafe { s.value.as_mut() }).map(NonNull::from);
        match mapped {
            Some(value) => Ok(MappedRwLockWriteGuard {
                guard: s.guard,
                value,
            }),
            None => Err(s),
        }
    }
}

impl<T: ?Sized, P: ?Sized> Deref for MappedRwLockWriteGuard<'_, T, P> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: `_guard` keeps the backing borrow live.
        unsafe { self.value.as_ref() }
    }
}

impl<T: ?Sized, P: ?Sized> DerefMut for MappedRwLockWriteGuard<'_, T, P> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: `_guard` keeps exclusive mutable access live.
        unsafe { self.value.as_mut() }
    }
}

impl<T: ?Sized + fmt::Debug, P: ?Sized> fmt::Debug for MappedRwLockWriteGuard<'_, T, P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (**self).fmt(f)
    }
}

impl<T: ?Sized + fmt::Display, P: ?Sized> fmt::Display for MappedRwLockWriteGuard<'_, T, P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (**self).fmt(f)
    }
}

impl<T: ?Sized + fmt::Debug> fmt::Debug for RwLock<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RwLock")
            .field("managed", &self.hook.is_some())
            .finish_non_exhaustive()
    }
}

impl<T: Default> Default for RwLock<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T> From<T> for RwLock<T> {
    fn from(value: T) -> Self {
        Self::new(value)
    }
}

// SAFETY: forwards all tracing and ownership hooks to the locked inner value `T`.
unsafe impl<T: Trace> Trace for RwLock<T> {
    fn may_contain_gc_references() -> bool {
        T::may_contain_gc_references()
    }

    fn external_size(&self) -> usize {
        self.try_read().map_or(0, |guard| guard.external_size())
    }

    fn heap_owner(&self) -> Option<sync::Arc<dyn crate::HeapOwner>> {
        let guard = self.try_read()?;
        guard.heap_owner()
    }

    fn trace(&self, collector: &GarbageCollector) {
        if self.trace_certified.load(Ordering::Acquire) {
            return;
        }
        let guard = unpoison(self.value.read());
        guard.trace(collector);
    }

    fn trace_step(
        &self,
        collector: &GarbageCollector,
        offset: usize,
        budget: usize,
    ) -> TraceProgress {
        if self.trace_certified.load(Ordering::Acquire) {
            return TraceProgress::Complete;
        }
        match self.value.try_read() {
            Ok(guard) => guard.trace_step(collector, offset, budget),
            Err(sync::TryLockError::Poisoned(err)) => {
                err.into_inner().trace_step(collector, offset, budget)
            }
            Err(sync::TryLockError::WouldBlock) => TraceProgress::Busy,
        }
    }

    unsafe fn attach(&mut self, owner: crate::TraceOwner<'_>) {
        self.hook = Some(Hook {
            collector: owner.collector().clone(),
            owner_addr: owner.address(),
            unroot_fn: <T as Trace>::unroot,
            root_fn: <T as Trace>::root,
            needs_barrier_fn: <T as Trace>::needs_write_barrier,
            skip_unroot_fn: <T as Trace>::can_skip_unroot_after_write,
            changed_edges_rooted_fn: <T as Trace>::changed_edges_rooted_before_unroot,
        });
        let inner = self.get_mut();
        // SAFETY: exclusive `&mut self` during construction/attachment.
        unsafe {
            inner.attach(owner);
        }
    }

    unsafe fn unroot(&mut self, owner: crate::TraceOwner<'_>) {
        self.hook = Some(Hook {
            collector: owner.collector().clone(),
            owner_addr: owner.address(),
            unroot_fn: <T as Trace>::unroot,
            root_fn: <T as Trace>::root,
            needs_barrier_fn: <T as Trace>::needs_write_barrier,
            skip_unroot_fn: <T as Trace>::can_skip_unroot_after_write,
            changed_edges_rooted_fn: <T as Trace>::changed_edges_rooted_before_unroot,
        });
        let inner = self.get_mut();
        // SAFETY: exclusive `&mut self` owned by `owner`.
        unsafe {
            inner.unroot(owner);
        }
    }

    fn root(&mut self) {
        self.hook = None;
        self.get_mut().root();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Gc;

    #[test]
    fn rwlock_guards_mapping_formatting_and_trace_certification() {
        let gc = GarbageCollector::new();
        let lock = RwLock::from((10u32, 20u32));
        assert!(format!("{lock:?}").contains("RwLock"));

        // Read guard Debug/Display + map + try_map (Some & None) + MappedRwLockReadGuard map/try_map/Debug/Display.
        {
            let r = lock.read();
            assert!(lock.try_write().is_none());
            assert!(format!("{r:?}").contains("10"));
            let r = RwLockReadGuard::try_map(r, |_| None::<&u32>).expect_err("expected None");
            let mapped = RwLockReadGuard::try_map(r, |pair| Some(&pair.0)).expect("mapped");
            let mapped = MappedRwLockReadGuard::try_map(mapped, |_| None::<&u32>)
                .expect_err("expected None");
            let mapped = MappedRwLockReadGuard::try_map(mapped, |v| Some(v)).expect("mapped again");
            let mapped = MappedRwLockReadGuard::map(mapped, |v| v);
            assert_eq!(format!("{mapped:?}"), "10");
            assert_eq!(format!("{mapped}"), "10");
        }
        {
            let r = RwLockReadGuard::map(lock.read(), |pair| &pair.1);
            assert_eq!(*r, 20);
        }

        // Write guard Debug/Display, unrooted_mut, map, try_map (Some & None), MappedRwLockWriteGuard map/try_map/Deref/Debug/Display.
        {
            let mut w = lock.try_write().expect("uncontended try_write");
            assert!(lock.try_read().is_none());
            assert_eq!(lock.external_size(), 0);
            assert!(lock.heap_owner().is_none());
            assert!(format!("{w:?}").contains("10"));
            // SAFETY: primitive tuple has no GC edges.
            unsafe {
                w.unrooted_mut().0 = 11;
            }
            let w = RwLockWriteGuard::try_map(w, |_| None::<&mut u32>).expect_err("expected None");
            let mw = RwLockWriteGuard::try_map(w, |pair| Some(&mut pair.0)).expect("mapped write");
            let mw = MappedRwLockWriteGuard::try_map(mw, |_| None::<&mut u32>)
                .expect_err("expected None");
            let mw = MappedRwLockWriteGuard::try_map(mw, |v| Some(v)).expect("mapped write again");
            let mut mw2 = MappedRwLockWriteGuard::map(mw, |v| v);
            assert_eq!(*mw2, 11);
            assert_eq!(format!("{mw2:?}"), "11");
            assert_eq!(format!("{mw2}"), "11");
            *mw2 = 12;
        }
        {
            let mut mw = RwLockWriteGuard::map(lock.write(), |pair| &mut pair.1);
            *mw = 22;
        }

        // try_map_trace_empty None & Some + certified trace fast paths.
        {
            let w = lock.write();
            // SAFETY: projection is None.
            let w = (unsafe { RwLockWriteGuard::try_map_trace_empty(w, |_| None::<&mut u32>) })
                .expect_err("expected None");
            // SAFETY: `u32` has no managed GC references.
            let mapped = unsafe { RwLockWriteGuard::try_map_trace_empty(w, |p| Some(&mut p.1)) }
                .expect("trace empty");
            // While `mapped` is held, `trace_certified` is true so `trace` and `trace_step` return immediately.
            lock.trace(&gc);
            assert_eq!(lock.trace_step(&gc, 0, 1), TraceProgress::Complete);
            drop(mapped);
        }

        // try_map_trace_rooted None & Some.
        {
            let w = lock.write();
            // SAFETY: projection is None.
            let w = (unsafe { RwLockWriteGuard::try_map_trace_rooted(w, |_| None::<&mut u32>) })
                .expect_err("expected None");
            // SAFETY: `u32` contains no GC edges.
            let mapped = unsafe { RwLockWriteGuard::try_map_trace_rooted(w, |p| Some(&mut p.0)) }
                .expect("trace rooted");
            assert_eq!(*mapped, 12);
        }

        // Default, external_size, heap_owner, and root().
        let mut def_lock: RwLock<String> = RwLock::default();
        *def_lock.write() = String::from("abc");
        assert!(def_lock.external_size() >= 3);
        assert!(def_lock.heap_owner().is_none());
        def_lock.root();

        // Display on direct RwLockReadGuard and RwLockWriteGuard for a Display type.
        let num_lock = RwLock::new(77u32);
        assert_eq!(format!("{}", num_lock.read()), "77");
        assert_eq!(format!("{}", num_lock.write()), "77");
        assert_eq!(num_lock.into_inner(), 77);

        // Managed RwLock inside Gc<T> exercises card-marking hook in finish_mutation.
        let managed = Gc::new(&gc, RwLock::new(vec![Gc::new(&gc, 5u32).into_rooted()]));
        {
            let mut w = managed.write();
            w.push(Gc::new(&gc, 6u32).into_rooted());
        }
        assert_eq!(managed.read().len(), 2);
    }

    #[cfg(panic = "unwind")]
    #[test]
    fn poisoned_cell_rwlock_recovers_in_try_read_and_trace_step() {
        let gc = GarbageCollector::new();
        let lock = RwLock::new(99u32);
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _w = lock.write();
            std::panic::resume_unwind(Box::new(()));
        }));
        assert!(res.is_err());
        assert_eq!(*lock.try_read().expect("unpoisoned try_read"), 99);
        assert_eq!(lock.trace_step(&gc, 0, 1), TraceProgress::Complete);
    }
}
