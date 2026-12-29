use super::{GarbageCollector, HashMap, HashSet, Mutex, RwLock, Trace, TraceProgress, lock};

// SAFETY: all hooks forward to the present value with the same protected owner.
unsafe impl<T: Trace> Trace for Option<T> {
    fn external_size(&self) -> usize {
        self.as_ref().map_or(0, T::external_size)
    }

    fn has_bounded_drop() -> bool {
        T::has_bounded_drop()
    }

    fn has_bounded_cleanup() -> bool {
        T::has_bounded_cleanup()
    }

    fn edges_rooted_before_unroot(&self) -> bool {
        self.as_ref().is_some_and(Trace::edges_rooted_before_unroot)
    }

    fn needs_clear() -> bool {
        T::needs_clear()
    }

    fn clear_step(&mut self, offset: usize, budget: usize) -> TraceProgress {
        self.as_mut().map_or(TraceProgress::Complete, |value| {
            value.clear_step(offset, budget)
        })
    }

    fn may_contain_gc_references() -> bool {
        T::may_contain_gc_references()
    }
    unsafe fn unroot(&mut self, owner: crate::TraceOwner<'_>) {
        if let Some(value) = self {
            // SAFETY: this field belongs to the caller's protected owner.
            unsafe {
                value.unroot(owner);
            }
        }
    }
    unsafe fn attach(&mut self, owner: crate::TraceOwner<'_>) {
        if let Some(value) = self {
            // SAFETY: construction protection covers the present value.
            unsafe {
                value.attach(owner);
            }
        }
    }
    fn root(&mut self) {
        if let Some(value) = self {
            value.root();
        }
    }
    fn trace_work(&self) -> usize {
        self.as_ref().map_or(1, Trace::trace_work)
    }

    fn trace_step(
        &self,
        collector: &GarbageCollector,
        offset: usize,
        budget: usize,
    ) -> TraceProgress {
        self.as_ref().map_or(TraceProgress::Complete, |value| {
            value.trace_step(collector, offset, budget)
        })
    }

    fn trace(&self, collector: &GarbageCollector) {
        if let Some(value) = self {
            value.trace(collector);
        }
    }
}

// SAFETY: every initialized element is traced and participates in ownership
// conversion; clearing only destroys initialized elements under exclusive access.
unsafe impl<T: Trace> Trace for Vec<T> {
    fn edges_rooted_before_unroot(&self) -> bool {
        self.iter().all(Trace::edges_rooted_before_unroot)
    }

    fn has_bounded_cleanup() -> bool {
        T::has_bounded_drop()
    }

    fn has_bounded_drop() -> bool {
        // Direct destruction visits the entire vector if elements have drop glue.
        !std::mem::needs_drop::<T>()
    }

    fn may_contain_gc_references() -> bool {
        T::may_contain_gc_references()
    }
    fn trace_work(&self) -> usize {
        if !T::may_contain_gc_references() && !std::mem::needs_drop::<T>() {
            1
        } else {
            32
        }
    }
    fn clear_step(&mut self, _offset: usize, budget: usize) -> TraceProgress {
        // Clearing elements with no drop glue only changes the length.
        if !std::mem::needs_drop::<T>() {
            self.clear();
            return TraceProgress::Complete;
        }
        self.truncate(self.len().saturating_sub(budget.max(1)));
        if self.is_empty() {
            TraceProgress::Complete
        } else {
            TraceProgress::Continue(0)
        }
    }
    unsafe fn unroot(&mut self, owner: crate::TraceOwner<'_>) {
        for value in self {
            // SAFETY: initialized elements share the caller's protected owner.
            unsafe {
                value.unroot(owner);
            }
        }
    }
    unsafe fn attach(&mut self, owner: crate::TraceOwner<'_>) {
        for value in self {
            // SAFETY: construction protection covers every initialized element.
            unsafe {
                value.attach(owner);
            }
        }
    }
    fn root(&mut self) {
        for value in self {
            value.root();
        }
    }
    fn trace(&self, collector: &GarbageCollector) {
        if T::may_contain_gc_references() {
            for item in self {
                item.trace(collector);
            }
        }
    }

