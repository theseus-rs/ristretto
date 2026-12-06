//! Regression and concurrency stress tests for P0 memory-safety fixes in `ristretto_gc`:
//! - Card-table Dekker store-load fencing (Immix OLD + External LOS OLD remembered sets)
//! - Concurrent `from_handle_rooted` / `try_rooted_clone` / `from_raw_rooted` vs sweep
//! - Concurrent `GcWeak::upgrade` transitive-child survival across reference processing
#![cfg(not(target_family = "wasm"))]
#![expect(
    clippy::panic_in_result_fn,
    clippy::indexing_slicing,
    clippy::unwrap_in_result
)]

use ristretto_gc::cell::RwLock;
use ristretto_gc::{Configuration, GarbageCollector, Gc, GcWeak, ReferenceKind, Result, Trace};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

const LIVE_MAGIC: u64 = 0x51A7_C0DE_1234_5678;
const DROPPED_MAGIC: u64 = 0xDEAD_DEAD_DEAD_DEAD;

struct CheckedPayload {
    magic: AtomicU64,
    value: u64,
    drops: Arc<AtomicUsize>,
}

// SAFETY: `CheckedPayload` holds no managed GC references.
#[expect(unsafe_code, reason = "Trace requires an explicit ownership contract")]
unsafe impl Trace for CheckedPayload {
    fn trace(&self, _: &GarbageCollector) {}
}

impl Drop for CheckedPayload {
    fn drop(&mut self) {
        self.magic.store(DROPPED_MAGIC, Ordering::Release);
        self.drops.fetch_add(1, Ordering::Relaxed);
    }
}

#[repr(align(64))]
struct AlignedCheckedPayload {
    magic: AtomicU64,
    value: u64,
    drops: Arc<AtomicUsize>,
}

// SAFETY: `AlignedCheckedPayload` holds no managed GC references.
#[expect(unsafe_code, reason = "Trace requires an explicit ownership contract")]
unsafe impl Trace for AlignedCheckedPayload {
    fn trace(&self, _: &GarbageCollector) {}
}

impl Drop for AlignedCheckedPayload {
    fn drop(&mut self) {
        self.magic.store(DROPPED_MAGIC, Ordering::Release);
        self.drops.fetch_add(1, Ordering::Relaxed);
    }
}

#[repr(align(64))]
struct OldExternalContainer {
    slots: RwLock<Vec<Option<Gc<CheckedPayload>>>>,
}

// SAFETY: traces and unroots the inner `RwLock<Vec<...>>`.
#[expect(unsafe_code, reason = "Trace requires an explicit ownership contract")]
unsafe impl Trace for OldExternalContainer {
    fn trace(&self, collector: &GarbageCollector) {
        self.slots.trace(collector);
    }

    fn root(&mut self) {
        self.slots.root();
    }

    unsafe fn unroot(&mut self, owner: ristretto_gc::TraceOwner<'_>) {
        // SAFETY: forwarded to `RwLock::unroot`.
        unsafe {
            self.slots.unroot(owner);
        }
    }

    unsafe fn attach(&mut self, owner: ristretto_gc::TraceOwner<'_>) {
        // SAFETY: forwarded to `RwLock::attach`.
        unsafe {
            self.slots.attach(owner);
        }
    }
}

