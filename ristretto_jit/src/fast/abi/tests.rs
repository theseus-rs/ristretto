use super::*;
use ahash::AHashMap;
use std::any::Any;
use std::sync::Mutex;
use std::sync::atomic::Ordering;

#[test]
fn test_fast_ic_table_references_and_resets_unloaded_types() {
    let table = FastIcTable::new(1, 0, 0, 1, 1, 0, Vec::new());
    assert!(!table.references_type_ids(|_| true));

    if let Some(call_ic) = table.calls.first() {
        let epoch = table.call_epoch();
        assert!(table.try_populate_call(
            call_ic,
            epoch,
            CallIcTarget::PolymorphicFast {
                expected_type_id: 42,
                fn_ptr: 0x1000,
                owner: Arc::new(()),
            },
        ));
    }
    assert!(table.references_type_ids(|tid| tid == 42));
    assert!(!table.references_type_ids(|tid| tid == 99));

    if let Some(alloc_ic) = table.allocs.first() {
        alloc_ic.state.store(AllocIc::READY, Ordering::Release);
        alloc_ic.type_id.store(43, Ordering::Release);
    }
    assert!(table.references_type_ids(|tid| tid == 43));

    if let Some(tc_ic) = table.type_checks.first() {
        tc_ic
            .state
            .store(TypeCheckIc::EXACT_MATCH_ONLY, Ordering::Release);
        tc_ic.target_type_id.store(44, Ordering::Release);
    }
    assert!(table.references_type_ids(|tid| tid == 44));

    table.reset_for_unloaded_types(|tid| tid == 43 || tid == 44);
    assert!(!table.references_type_ids(|tid| tid == 42 || tid == 43 || tid == 44));
    if let Some(alloc_ic) = table.allocs.first() {
        assert_eq!(alloc_ic.state.load(Ordering::Acquire), AllocIc::UNRESOLVED);
        assert_eq!(alloc_ic.type_id.load(Ordering::Acquire), 0);
    }
    if let Some(tc_ic) = table.type_checks.first() {
        assert_eq!(tc_ic.state.load(Ordering::Acquire), TypeCheckIc::UNRESOLVED);
        assert_eq!(tc_ic.target_type_id.load(Ordering::Acquire), 0);
    }
}

#[test]
fn test_any_guarded_miss_site_matching_root_and_bundled_tables() {
    let root = FastIcTable::new(0, 0, 0, 0, 2, 0, Vec::new());
    root.set_call_site_locations(vec![(0x10, 0x100, 12), (0x10, 0x100, 24)]);
    assert_eq!(root.calls.len(), 2);
    let (Some(root_call0), Some(root_call1)) = (root.calls.first(), root.calls.get(1)) else {
        return;
    };
    root_call0.mark_guarded_miss();
    // Unresolved guarded-miss site does not match.
    assert!(!root.any_guarded_miss_site_matching(|_, _| true));
    // Non-guarded-miss populated site does not match.
    let epoch = root.call_epoch();
    assert!(root.try_populate_call(
        root_call1,
        epoch,
        CallIcTarget::DirectFast {
            fn_ptr: 0x2000,
            owner: Arc::new(()),
        },
    ));
    assert!(!root.any_guarded_miss_site_matching(|_, _| true));

    // Bundled sub-table with a populated guarded-miss site matches accurately.
    let sub = Arc::new(FastIcTable::new(0, 0, 0, 0, 1, 0, Vec::new()));
    sub.set_call_site_locations(vec![(0x20, 0x200, 77)]);
    assert_eq!(sub.calls.len(), 1);
    let Some(sub_call0) = sub.calls.first() else {
        return;
    };
    sub_call0.mark_guarded_miss();
    let sub_epoch = sub.call_epoch();
    assert!(sub.try_populate_call(
        sub_call0,
        sub_epoch,
        CallIcTarget::PolymorphicFast {
            expected_type_id: 7,
            fn_ptr: 0x3000,
            owner: Arc::new(()),
        },
    ));
    root.set_bundled_ic_tables(vec![Arc::clone(&sub)], vec![0x20], vec![0x200]);
    assert!(root.any_guarded_miss_site_matching(|mptr, bci| mptr == 0x200 && bci == 77));
    assert!(!root.any_guarded_miss_site_matching(|mptr, bci| mptr == 0x100 && bci == 12));

    // Populating the root guarded-miss site matches as well.
    assert!(root.try_populate_call(
        root_call0,
        epoch,
        CallIcTarget::DirectFast {
            fn_ptr: 0x4000,
            owner: Arc::new(()),
        },
    ));
    assert!(root.any_guarded_miss_site_matching(|mptr, bci| mptr == 0x100 && bci == 12));
}

#[derive(Debug)]
struct DummyWasmHost {
    freed: Mutex<Vec<u32>>,
}