    fn trace_step(
        &self,
        collector: &GarbageCollector,
        offset: usize,
        budget: usize,
    ) -> TraceProgress {
        if !T::may_contain_gc_references() {
            return TraceProgress::Complete;
        }
        let end = offset.saturating_add(budget.max(1)).min(self.len());
        if let Some(items) = self.get(offset..end) {
            T::trace_slice(items, collector);
        }
        if end == self.len() {
            TraceProgress::Complete
        } else {
            TraceProgress::Continue(end)
        }
    }

    fn external_size(&self) -> usize {
        self.capacity()
            .saturating_mul(size_of::<T>())
            .saturating_add(T::slice_external_size(self))
    }
}

// SAFETY: keys remain independently owning because the map cannot expose them
// mutably for ownership conversion. Values are traced and converted in place.
unsafe impl<K: Trace, V: Trace, S: ::std::hash::BuildHasher> Trace for HashMap<K, V, S> {
    fn root(&mut self) {
        for value in self.values_mut() {
            value.root();
        }
    }
    unsafe fn unroot(&mut self, owner: crate::TraceOwner<'_>) {
        for value in self.values_mut() {
            // SAFETY: values belong to this exclusively borrowed traced owner.
            unsafe {
                value.unroot(owner);
            }
        }
    }
    unsafe fn attach(&mut self, owner: crate::TraceOwner<'_>) {
        for value in self.values_mut() {
            // SAFETY: construction protection covers the embedded values.
            unsafe {
                value.attach(owner);
            }
        }
    }
    fn trace(&self, collector: &GarbageCollector) {
        for (key, value) in self {
            key.trace(collector);
            value.trace(collector);
        }
    }
}

// SAFETY: set keys are never demoted and remain independently owning; tracing
// still visits them. Their ownership cannot be mutated through the set API.
unsafe impl<T: Trace, S: ::std::hash::BuildHasher> Trace for HashSet<T, S> {
    fn trace(&self, collector: &GarbageCollector) {
        for item in self {
            item.trace(collector);
        }
    }
}

// SAFETY: every component is traced and receives the same ownership context.
unsafe impl<A: Trace, B: Trace> Trace for (A, B) {
    fn external_size(&self) -> usize {
        self.0
            .external_size()
            .saturating_add(self.1.external_size())
    }

    fn needs_clear() -> bool {
        A::needs_clear() || B::needs_clear()
    }
    fn root(&mut self) {
        self.0.root();
        self.1.root();
    }
    unsafe fn unroot(&mut self, owner: crate::TraceOwner<'_>) {
        // SAFETY: both components belong to the protected tuple owner.
        unsafe {
            self.0.unroot(owner);
            self.1.unroot(owner);
        }
    }
    unsafe fn attach(&mut self, owner: crate::TraceOwner<'_>) {
        // SAFETY: construction protection covers both components.
        unsafe {
            self.0.attach(owner);
            self.1.attach(owner);
        }
    }
    fn trace(&self, collector: &GarbageCollector) {
        self.0.trace(collector);
        self.1.trace(collector);
    }
}

// SAFETY: every component is traced and receives the same ownership context.
unsafe impl<A: Trace, B: Trace, C: Trace> Trace for (A, B, C) {
    fn external_size(&self) -> usize {
        self.0
            .external_size()
            .saturating_add(self.1.external_size())
            .saturating_add(self.2.external_size())
    }

    fn needs_clear() -> bool {
        A::needs_clear() || B::needs_clear() || C::needs_clear()
    }
    fn root(&mut self) {
        self.0.root();
        self.1.root();
        self.2.root();
    }
    unsafe fn unroot(&mut self, owner: crate::TraceOwner<'_>) {
        // SAFETY: all components belong to the protected tuple owner.
        unsafe {
            self.0.unroot(owner);
            self.1.unroot(owner);
            self.2.unroot(owner);
        }
    }
    unsafe fn attach(&mut self, owner: crate::TraceOwner<'_>) {
        // SAFETY: construction protection covers all components.
        unsafe {
            self.0.attach(owner);
            self.1.attach(owner);
            self.2.attach(owner);
        }
    }
    fn trace(&self, collector: &GarbageCollector) {
        self.0.trace(collector);
        self.1.trace(collector);
        self.2.trace(collector);
    }
}

