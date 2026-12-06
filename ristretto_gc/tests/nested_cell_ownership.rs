//! Managed ownership follows nested cells through attachment, movement and unwind.
#![expect(clippy::panic_in_result_fn)]
#[path = "support/ownership.rs"]
mod ownership;
use ownership::collectors;
use ristretto_gc::cell::RwLock;
use ristretto_gc::{GarbageCollector, Gc, GcWeak, ReferenceKind, Result, Trace};
use std::collections::HashMap;
use std::sync::Arc;

type Cell = RwLock<Option<Gc<u64>>>;

#[expect(clippy::expect_used, reason = "assert the fixture contains its child")]
fn check_container<T: Trace + Send + Sync + 'static>(
    gc: &Arc<GarbageCollector>,
    build: impl FnOnce(Cell) -> T,
    cell: impl FnOnce(&T) -> &Cell,
) -> Result<()> {
    let child = Gc::try_new(gc, 42u64)?.into_rooted();
    let weak = GcWeak::new(&child, ReferenceKind::Weak, 0);
    let parent = Gc::try_new(gc, build(RwLock::new(Some(child))))?;
    let moved = cell(&parent).write().take().expect("child");
    drop(parent);
    for _ in 0..3 {
        gc.collect_full()?;
    }
    assert!(
        weak.upgrade().is_some(),
        "nested cell lost the moved child's root"
    );
    assert_eq!(*moved, 42);
    drop(moved);
    gc.collect_full()?;
    assert!(weak.upgrade().is_none());
    assert_eq!(gc.managed_bytes(), 0);
    Ok(())
}

#[test]
fn nested_container_cells_root_values_before_mutable_escape() -> Result<()> {
    for gc in collectors() {
        let context = gc.register_context();
        context.with(|| -> Result<()> {
            check_container(&gc, Some, |v| v.as_ref().expect("cell"))?;
            check_container(&gc, |c| vec![c], |v| v.first().expect("cell"))?;
            check_container(&gc, |c| (c, 7u64), |v| &v.0)?;
            check_container(&gc, |c| (7u64, c, 9u64), |v| &v.1)?;
            check_container(&gc, |c| HashMap::from([(7u64, c)]), |v| &v[&7])?;
            Ok(())
        })?;
        drop(context);
        gc.stop()?;
    }
    Ok(())
}

#[test]
fn values_removed_from_a_managed_map_retain_each_nested_edge() -> Result<()> {
    for gc in collectors() {
        let first = Gc::try_new(&gc, 1u64)?.into_rooted();
        let second = Gc::try_new(&gc, 2u64)?.into_rooted();
        let first_weak = GcWeak::new(&first, ReferenceKind::Weak, 0);
        let second_weak = GcWeak::new(&second, ReferenceKind::Weak, 0);
        let parent = Gc::try_new(
            &gc,
            RwLock::new(HashMap::from([(
                "nodes".to_string(),
                (vec![Some(first)], second, 3u64),
            )])),
        )?;
        gc.collect_full()?;
        let (mut list, moved_second, tag) = parent.write().remove("nodes").expect("nodes");
        // Return one edge to the heap and keep the other in ordinary Rust ownership.
        let replacement = Gc::try_new(&gc, RwLock::new(list.pop().flatten()))?;
        drop(parent);
        gc.collect_full()?;
        assert_eq!(tag, 3);
        assert_eq!(**replacement.read().as_ref().expect("first"), 1);
        assert_eq!(*moved_second, 2);
        drop(replacement);
        gc.collect_full()?;
        assert!(first_weak.upgrade().is_none());
        assert!(second_weak.upgrade().is_some());
        drop(moved_second);
        gc.collect_full()?;
        assert!(second_weak.upgrade().is_none());
        gc.stop()?;
        assert_eq!(gc.managed_bytes(), 0);
    }
    Ok(())
}