impl WasmJitHost for DummyWasmHost {
    fn compile_module(&self, _wasm_bytes: &[u8]) -> Result<u32, String> {
        Ok(7)
    }

    fn release_slot(&self, slot: u32) {
        if let Ok(mut guard) = self.freed.lock() {
            guard.push(slot);
        }
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    clippy::indexing_slicing,
    clippy::missing_asserts_for_indexing,
    clippy::assert_is_empty,
    reason = "white-box IC table coverage test exercises fixed-size call slot arrays directly"
)]
fn test_fast_ic_table_mega_profiles_targets_and_debug() {
    let root = FastIcTable::new(1, 1, 1, 1, 4, 0, Vec::new());
    root.set_call_site_locations(vec![
        (0, 0x100, 10),
        (0, 0x100, 20),
        (1, 0x200, 30),
        (0, 0x100, 40),
    ]);
    assert!(format!("{root:?}").contains("FastIcTable"));
    assert_eq!(root.call_site_location(0), Some((0, 0x100, 10)));
    assert!(!root.references_target_addr(0));
    assert!(!root.references_target_addr(0xDEAD));

    let c0 = &root.calls[0];
    let c1 = &root.calls[1];
    let c2 = &root.calls[2];
    let c3 = &root.calls[3];

    // Exercise CallIcTarget::fmt + commit branches (DirectFast, stale epoch, incompatible state,
    // NoopInit, SlowOnly, duplicate PIC tid, and 5-tid PIC -> MEGAMORPHIC transition).
    let direct = CallIcTarget::DirectFast {
        fn_ptr: 0x1111,
        owner: Arc::new(()),
    };
    assert!(format!("{direct:?}").contains("DirectFast"));
    let poly_dbg = CallIcTarget::PolymorphicFast {
        expected_type_id: 1,
        fn_ptr: 0x2222,
        owner: Arc::new(()),
    };
    assert!(format!("{poly_dbg:?}").contains("PolymorphicFast"));
    assert_eq!(format!("{:?}", CallIcTarget::NoopInit), "NoopInit");
    assert_eq!(format!("{:?}", CallIcTarget::SlowOnly), "SlowOnly");

    let epoch = root.call_epoch();
    assert!(root.try_populate_call(c0, epoch, direct));
    assert!(root.references_target_addr(0x1111));
    // Already populated -> DirectFast rejected.
    assert!(!root.try_populate_call(
        c0,
        epoch,
        CallIcTarget::DirectFast {
            fn_ptr: 0x1112,
            owner: Arc::new(()),
        },
    ));
    // Stale epoch rejected.
    assert!(!root.try_populate_call(c1, epoch.wrapping_add(1), CallIcTarget::NoopInit));
    assert!(root.try_populate_call(c3, epoch, CallIcTarget::NoopInit));
    assert!(!root.try_populate_call(c3, epoch, CallIcTarget::SlowOnly));

    // Polymorphic PIC population on c2 (guarded_miss) + duplicate tid + pic_len + observed_pic_type_ids.
    c2.mark_guarded_miss();
    assert_eq!(c2.pic_len(), 0);
    assert!(c2.observed_pic_type_ids().is_empty());
    assert!(!root.try_populate_call(
        c2,
        epoch,
        CallIcTarget::PolymorphicFast {
            expected_type_id: 0,
            fn_ptr: 0x2000,
            owner: Arc::new(()),
        },
    ));
    assert!(root.try_populate_call(
        c2,
        epoch,
        CallIcTarget::PolymorphicFast {
            expected_type_id: 11,
            fn_ptr: 0x2001,
            owner: Arc::new(()),
        },
    ));
    // Duplicate tid returns true without incrementing pic_len.
    assert!(root.try_populate_call(
        c2,
        epoch,
        CallIcTarget::PolymorphicFast {
            expected_type_id: 11,
            fn_ptr: 0x2001,
            owner: Arc::new(()),
        },
    ));
    assert_eq!(c2.pic_len(), 1);
    assert_eq!(c2.observed_pic_type_ids(), vec![11]);
    assert!(root.references_target_addr(0x2001));
    assert_eq!(
        root.observed_guarded_miss_call_receivers_for_method(0x200, 30),
        vec![11]
    );
    assert!(
        root.observed_non_guarded_call_receivers_for_method(0x200, 30)
            .is_empty()
    );
    assert_eq!(
        root.observed_all_guarded_miss_call_receivers_for_method(0x200, 30, 4),
        vec![11]
    );
    assert!(
        root.observed_all_call_receivers_for_method(0x200, 30, 0)
            .is_empty()
    );

    // Overflow c1 from 4-entry PIC to MEGAMORPHIC with 5 distinct tids, then attach hit counts.
    for i in 1..=5u32 {
        assert!(root.try_populate_call(
            c1,
            epoch,
            CallIcTarget::PolymorphicFast {
                expected_type_id: 100 + i,
                fn_ptr: 0x3000 + i as usize,
                owner: Arc::new(()),
            },
        ));
    }
    assert!(root.is_call_site_megamorphic_at(20));
    assert!(!root.is_call_site_megamorphic_at(999));
    assert!(root.is_call_site_megamorphic_for_method(0x100, 20));
    assert!(root.references_target_addr(0x3005));
    assert_eq!(
        root.observed_all_non_guarded_call_receivers_for_method(0x100, 20, 3)
            .len(),
        3
    );
    // Replace c1's mega table with one containing recorded hit counts.
    let mut hits = AHashMap::default();
    hits.insert(101, 200);
    hits.insert(102, 50);
    let mega = CallIcMega::build_with_hits(&[(101, 0x3001), (102, 0x3002)], &hits);
    let mega_addr = mega.table_addr();
    root.retain_owner(mega);
    c1.mega_ptr.store(mega_addr, Ordering::Release);
    let (top_at, total_at) = root.hot_megamorphic_targets_at(20, 2);
    assert_eq!(total_at, 250);
    assert_eq!(top_at[0], (101, 200));
    assert_eq!(root.hot_megamorphic_targets_at(999, 2), (Vec::new(), 0));
    assert!(root.has_hot_megamorphic_profile_above(100));
    assert!(!root.has_hot_megamorphic_profile_above(500));
    assert!(root.has_hot_megamorphic_profile_cost_scaled(100, 100));
    assert!(!root.has_hot_megamorphic_profile_cost_scaled(100, 500));
    assert!(!root.all_megamorphic_profiles(4).is_empty());

    // Bundled sub-table lookups (including root method ptrs, mega profiles, target addr,
    // observed receivers, and cost-scaled mega checks).
    let sub = Arc::new(FastIcTable::new(0, 0, 0, 0, 2, 0, Vec::new()));
    sub.set_call_site_locations(vec![(0, 0x500, 5), (0, 0x500, 9)]);
    let sc0 = &sub.calls[0];
    let sc1 = &sub.calls[1];
    let sub_epoch = sub.call_epoch();
    assert!(sub.try_populate_call(
        sc0,
        sub_epoch,
        CallIcTarget::PolymorphicFast {
            expected_type_id: 77,
            fn_ptr: 0x7001,
            owner: Arc::new(()),
        },
    ));
    let mut sub_hits = AHashMap::default();
    sub_hits.insert(88, 500);
    let sub_mega = CallIcMega::build_with_hits(&[(88, 0x7002)], &sub_hits);
    let sub_mega_addr = sub_mega.table_addr();
    sub.retain_owner(sub_mega);
    sc1.mega_ptr.store(sub_mega_addr, Ordering::Release);
    sc1.state.store(CallIc::MEGAMORPHIC, Ordering::Release);
    root.set_bundled_ic_tables(vec![Arc::clone(&sub)], vec![0x50], vec![0x500]);

    assert_eq!(root.bundled_root_method_ptrs(), vec![0x500]);
    assert!(root.references_target_addr(0x7001));
    assert_eq!(root.observed_call_receivers_at(999), Vec::<u32>::new());
    assert_eq!(root.observed_call_receivers_for_method(0x500, 5), vec![77]);
    assert_eq!(
        root.observed_all_call_receivers_for_method(0x500, 5, 2),
        vec![77]
    );
    assert!(root.is_call_site_megamorphic_for_method(0x500, 9));
    let (sub_entries, sub_total) = root.hot_megamorphic_targets_for_method(0x500, 9, 4);
    assert_eq!(sub_total, 500);
    assert_eq!(sub_entries, vec![(88, 500)]);
    assert!(root.has_hot_megamorphic_profile_cost_scaled(400, 100));
    assert!(root.all_megamorphic_profiles(4).len() >= 2);

    // Guarded miss counter + reopt flags + deopt trap site lookup.
    assert_eq!(root.guarded_miss_hits_count(), 0);
    assert!(!root.has_any_reopt_ready());
    let site_ptr = root.alloc_deopt_trap_site(DeoptTrapSite {
        site_id: 3,
        nvals: 2,
        ic_table_ptr: 0,
    });
    let site = root.find_deopt_trap_site_by_addr32(site_ptr as u32);
    assert!(site.is_some_and(|s| s.site_id == 3 && s.nvals == 2));
    assert!(root.find_deopt_trap_site_by_addr32(0).is_none());

    // Exercise FastFunction::new_wasm + drop calling WasmJitHost::free_slot.
    let host = Arc::new(DummyWasmHost {
        freed: Mutex::new(Vec::new()),
    });
    assert_eq!(host.compile_module(&[]), Ok(7));
    let wasm_fn = FastFunction::new_wasm(
        42,
        128,
        vec![FastValueKind::Int],
        FastValueKind::Int,
        Arc::new(FastIcTable::new(0, 0, 0, 0, 0, 0, Vec::new())),
        host.clone(),
    );
    assert_eq!(wasm_fn.entry_point_addr(), 42);
    assert_eq!(wasm_fn.code_bytes(), 128);
    assert_eq!(wasm_fn.tier(), 1);
    drop(wasm_fn);
    assert_eq!(host.freed.lock().unwrap().as_slice(), &[42]);
}

