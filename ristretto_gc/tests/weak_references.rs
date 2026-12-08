//! Conditional reachability and pending-root transfer, including cooperative execution.
#![expect(clippy::panic_in_result_fn)]
use ristretto_gc::{Configuration, GarbageCollector, Gc, GcWeak, ReferenceKind, Result};

#[test]
fn an_unreachable_reference_owner_is_never_enqueued() -> Result<()> {
    for kind in [
        ReferenceKind::Soft,
        ReferenceKind::Weak,
        ReferenceKind::Phantom,
    ] {
        let gc = GarbageCollector::with_config(Configuration::builder().build());
        let target = Gc::new(&gc, 42u64);
        let owner = Gc::new(&gc, 7u64);
        let edge = GcWeak::new(&target, kind, owner.as_ptr() as usize);
        drop((target, owner));
        gc.collect_full()?;
        assert!(edge.upgrade().is_none());
        assert!(!gc.has_pending_references());
        assert_eq!(gc.statistics()?.live_objects, 0);
    }
    Ok(())
}

#[test]
fn weak_upgrade_roots_the_referent_and_clearing_is_permanent() -> Result<()> {
    let gc = GarbageCollector::with_config(Configuration::builder().build());
    let value = Gc::new(&gc, 42u64).into_rooted();
    let weak = GcWeak::new(&value, ReferenceKind::Weak, 0);
    let upgraded = weak.upgrade();
    drop(value);
    gc.collect_full()?;
    assert_eq!(upgraded.as_deref(), Some(&42));
    assert!(weak.upgrade().is_some());
    drop(upgraded);
    gc.collect_full()?;
    assert!(weak.upgrade().is_none());
    gc.collect_full()?;
    assert_eq!(gc.statistics()?.live_objects, 0);
    Ok(())
}

#[test]
fn weak_clearing_precedes_finalization_and_phantoms_follow_it() -> Result<()> {
    let gc = GarbageCollector::with_config(Configuration::builder().build());
    let value = Gc::new(&gc, 42u64).into_rooted();
    let final_reference = Gc::new(&gc, 1u64).into_rooted();
    let phantom_reference = Gc::new(&gc, 2u64).into_rooted();
    let weak = GcWeak::new(&value, ReferenceKind::Weak, 0);
    let final_edge = GcWeak::new(
        &value,
        ReferenceKind::Final,
        final_reference.as_ptr() as usize,
    );
    let phantom = GcWeak::new(
        &value,
        ReferenceKind::Phantom,
        phantom_reference.as_ptr() as usize,
    );
    drop(value);
    gc.collect_full()?;
    assert!(weak.upgrade().is_none());
    assert!(final_edge.upgrade().is_some());
    assert!(phantom.upgrade().is_some());
    let pending = gc.take_pending_reference::<u64>()?;
    assert_eq!(pending.as_deref(), Some(&1));
    assert!(!gc.has_pending_references());
    gc.collect_full()?;
    assert!(final_edge.upgrade().is_some());
    assert!(!gc.has_pending_references());
    final_edge.clear();
    gc.collect_full()?;
    assert!(phantom.upgrade().is_none());
    assert_eq!(gc.take_pending_reference::<u64>()?.as_deref(), Some(&2));
    Ok(())
}

#[test]
fn a_pending_reference_keeps_its_owner_alive_until_transfer() -> Result<()> {
    let gc = GarbageCollector::with_config(Configuration::builder().build());
    let target = Gc::new(&gc, 42u64).into_rooted();
    let reference = Gc::new(&gc, 7u64).into_rooted();
    let weak = GcWeak::new(&target, ReferenceKind::Weak, reference.as_ptr() as usize);
    drop(target);
    gc.collect_full()?;
    drop(reference);
    gc.collect_full()?;
    let reference = gc.take_pending_reference::<u64>()?;
    assert_eq!(reference.as_deref(), Some(&7));
    assert!(weak.upgrade().is_none());
    Ok(())
}

#[test]
fn minor_collections_skip_promoted_weak_referents() -> Result<()> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .allocation_threshold(usize::MAX)
            .full_collection_interval(usize::MAX)
            .build(),
    );
    let count: i32 = if cfg!(miri) { 64 } else { 1000 };
    let targets: Vec<_> = (0..count).map(|i| Gc::new(&gc, i).into_rooted()).collect();
    let weak: Vec<_> = targets
        .iter()
        .map(|target| GcWeak::new(target, ReferenceKind::Weak, 0))
        .collect();
    gc.collect_full()?;
    gc.collect_full()?;
    gc.collect_young();
    while !gc.step() {}
    let examined = gc.statistics()?.references_examined;
    for _ in 0..5 {
        gc.collect_young();
        while !gc.step() {}
    }
    assert_eq!(gc.statistics()?.references_examined, examined);
    assert!(weak.iter().all(|edge| edge.upgrade().is_some()));
    drop(targets);
    gc.collect_full()?;
    assert!(weak.iter().all(|edge| edge.upgrade().is_none()));
    Ok(())
}

#[test]
fn weak_clearing_includes_reference_objects_reachable_only_through_finalization() -> Result<()> {
    let gc = GarbageCollector::with_config(Configuration::builder().build());
    let target = Gc::new(&gc, 42u64).into_rooted();
    let owner = Gc::new(&gc, 7u64).into_rooted();
    let weak = GcWeak::new(&target, ReferenceKind::Weak, owner.as_ptr() as usize);
    // Both the referent and the Reference subclass have pending finalization. The
    // Reference itself is not strongly reachable at the weak-clearing boundary.
    let final_target = GcWeak::new(&target, ReferenceKind::Final, 0);
    let final_owner = GcWeak::new(&owner, ReferenceKind::Final, 0);
    drop((target, owner));
    gc.collect_full()?;
    assert!(final_target.upgrade().is_some());
    assert!(final_owner.upgrade().is_some());
    assert!(weak.upgrade().is_none());
    assert_eq!(gc.take_pending_reference::<u64>()?.as_deref(), Some(&7));
    Ok(())
}

#[test]
fn cloned_weak_handles_share_clearing_and_owner_updates() -> Result<()> {
    let gc = GarbageCollector::new();
    let target = Gc::new(&gc, 41u64).into_rooted();
    let owner = Gc::new(&gc, 42u64).into_rooted();
    let old_owner = Gc::new(&gc, 43u64).into_rooted();
    let weak = GcWeak::new(&target, ReferenceKind::Weak, old_owner.as_ptr() as usize);
    let alias = weak.clone();
    assert!(alias.refers_to(&target));
    assert!(!weak.refers_to(&owner));
    alias.set_owner(0);
    alias.set_owner(owner.as_ptr() as usize);
    drop(target);
    gc.collect_full()?;
    assert!(weak.is_cleared());
    assert_eq!(gc.take_pending_reference::<u64>()?.as_deref(), Some(&42));
    assert!(!gc.has_pending_references());
    let explicit = GcWeak::new(&owner, ReferenceKind::Weak, 0);
    let alias = explicit.clone();
    alias.clear();
    assert!(explicit.is_cleared());
    assert!(!explicit.refers_to(&owner));
    assert!(explicit.upgrade().is_none());
    drop((owner, old_owner, gc));
    explicit.clear();
    assert!(alias.upgrade().is_none());
    Ok(())
}