#[test]
fn replacing_equal_map_keys_preserves_the_original_allocation() -> Result<()> {
    for gc in collectors() {
        let key = Gc::try_new(&gc, 7u64)?.into_rooted();
        let equal_key = Gc::try_new(&gc, 7u64)?.into_rooted();
        assert!(!key.ptr_eq(&equal_key));
        let original_key = GcWeak::new(&key, ReferenceKind::Weak, 0);
        let discarded_key = GcWeak::new(&equal_key, ReferenceKind::Weak, 0);
        let first = Gc::try_new(&gc, 11u64)?.into_rooted();
        let replaced_value = GcWeak::new(&first, ReferenceKind::Weak, 0);
        let map = Gc::try_new(&gc, RwLock::new(HashMap::from([(key, first)])))?;
        let second = Gc::try_new(&gc, 22u64)?.into_rooted();
        let old = map.write().insert(equal_key, second).expect("same key");
        gc.collect_full()?;
        assert!(original_key.upgrade().is_some());
        assert!(discarded_key.upgrade().is_none());
        assert_eq!(*old, 11);
        assert_eq!(**map.read().get(&7u64).expect("stored value"), 22);
        drop(old);
        gc.collect_full()?;
        assert!(replaced_value.upgrade().is_none());

        let (key, value) = map.write().remove_entry(&7u64).expect("stored entry");
        drop(map);
        gc.collect_full()?;
        assert!(key.ptr_eq(&original_key.upgrade().expect("original key")));
        assert_eq!(*value, 22);
        drop((key, value));
        gc.stop()?;
        assert!(original_key.upgrade().is_none());
        assert_eq!(gc.managed_bytes(), 0);
    }
    Ok(())
}

#[test]
fn detached_cells_do_not_demote_host_values_after_the_parent_dies() -> Result<()> {
    for gc in collectors() {
        let child = Gc::try_new(&gc, 42u64)?.into_rooted();
        let weak = GcWeak::new(&child, ReferenceKind::Weak, 0);
        let parent = Gc::try_new(&gc, RwLock::new(RwLock::new(Some(child))))?;
        let moved = std::mem::replace(&mut *parent.write(), RwLock::new(None));
        drop(parent);
        gc.collect_full()?;
        assert!(weak.upgrade().is_some());
        drop(moved.write());
        for _ in 0..3 {
            gc.collect_full()?;
        }
        assert!(
            weak.upgrade().is_some(),
            "detached cell demoted its host-owned child"
        );
        assert_eq!(**moved.read().as_ref().expect("child"), 42);
        drop(moved);
        gc.stop()?;
        assert_eq!(gc.managed_bytes(), 0);
    }
    Ok(())
}

#[test]
fn rebound_cells_restore_mutation_hooks_for_the_new_parent() -> Result<()> {
    for gc in collectors() {
        let child = Gc::try_new(&gc, 42u64)?.into_rooted();
        let weak = GcWeak::new(&child, ReferenceKind::Weak, 0);
        let old = Gc::try_new(&gc, RwLock::new(RwLock::new(Some(child))))?;
        let moved = std::mem::replace(&mut *old.write(), RwLock::new(None));
        let new = Gc::try_new(&gc, RwLock::new(vec![moved]))?;
        drop(old);
        // Repeated whole-parent mutable borrows detach and rebind the inner cell.
        for _ in 0..3 {
            new.write().reserve(0);
            gc.collect_full()?;
        }
        let extracted = new
            .read()
            .first()
            .expect("cell")
            .write()
            .take()
            .expect("child");
        drop(new);
        gc.collect_full()?;
        assert!(weak.upgrade().is_some());
        assert_eq!(*extracted, 42);
        drop(extracted);
        gc.stop()?;
        assert_eq!(gc.managed_bytes(), 0);
    }
    Ok(())
}