#[test]
fn aastore_ic_unloading_owner_dedup_and_target_invalidation_across_states() {
    let table = FastIcTable::new(0, 0, 0, 0, 3, 0, Vec::new());
    // Construct table with 1 AastoreIc slot via `with_extended`.
    let table_aa = FastIcTable::with_extended(0, 0, 0, 0, 1, 0, 3, 0, Vec::new());
    let aa0 = table_aa.aastores.first().expect("aastore slot 0");
    aa0.record_valid_pair(100, 200);
    aa0.record_valid_pair(300, 400);
    assert!(table_aa.references_type_ids(|tid| tid == 200));
    assert!(table_aa.references_type_ids(|tid| tid == 300));
    assert!(!table_aa.references_type_ids(|tid| tid == 999));
    table_aa.reset_for_unloaded_types(|tid| tid == 200);
    assert!(!table_aa.references_type_ids(|tid| tid == 200));
    assert!(table_aa.references_type_ids(|tid| tid == 300));

    // Owner deduplication: retaining the same Arc repeatedly stores it only once.
    let shared_owner: Arc<dyn Any + Send + Sync> = Arc::new(123u64);
    for _ in 0..8 {
        table.retain_owner(Arc::clone(&shared_owner));
    }
    assert_eq!(
        table
            .owners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .1
            .len(),
        1
    );

    // Target replacement & invalidation across DIRECT_FAST, POLYMORPHIC_FAST, and MEGAMORPHIC.
    let call0 = table.calls.first().expect("call slot 0");
    let call1 = table.calls.get(1).expect("call slot 1");
    let call2 = table.calls.get(2).expect("call slot 2");
    let epoch = table.call_epoch();
    assert!(table.try_populate_call(
        call0,
        epoch,
        CallIcTarget::DirectFast {
            fn_ptr: 0xAA01,
            owner: Arc::new(()),
        },
    ));
    assert!(table.try_populate_call(
        call1,
        epoch,
        CallIcTarget::PolymorphicFast {
            expected_type_id: 11,
            fn_ptr: 0xAA01,
            owner: Arc::new(()),
        },
    ));
    assert!(table.try_populate_call(
        call1,
        epoch,
        CallIcTarget::PolymorphicFast {
            expected_type_id: 12,
            fn_ptr: 0xBB02,
            owner: Arc::new(()),
        },
    ));
    // Populate call[2] past PIC_ENTRIES into MEGAMORPHIC containing 0xAA01.
    for (i, fn_addr) in [0xAA01usize, 0xCC01, 0xCC02, 0xCC03, 0xCC04]
        .into_iter()
        .enumerate()
    {
        assert!(table.try_populate_call(
            call2,
            epoch,
            CallIcTarget::PolymorphicFast {
                expected_type_id: u32::try_from(20 + i).expect("type id fits u32"),
                fn_ptr: fn_addr,
                owner: Arc::new(()),
            },
        ));
    }
    assert_eq!(call2.state_value(), CallIc::MEGAMORPHIC);

    let new_owner: Arc<dyn Any + Send + Sync> = Arc::new(());
    assert!(table.replace_target_addr(0xAA01, 0xDD99, &new_owner));
    assert!(!table.references_target_addr(0xAA01));
    assert!(table.references_target_addr(0xDD99));
    table.invalidate_target_addr(0xDD99);
    assert!(!table.references_target_addr(0xDD99));
    assert_eq!(call0.state_value(), CallIc::UNRESOLVED);
    assert_eq!(call1.state_value(), CallIc::POLYMORPHIC_FAST);
    assert_eq!(call2.state_value(), CallIc::MEGAMORPHIC);

    // Duplicate `insert_megamorphic` for an already-mapped `(ic, recv_tid) -> fn_ptr` must
    // short-circuit without rebuilding `CallIcMega` or growing `owners`.
    let dup_owner: Arc<dyn Any + Send + Sync> = Arc::new(999u64);
    assert!(table.insert_megamorphic(epoch, call2, 77, 0xEE01, Arc::clone(&dup_owner)));
    let owners_after_insert = table
        .owners
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .1
        .len();
    assert!(!table.insert_megamorphic(epoch, call2, 77, 0xEE01, Arc::clone(&dup_owner)));
    let owners_after_dup = table
        .owners
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .1
        .len();
    assert_eq!(owners_after_insert, owners_after_dup);
}