// SAFETY: strings contain no managed edges and retain ordinary Rust storage.
unsafe impl Trace for String {
    fn has_bounded_drop() -> bool {
        true
    }

    fn has_bounded_cleanup() -> bool {
        true
    }

    fn may_contain_gc_references() -> bool {
        false
    }
    fn trace_work(&self) -> usize {
        1
    }
    fn trace(&self, _collector: &GarbageCollector) {}
    fn external_size(&self) -> usize {
        self.capacity()
    }
}

// SAFETY: borrowed string data contains no managed edges.
unsafe impl Trace for &str {
    fn may_contain_gc_references() -> bool {
        false
    }
    fn trace_work(&self) -> usize {
        1
    }
    fn trace(&self, _collector: &GarbageCollector) {}
}

macro_rules! impl_trace_primitive {
    ($($t:ty),*) => {
        $(
            // SAFETY: primitive scalars contain no managed edges.
            unsafe impl Trace for $t {
                fn may_contain_gc_references() -> bool { false }
                fn needs_clear() -> bool { false }
                fn slice_external_size(_: &[Self]) -> usize { 0 }

                fn trace_work(&self) -> usize { 1 }
                fn trace(&self, _collector: &GarbageCollector) {}
            }
        )*
    };
}

impl_trace_primitive!(
    bool, char, u8, u16, u32, u64, u128, usize, i8, i16, i32, i64, i128, isize, f32, f64
);

// SAFETY: payload access is locked and fields are never demoted. Ordinary mutex
// mutation lacks managed barriers, so payload fields remain independently owning.
unsafe impl<T> Trace for Mutex<T>
where
    T: Trace,
{
    fn has_bounded_cleanup() -> bool {
        T::has_bounded_cleanup()
    }

    fn needs_clear() -> bool {
        T::needs_clear()
    }

    fn clear_step(&mut self, offset: usize, budget: usize) -> TraceProgress {
        self.get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear_step(offset, budget)
    }

    fn may_contain_gc_references() -> bool {
        T::may_contain_gc_references()
    }
    fn trace(&self, collector: &GarbageCollector) {
        if !T::may_contain_gc_references() {
            return;
        }
        match self.lock() {
            Ok(guard) => guard.trace(collector),
            Err(poisoned) => poisoned.into_inner().trace(collector),
        }
    }

    fn trace_step(
        &self,
        collector: &GarbageCollector,
        offset: usize,
        budget: usize,
    ) -> TraceProgress {
        if !T::may_contain_gc_references() {
            return TraceProgress::Complete;
        }
        match self.try_lock() {
            Ok(guard) => guard.trace_step(collector, offset, budget),
            Err(std::sync::TryLockError::Poisoned(error)) => {
                error.into_inner().trace_step(collector, offset, budget)
            }
            Err(std::sync::TryLockError::WouldBlock) => TraceProgress::Busy,
        }
    }

    fn external_size(&self) -> usize {
        lock(self).external_size()
    }
}

// SAFETY: payload access is locked and fields remain independently owning.
unsafe impl<T> Trace for RwLock<T>
where
    T: Trace,
{
    fn has_bounded_cleanup() -> bool {
        T::has_bounded_cleanup()
    }

    fn needs_clear() -> bool {
        T::needs_clear()
    }

    fn clear_step(&mut self, offset: usize, budget: usize) -> TraceProgress {
        self.get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear_step(offset, budget)
    }

    fn may_contain_gc_references() -> bool {
        T::may_contain_gc_references()
    }
    fn trace(&self, collector: &GarbageCollector) {
        if !T::may_contain_gc_references() {
            return;
        }
        match self.read() {
            Ok(guard) => guard.trace(collector),
            Err(poisoned) => poisoned.into_inner().trace(collector),
        }
    }

    fn trace_step(
        &self,
        collector: &GarbageCollector,
        offset: usize,
        budget: usize,
    ) -> TraceProgress {
        if !T::may_contain_gc_references() {
            return TraceProgress::Complete;
        }
        match self.try_read() {
            Ok(guard) => guard.trace_step(collector, offset, budget),
            Err(std::sync::TryLockError::Poisoned(error)) => {
                error.into_inner().trace_step(collector, offset, budget)
            }
            Err(std::sync::TryLockError::WouldBlock) => TraceProgress::Busy,
        }
    }

    fn external_size(&self) -> usize {
        self.read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .external_size()
    }
}