#[test]
fn nested_cell_cycles_are_reclaimed_after_their_roots_drop() -> Result<()> {
    struct Node {
        edge: Vec<RwLock<Option<Gc<Self>>>>,
    }
    #[expect(
        unsafe_code,
        reason = "recursive fixture implements the Trace ownership contract"
    )]
    // SAFETY: every strong field and nested cell receives paired ownership hooks.
    unsafe impl Trace for Node {
        fn trace(&self, collector: &GarbageCollector) {
            self.edge.trace(collector);
        }
        fn root(&mut self) {
            self.edge.root();
        }
        unsafe fn unroot(&mut self, owner: ristretto_gc::TraceOwner<'_>) {
            // SAFETY: edge is a field of the supplied protected owner.
            unsafe {
                self.edge.unroot(owner);
            }
        }
        unsafe fn attach(&mut self, owner: ristretto_gc::TraceOwner<'_>) {
            // SAFETY: construction protection covers every nested cell.
            unsafe {
                self.edge.attach(owner);
            }
        }
    }
    for gc in collectors() {
        let a = Gc::try_new(
            &gc,
            Node {
                edge: vec![RwLock::new(None)],
            },
        )?;
        let b = Gc::try_new(
            &gc,
            Node {
                edge: vec![RwLock::new(None)],
            },
        )?;
        let a_weak = GcWeak::new(&a, ReferenceKind::Weak, 0);
        let b_weak = GcWeak::new(&b, ReferenceKind::Weak, 0);
        *a.edge.first().expect("cell").write() = Some(b.clone_gc());
        *b.edge.first().expect("cell").write() = Some(a.clone_gc());
        drop(b);
        gc.collect_full()?;
        assert!(b_weak.upgrade().is_some());
        drop(a);
        gc.stop()?;
        assert!(a_weak.upgrade().is_none());
        assert!(b_weak.upgrade().is_none());
        assert_eq!(gc.managed_bytes(), 0);
    }
    Ok(())
}

#[cfg(panic = "unwind")]
#[test]
fn partial_root_unwind_rebinds_nested_cells_before_releasing_the_writer() -> Result<()> {
    struct Panics {
        cell: Cell,
        once: bool,
    }
    #[expect(
        unsafe_code,
        reason = "fixture tests partial rooting under the Trace contract"
    )]
    // SAFETY: the cell is traced and always rebound on guard cleanup, including unwind.
    unsafe impl Trace for Panics {
        fn trace(&self, collector: &GarbageCollector) {
            self.cell.trace(collector);
        }
        fn root(&mut self) {
            self.cell.root();
            assert!(
                !std::mem::take(&mut self.once),
                "injected partial root failure"
            );
        }
        unsafe fn unroot(&mut self, owner: ristretto_gc::TraceOwner<'_>) {
            // SAFETY: the guard retains exclusive access and the owning graph.
            unsafe {
                self.cell.unroot(owner);
            }
        }
    }
    for gc in collectors() {
        let child = Gc::try_new(&gc, 42u64)?.into_rooted();
        let weak = GcWeak::new(&child, ReferenceKind::Weak, 0);
        let parent = Gc::try_new(
            &gc,
            RwLock::new(Panics {
                cell: RwLock::new(Some(child)),
                once: true,
            }),
        )?;
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = &mut *parent.write();
        }));
        assert!(result.is_err());
        assert!(!ristretto_gc::cell::has_guards());
        let moved = parent.read().cell.write().take().expect("child");
        drop(parent);
        gc.collect_full()?;
        assert!(weak.upgrade().is_some());
        assert_eq!(*moved, 42);
        drop(moved);
        gc.stop()?;
        assert_eq!(gc.managed_bytes(), 0);
    }
    Ok(())
}