#[test]
fn concurrent_card_table_remembered_set_stress() -> Result<()> {
    type ImmixSlotTable = Gc<RwLock<Vec<Option<Gc<CheckedPayload>>>>>;

    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .threads(2)
            .allocation_threshold(usize::MAX)
            .full_collection_interval(usize::MAX)
            .promotion_age(2)
            .build(),
    );
    let drops = Arc::new(AtomicUsize::new(0));

    // Allocate and promote both Immix OLD containers and an External LOS OLD container.
    let immix_containers: Vec<ImmixSlotTable> =
        std::iter::repeat_with(|| Gc::new(&gc, RwLock::new(vec![None; 8])).into_rooted())
            .take(16)
            .collect();
    let ext_container = Gc::new(
        &gc,
        OldExternalContainer {
            slots: RwLock::new(vec![None; 16]),
        },
    )
    .into_rooted();

    for _ in 0..3 {
        gc.collect_young();
        while !gc.step() {}
    }

    let stop = Arc::new(AtomicBool::new(false));
    let mut handles = Vec::new();

    // Collector thread repeatedly runs young collections (clearing & scanning dirty OLD cards).
    {
        let gc = gc.clone();
        let stop = stop.clone();
        handles.push(std::thread::spawn(move || {
            while !stop.load(Ordering::Acquire) {
                gc.collect_young();
                while !gc.step() {}
                std::thread::yield_now();
            }
        }));
    }

    // Mutator threads concurrently allocate YOUNG payloads and publish them into OLD containers,
    // immediately dropping their local stack roots so ONLY the OLD->YOUNG card keeps them live!
    for tid in 0..4usize {
        let gc = gc.clone();
        let drops = drops.clone();
        let containers = immix_containers.clone();
        let ext = ext_container.clone();
        handles.push(std::thread::spawn(move || {
            for iter in 0..400u64 {
                let tag = ((tid as u64) << 32) | iter;
                let young = Gc::new(
                    &gc,
                    CheckedPayload {
                        magic: AtomicU64::new(LIVE_MAGIC),
                        value: tag,
                        drops: drops.clone(),
                    },
                )
                .into_rooted();
                let c_idx = (tid * 4 + usize::try_from(iter % 4).expect("slot")) % containers.len();
                let s_idx = usize::try_from((iter / 4) % 8).expect("slot");
                containers[c_idx].write()[s_idx] = Some(young);

                let young_ext = Gc::new(
                    &gc,
                    CheckedPayload {
                        magic: AtomicU64::new(LIVE_MAGIC),
                        value: tag ^ 0xFFFF,
                        drops: drops.clone(),
                    },
                )
                .into_rooted();
                ext.slots.write()[(tid * 4 + usize::try_from(iter % 4).expect("slot")) % 16] =
                    Some(young_ext);
            }
        }));
    }

    // Wait for mutators, then stop collector.
    for h in handles.drain(1..) {
        h.join().expect("mutator panicked");
    }
    stop.store(true, Ordering::Release);
    handles.remove(0).join().expect("collector panicked");

    // Run several extra young collections now that NO mutator holds stack roots to the slots.
    for _ in 0..4 {
        gc.collect_young();
        while !gc.step() {}
    }

    // Every single surviving slot MUST still point to a live, non-dropped payload!
    for container in &immix_containers {
        for slot in container.read().iter().flatten() {
            let live = slot.try_rooted_clone()?;
            assert_eq!(live.magic.load(Ordering::Acquire), LIVE_MAGIC);
        }
    }
    for slot in ext_container.slots.read().iter().flatten() {
        let live = slot.try_rooted_clone()?;
        assert_eq!(live.magic.load(Ordering::Acquire), LIVE_MAGIC);
    }

    drop((immix_containers, ext_container));
    gc.collect_full()?;
    assert_eq!(gc.statistics()?.live_objects, 0);
    gc.stop()?;
    Ok(())
}

