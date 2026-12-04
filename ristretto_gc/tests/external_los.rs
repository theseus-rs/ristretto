//! Over-aligned payloads exercise external LOS on both contiguous and slab arenas.
#![expect(clippy::panic_in_result_fn)]
use ristretto_gc::cell::RwLock;
use ristretto_gc::{Configuration, GarbageCollector, Gc, GcWeak, ReferenceKind, Result, Trace};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

#[repr(align(64))]
struct AlignedNode {
    edges: Vec<Gc<RwLock<Self>>>,
    drops: Arc<AtomicUsize>,
}

// SAFETY: all managed edges participate in tracing and ownership transfer.
#[expect(unsafe_code, reason = "Trace requires an explicit ownership contract")]
unsafe impl Trace for AlignedNode {
    fn trace(&self, collector: &GarbageCollector) {
        self.edges.trace(collector);
    }

    fn root(&mut self) {
        self.edges.root();
    }

    unsafe fn unroot(&mut self, owner: ristretto_gc::TraceOwner<'_>) {
        // SAFETY: the caller protects the enclosing node during demotion.
        unsafe {
            self.edges.unroot(owner);
        }
    }
}

impl Drop for AlignedNode {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::Relaxed);
    }
}

fn node(gc: &Arc<GarbageCollector>, drops: &Arc<AtomicUsize>) -> Gc<RwLock<AlignedNode>> {
    Gc::new(
        gc,
        RwLock::new(AlignedNode {
            edges: Vec::new(),
            drops: drops.clone(),
        }),
    )
    .into_rooted()
}

fn young(gc: &GarbageCollector) {
    gc.collect_young();
    while !gc.step() {}
}

#[test]
fn external_los_promotion_retains_younger_children_and_reclaims_cycles() -> Result<()> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .allocation_threshold(usize::MAX)
            .full_collection_interval(usize::MAX)
            .promotion_age(3)
            .build(),
    );
    let drops = Arc::new(AtomicUsize::new(0));
    let parent = node(&gc, &drops);
    assert!((parent.as_ptr() as usize).is_multiple_of(64));
    let parent_handle = parent.as_handle_i64();
    for _ in 0..3 {
        young(&gc);
    }
    assert!(!gc.is_young_allocation(parent.as_ptr() as usize));

    let child = node(&gc, &drops);
    let weak = GcWeak::new(&child, ReferenceKind::Weak, 0);
    child.write().edges.push(parent.clone());
    parent.write().edges.push(child);
    for _ in 0..5 {
        young(&gc);
        assert_eq!(drops.load(Ordering::Relaxed), 0);
        assert!(weak.upgrade().is_some());
        let child = parent
            .read()
            .edges
            .first()
            .expect("child")
            .try_rooted_clone()?;
        assert_eq!(
            child.read().edges.first().expect("parent").identity(),
            parent.identity()
        );
    }
    gc.collect_full()?;
    assert_eq!(gc.statistics()?.live_objects, 2);
    drop(parent);
    gc.collect_full()?;
    assert!(weak.is_cleared());
    assert!(weak.upgrade().is_none());
    assert_eq!(drops.load(Ordering::Relaxed), 2);
    assert_eq!(gc.managed_bytes(), 0);
    assert!(Gc::<RwLock<AlignedNode>>::from_handle_rooted(&gc, parent_handle).is_err());
    Ok(())
}

#[test]
fn external_los_raw_recovery_and_expired_edges_preserve_identity() -> Result<()> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .allocation_threshold(usize::MAX)
            .build(),
    );
    let drops = Arc::new(AtomicUsize::new(0));
    let root = Gc::new(
        &gc,
        RwLock::new(AlignedNode {
            edges: Vec::new(),
            drops: drops.clone(),
        }),
    );
    let mut edge = root.clone_gc();
    // SAFETY: root protects the payload; after retirement we only inspect identity and
    // use fallible recovery, which validates the allocation before dereferencing it.
    #[expect(unsafe_code, reason = "explicit stale-edge regression fixture")]
    unsafe {
        edge.unroot();
    }
    let id = edge.identity();
    let recovered = Gc::<RwLock<AlignedNode>>::from_raw_rooted(&gc, root.as_ptr_i64())?;
    let cloned = recovered.try_rooted_clone()?;
    let guard = edge.as_root(&gc)?;
    drop((root, recovered, cloned));
    gc.collect_full()?;
    assert_eq!(drops.load(Ordering::Relaxed), 0);
    assert_eq!(guard.identity(), id);
    drop(guard);
    gc.collect_full()?;
    assert_eq!(drops.load(Ordering::Relaxed), 1);
    assert!(edge.try_rooted_clone().is_err());
    assert!(edge.as_root(&gc).is_err());
    assert_eq!(edge.identity(), id);
    drop(gc);
    assert!(edge.try_rooted_clone().is_err());
    assert_eq!(edge.identity(), id);
    Ok(())
}