// SAFETY: payload access is locked and fields remain independently owning.
unsafe impl<T> Trace for crate::sync::Mutex<T>
where
    T: Trace,
{
    fn has_bounded_cleanup() -> bool {
        T::has_bounded_cleanup()
    }

    fn needs_clear() -> bool {
        T::needs_clear()
    }

    fn clear_step(&mut self, offset: usize, budget: usize) -> TraceProgress {
        self.get_mut().clear_step(offset, budget)
    }

    fn may_contain_gc_references() -> bool {
        T::may_contain_gc_references()
    }
    fn trace(&self, collector: &GarbageCollector) {
        if T::may_contain_gc_references() {
            self.lock().trace(collector);
        }
    }

    fn trace_step(
        &self,
        collector: &GarbageCollector,
        offset: usize,
        budget: usize,
    ) -> TraceProgress {
        if !T::may_contain_gc_references() {
            return TraceProgress::Complete;
        }
        self.try_lock().map_or(TraceProgress::Busy, |value| {
            value.trace_step(collector, offset, budget)
        })
    }

    fn external_size(&self) -> usize {
        self.lock().external_size()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Gc;

    #[test]
    fn nested_collections_keep_children_alive_until_the_parent_is_dropped() {
        let gc = GarbageCollector::new();
        let mut map = HashMap::new();
        map.insert(String::from("leaf"), Gc::new(&gc, 23u32).into_rooted());
        let mut set = HashSet::new();
        set.insert(String::from("key"));
        let parent = Gc::new(
            &gc,
            (
                Some(map),
                (set, Gc::new(&gc, 17u32).into_rooted()),
                String::from("parent"),
            ),
        );
        gc.collect_full().expect("collection succeeds");
        let map = parent.0.as_ref().expect("populated map");
        assert_eq!(**map.get("leaf").expect("traced child"), 23);
        let (set, child) = &parent.1;
        assert!(set.contains("key"));
        assert_eq!(**child, 17);
        drop(parent);
        gc.collect_full().expect("collection succeeds");
        assert_eq!(gc.managed_bytes(), 0);
    }

    #[test]
    fn incremental_tracing_retries_contended_locks_and_resumes_at_the_saved_offset() {
        let gc = GarbageCollector::new();
        let children = vec![Gc::new(&gc, 1u8), Gc::new(&gc, 2u8)];
        let mutex = Mutex::new(children.clone());
        let rwlock = RwLock::new(children.clone());
        let parking = crate::sync::Mutex::new(children);
        {
            let _mutex = mutex.lock().expect("unpoisoned mutex");
            let _write = rwlock.write().expect("unpoisoned rwlock");
            let _parking = parking.lock();
            assert_eq!(mutex.trace_step(&gc, 0, 1), TraceProgress::Busy);
            assert_eq!(rwlock.trace_step(&gc, 0, 1), TraceProgress::Busy);
            assert_eq!(parking.trace_step(&gc, 0, 1), TraceProgress::Busy);
        }
        for (offset, expected) in [
            (0, TraceProgress::Continue(1)),
            (1, TraceProgress::Complete),
        ] {
            assert_eq!(mutex.trace_step(&gc, offset, 1), expected);
            assert_eq!(rwlock.trace_step(&gc, offset, 1), expected);
            assert_eq!(parking.trace_step(&gc, offset, 1), expected);
        }
        let no_edges = RwLock::new(17u32);
        let _guard = no_edges.write().expect("unpoisoned rwlock");
        assert_eq!(no_edges.trace_step(&gc, 0, 1), TraceProgress::Complete);
    }

    #[test]
    #[cfg(panic = "unwind")]
    fn poisoned_containers_still_trace_and_release_their_children() {
        let gc = GarbageCollector::new();
        let root = Gc::new(&gc, 907u32);
        let mut mutex = Mutex::new(vec![root.rooted_clone(), root.rooted_clone()]);
        let mut rwlock = RwLock::new(vec![root.rooted_clone(), root.rooted_clone()]);
        // Both guards are dropped during an unwind without modifying the payload.
        let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _write = rwlock.write().expect("initial write lock");
            let _locked = mutex.lock().expect("initial mutex");
            std::panic::resume_unwind(Box::new(()));
        }));
        assert!(unwind.is_err() && mutex.is_poisoned() && rwlock.is_poisoned());
        drop(root);
        mutex.trace(&gc);
        rwlock.trace(&gc);
        assert_eq!(mutex.trace_step(&gc, 0, 1), TraceProgress::Continue(1));
        assert_eq!(rwlock.trace_step(&gc, 1, 1), TraceProgress::Complete);
        assert_eq!(mutex.clear_step(0, 1), TraceProgress::Continue(0));
        assert_eq!(rwlock.clear_step(0, 2), TraceProgress::Complete);
        gc.collect_full().expect("collect surviving edge");
        assert_eq!(gc.statistics().expect("live object count").live_objects, 1);
        assert_eq!(mutex.clear_step(0, 1), TraceProgress::Complete);
        gc.collect_full().expect("collect released edge");
        assert_eq!(gc.managed_bytes(), 0);
    }

    #[test]
    fn cleanup_of_optional_vectors_obeys_the_element_budget() {
        let mut values = Some(vec![
            String::from("a"),
            String::from("b"),
            String::from("c"),
        ]);
        let bytes = values.external_size();
        let mut protected = Mutex::new(values.take());
        assert_eq!(protected.external_size(), bytes);
        assert_eq!(protected.clear_step(0, 1), TraceProgress::Continue(0));
        assert_eq!(
            protected
                .get_mut()
                .expect("unpoisoned mutex")
                .as_deref()
                .map(<[_]>::len),
            Some(2)
        );
        assert_eq!(protected.clear_step(0, 2), TraceProgress::Complete);
        assert_eq!(
            protected.into_inner().expect("unpoisoned mutex"),
            Some(Vec::new())
        );
        assert_eq!(values.clear_step(0, 1), TraceProgress::Complete);
        assert_eq!(values.external_size(), 0);
    }

    #[test]
    fn trace_metadata_and_methods_cover_all_standard_containers() {
        let gc = GarbageCollector::new();

        // Primitives, String, Box<str>
        assert!(!<u32 as Trace>::may_contain_gc_references());
        assert!(!<u32 as Trace>::needs_clear());
        assert_eq!(42u32.trace_work(), 1);
        42u32.trace(&gc);
        assert!(<String as Trace>::has_bounded_cleanup());
        assert!(!<String as Trace>::may_contain_gc_references());
        let s = String::from("hello");
        assert_eq!(s.trace_work(), 1);
        s.trace(&gc);
        let b = "world";
        assert!(!<&str as Trace>::may_contain_gc_references());
        assert_eq!(b.trace_work(), 1);
        b.trace(&gc);

        // Option<T>
        assert!(<Option<String> as Trace>::has_bounded_cleanup());
        assert!(!<Option<u32> as Trace>::has_bounded_cleanup());
        assert!(!<Option<u32> as Trace>::needs_clear());
        assert!(<Option<Gc<u32>> as Trace>::needs_clear());
        let opt_none: Option<Gc<u32>> = None;
        assert!(!opt_none.edges_rooted_before_unroot());
        assert_eq!(opt_none.trace_work(), 1);
        let opt_some = Some(Gc::new(&gc, 7u32).into_rooted());
        assert!(opt_some.edges_rooted_before_unroot());
        assert_eq!(opt_some.trace_work(), 32);

        // Vec<T>
        let mut vec_prim: Vec<u32> = vec![1, 2, 3];
        assert_eq!(vec_prim.trace_work(), 1);
        vec_prim.trace(&gc);
        assert_eq!(vec_prim.trace_step(&gc, 0, 2), TraceProgress::Complete);
        assert_eq!(vec_prim.clear_step(0, 1), TraceProgress::Complete);
        assert_eq!(vec_prim.len(), 0);
        let mut vec_refs: Vec<Gc<u32>> = vec![
            Gc::new(&gc, 1u32).into_rooted(),
            Gc::new(&gc, 2u32).into_rooted(),
        ];
        assert!(vec_refs.edges_rooted_before_unroot());
        assert_eq!(vec_refs.trace_work(), 32);
        vec_refs.trace(&gc);
        assert_eq!(vec_refs.trace_step(&gc, 0, 1), TraceProgress::Continue(1));
        assert_eq!(vec_refs.trace_step(&gc, 1, 2), TraceProgress::Complete);
        assert_eq!(vec_refs.clear_step(0, 1), TraceProgress::Continue(0));
        assert_eq!(vec_refs.clear_step(0, 2), TraceProgress::Complete);

        // Tuples (A, B) and (A, B, C)
        assert!(!<(u32, u64) as Trace>::needs_clear());
        assert!(<(u32, Gc<u32>) as Trace>::needs_clear());
        assert!(!<(u32, u64, bool) as Trace>::needs_clear());
        assert!(<(u32, Gc<u32>, bool) as Trace>::needs_clear());
        let mut triple = (1u32, Gc::new(&gc, 9u32).into_rooted(), 2u64);
        triple.root();
        let weak_gc = std::sync::Arc::downgrade(&gc);
        // SAFETY: `weak_gc` and header address belong to a live object in `gc`.
        let owner =
            unsafe { crate::TraceOwner::new_unchecked(&weak_gc, triple.1.header_ptr() as usize) };
        // SAFETY: `owner` is a live object in `gc` used to exercise tuple `unroot`.
        unsafe {
            triple.unroot(owner);
        }
        triple.root();

        // std::sync::Mutex<T>, std::sync::RwLock<T>, crate::sync::Mutex<T>
        assert!(<Mutex<String> as Trace>::has_bounded_cleanup());
        assert!(!<Mutex<u32> as Trace>::needs_clear());
        assert!(!<Mutex<u32> as Trace>::may_contain_gc_references());
        let m_prim = Mutex::new(String::from("m"));
        assert!(m_prim.external_size() >= 1);
        m_prim.trace(&gc);
        assert_eq!(m_prim.trace_step(&gc, 0, 1), TraceProgress::Complete);
        let m_ref = Mutex::new(Gc::new(&gc, 5u32).into_rooted());
        assert!(<Mutex<Gc<u32>> as Trace>::may_contain_gc_references());
        assert!(<Mutex<Gc<u32>> as Trace>::needs_clear());
        m_ref.trace(&gc);

        assert!(<RwLock<String> as Trace>::has_bounded_cleanup());
        assert!(!<RwLock<u32> as Trace>::needs_clear());
        assert!(!<RwLock<u32> as Trace>::may_contain_gc_references());
        let rw_prim = RwLock::new(String::from("rw"));
        assert!(rw_prim.external_size() >= 2);
        rw_prim.trace(&gc);
        assert_eq!(rw_prim.trace_step(&gc, 0, 1), TraceProgress::Complete);
        let rw_ref = RwLock::new(Gc::new(&gc, 5u32).into_rooted());
        assert!(<RwLock<Gc<u32>> as Trace>::may_contain_gc_references());
        rw_ref.trace(&gc);

        assert!(<crate::sync::Mutex<String> as Trace>::has_bounded_cleanup());
        assert!(!<crate::sync::Mutex<u32> as Trace>::needs_clear());
        assert!(!<crate::sync::Mutex<u32> as Trace>::may_contain_gc_references());
        let mut pm_prim = crate::sync::Mutex::new(String::from("p"));
        assert!(pm_prim.external_size() >= 1);
        pm_prim.trace(&gc);
        assert_eq!(pm_prim.trace_step(&gc, 0, 1), TraceProgress::Complete);
        assert_eq!(pm_prim.clear_step(0, 1), TraceProgress::Complete);
        let mut pm_ref = crate::sync::Mutex::new(vec![Gc::new(&gc, 8u32).into_rooted()]);
        assert!(<crate::sync::Mutex<Vec<Gc<u32>>> as Trace>::may_contain_gc_references());
        pm_ref.trace(&gc);
        assert_eq!(pm_ref.clear_step(0, 4), TraceProgress::Complete);
    }
}