#[test]
fn concurrent_handle_and_raw_recovery_vs_sweep_stress() -> Result<()> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .threads(2)
            .allocation_threshold(usize::MAX)
            .build(),
    );
    let drops = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let shared_handles = Arc::new(std::sync::Mutex::new(Vec::<(i64, i64, bool)>::new()));

    // Spawn 3 recovery threads continuously calling `from_handle_rooted` and `from_raw_rooted`
    // while the main thread allocates, drops, and runs full GC sweeps on BOTH Immix and
    // External LOS (`AlignedCheckedPayload`) objects.
    let readers: Vec<_> = std::iter::repeat_with(|| {
        let gc = gc.clone();
        let stop = stop.clone();
        let shared = shared_handles.clone();
        std::thread::spawn(move || {
            while !stop.load(Ordering::Acquire) {
                let snapshot = shared
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                for (handle, raw_addr, is_external) in snapshot {
                    if is_external {
                        if let Ok(obj) =
                            Gc::<AlignedCheckedPayload>::from_handle_rooted(&gc, handle)
                        {
                            assert_eq!(obj.magic.load(Ordering::Acquire), LIVE_MAGIC);
                            let _ = obj.value;
                        }
                        if let Ok(obj) = Gc::<AlignedCheckedPayload>::from_raw_rooted(&gc, raw_addr)
                        {
                            assert_eq!(obj.magic.load(Ordering::Acquire), LIVE_MAGIC);
                            let _ = obj.value;
                        }
                    } else {
                        if let Ok(obj) = Gc::<CheckedPayload>::from_handle_rooted(&gc, handle) {
                            assert_eq!(obj.magic.load(Ordering::Acquire), LIVE_MAGIC);
                            let _ = obj.value;
                        }
                        if let Ok(obj) = Gc::<CheckedPayload>::from_raw_rooted(&gc, raw_addr) {
                            assert_eq!(obj.magic.load(Ordering::Acquire), LIVE_MAGIC);
                            let _ = obj.value;
                        }
                    }
                }
                std::thread::yield_now();
            }
        })
    })
    .take(3)
    .collect();

    for round in 0..80u64 {
        let mut live_immix = Vec::new();
        let mut live_ext = Vec::new();
        let mut batch = Vec::new();
        for i in 0..16u64 {
            let immix = Gc::new(
                &gc,
                CheckedPayload {
                    magic: AtomicU64::new(LIVE_MAGIC),
                    value: round * 100 + i,
                    drops: drops.clone(),
                },
            )
            .into_rooted();
            batch.push((immix.as_handle_i64(), immix.as_ptr_i64(), false));
            live_immix.push(immix);

            let ext = Gc::new(
                &gc,
                AlignedCheckedPayload {
                    magic: AtomicU64::new(LIVE_MAGIC),
                    value: round * 100 + i,
                    drops: drops.clone(),
                },
            )
            .into_rooted();
            batch.push((ext.as_handle_i64(), ext.as_ptr_i64(), true));
            live_ext.push(ext);
        }
        *shared_handles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = batch;
        // Drop roots so readers race directly with full GC sweep & `dealloc_external_los`!
        drop((live_immix, live_ext));
        gc.collect_full()?;
    }

    stop.store(true, Ordering::Release);
    for reader in readers {
        reader.join().expect("reader thread panicked");
    }
    gc.collect_full()?;
    assert_eq!(gc.statistics()?.live_objects, 0);
    gc.stop()?;
    Ok(())
}

#[test]
fn concurrent_weak_upgrade_preserves_transitive_children_stress() -> Result<()> {
    let gc = GarbageCollector::with_config(
        Configuration::builder()
            .threads(2)
            .allocation_threshold(usize::MAX)
            .build(),
    );
    let drops = Arc::new(AtomicUsize::new(0));

    for round in 0..40u64 {
        let mut pairs = Vec::new();
        for i in 0..16u64 {
            let leaf = Gc::new(
                &gc,
                CheckedPayload {
                    magic: AtomicU64::new(LIVE_MAGIC),
                    value: round * 100 + i,
                    drops: drops.clone(),
                },
            )
            .into_rooted();
            let weak_leaf = GcWeak::new(&leaf, ReferenceKind::Weak, 0);
            let parent = Gc::new(&gc, vec![leaf]).into_rooted();
            let weak_parent = GcWeak::new(&parent, ReferenceKind::Weak, 0);
            drop(parent);
            pairs.push((weak_parent, weak_leaf, round * 100 + i));
        }

        let upgraded = std::thread::scope(|scope| {
            let gc_ref = &gc;
            let collector = scope.spawn(move || {
                gc_ref.collect_full().expect("full GC");
            });
            let mut kept = Vec::new();
            for (wp, wl, expected) in &pairs {
                if let Some(p) = wp.upgrade() {
                    kept.push((p, wl.clone(), *expected));
                }
            }
            collector.join().expect("collector joined");
            kept
        });

        // For every parent whose `upgrade()` succeeded, its transitive `leaf` MUST remain live
        // with intact magic AND `weak_leaf` MUST NOT have been cleared!
        for (parent, weak_leaf, expected) in upgraded {
            let leaf = parent.first().expect("child leaf").try_rooted_clone()?;
            assert_eq!(leaf.magic.load(Ordering::Acquire), LIVE_MAGIC);
            assert_eq!(leaf.value, expected);
            let via_weak = weak_leaf
                .upgrade()
                .expect("weak_leaf must not be cleared when parent upgraded");
            assert_eq!(via_weak.value, expected);
        }
    }

    gc.collect_full()?;
    assert_eq!(gc.statistics()?.live_objects, 0);
    gc.stop()?;
    Ok(())
}