#[test]
#[expect(
    clippy::unwrap_in_result,
    reason = "successful slot projections are test assertions"
)]
fn mapped_cell_guards_keep_edges_alive_across_replacement() -> Result<()> {
    use ristretto_gc::cell::{
        MappedRwLockReadGuard, MappedRwLockWriteGuard, RwLockReadGuard, RwLockWriteGuard,
        has_guards,
    };

    for gc in collectors() {
        let original = Gc::try_new(&gc, 11u64)?.into_rooted();
        let original_weak = GcWeak::new(&original, ReferenceKind::Weak, 0);
        let parent = Gc::try_new(&gc, RwLock::new((vec![Some(original)], 0u64)))?;
        gc.collect_full()?;
        let replacement = Gc::try_new(&gc, 22u64)?.into_rooted();
        let replacement_weak = GcWeak::new(&replacement, ReferenceKind::Weak, 0);
        let original = {
            let write = parent.try_write().expect("exclusive access");
            assert!(has_guards());
            let write = RwLockWriteGuard::try_map(write, |pair| pair.0.get_mut(1))
                .expect_err("missing cell returns the original guard");
            let cells = RwLockWriteGuard::map(write, |pair| &mut pair.0);
            let cells = MappedRwLockWriteGuard::try_map(cells, |v| v.get_mut(1))
                .expect_err("missing slot returns the projection");
            let mut slot =
                MappedRwLockWriteGuard::try_map(cells, |v| v.first_mut()).expect("first slot");
            assert!(parent.try_read().is_none());
            slot.replace(replacement).expect("moved child")
        };
        assert!(!has_guards());
        gc.collect_full()?;
        assert_eq!(*original, 11);
        assert!(original_weak.upgrade().is_some());
        {
            let read = parent.try_read().expect("shared access");
            let read = RwLockReadGuard::try_map(read, |pair| pair.0.get(1))
                .expect_err("missing cell returns the original guard");
            let cells = RwLockReadGuard::map(read, |pair| &pair.0);
            let cells = MappedRwLockReadGuard::try_map(cells, |v| v.get(1))
                .expect_err("missing slot returns the projection");
            let slot = MappedRwLockReadGuard::try_map(cells, |v| v.first()).expect("first slot");
            let child =
                MappedRwLockReadGuard::map(slot, |slot| slot.as_ref().expect("stored child"));
            assert_eq!(**child, 22);
            assert!(has_guards());
            assert!(parent.try_write().is_none());
        }
        assert!(!has_guards());
        drop(original);
        gc.collect_full()?;
        assert!(original_weak.upgrade().is_none());
        assert!(replacement_weak.upgrade().is_some());
        drop(parent);
        gc.collect_full()?;
        assert!(replacement_weak.upgrade().is_none());
        gc.stop()?;
    }
    Ok(())
}

#[test]
#[expect(
    unsafe_code,
    reason = "projections observe the GC's primitive and rooted-edge contracts"
)]
fn projected_writes_preserve_and_transfer_the_managed_child()
-> Result<(), Box<dyn std::error::Error>> {
    use ristretto_gc::cell::{MappedRwLockWriteGuard, RwLockReadGuard, RwLockWriteGuard};
    for gc in collectors() {
        let child = Gc::try_new(&gc, 73u64)?.into_rooted();
        let weak = GcWeak::new(&child, ReferenceKind::Weak, 0);
        let parent = Gc::try_new(&gc, RwLock::new((vec![4u32, 5], Some(child))))?;
        {
            // SAFETY: the missing projection and the following slice contain only u32 values.
            let guard = unsafe {
                RwLockWriteGuard::try_map_trace_empty(parent.write(), |x| x.0.get_mut(2))
                    .expect_err("missing element")
            };
            // SAFETY: this projection covers only primitive elements in the first tuple field.
            let numbers = unsafe {
                RwLockWriteGuard::try_map_trace_empty(guard, |x| Some(x.0.as_mut_slice()))
                    .map_err(|_| "primitive projection failed")?
            };
            let numbers = MappedRwLockWriteGuard::try_map(numbers, |x| x.get_mut(8))
                .expect_err("missing element retains the slice");
            *MappedRwLockWriteGuard::try_map(numbers, |x| x.get_mut(1))
                .map_err(|_| "second element missing")? = 9;
        }
        gc.collect_full()?;
        assert!(weak.upgrade().is_some());
        assert_eq!(
            *RwLockReadGuard::map(parent.read(), |x| x.0.as_slice()),
            [4, 9]
        );

        let child = {
            // SAFETY: the entire parent is rooted before projection. Taking the child transfers
            // the rooted handle to the host without leaving another handle in the cell.
            let mut edge = unsafe {
                RwLockWriteGuard::try_map_trace_rooted(parent.write(), |x| Some(&mut x.1))
                    .map_err(|_| "child projection failed")?
            };
            edge.take().ok_or("child missing")?
        };
        drop(parent);
        gc.collect_full()?;
        assert_eq!(*child, 73);
        assert!(weak.upgrade().is_some());
        drop(child);
        gc.collect_full()?;
        assert!(weak.upgrade().is_none());
        gc.stop()?;
    }
    Ok(())
}
