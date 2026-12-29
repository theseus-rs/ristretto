#![expect(
    clippy::similar_names,
    clippy::too_many_lines,
    reason = "integration tests cover FastIcTable, inline caches, rejection_in, and branch instructions"
)]

use super::{TEST_HEAP_ABI as TEST_HEAP, stub_symbols};
use ristretto_classfile::attributes::{
    Attribute, Instruction, LookupSwitch, MaxLocals, MaxStack, TableSwitch,
};
use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, Method, MethodAccessFlags};
use ristretto_jit::Result;
use ristretto_jit::fast::{
    AastoreIc, AllocIc, CallIc, CallIcMega, CallIcTarget, FastCompiler, FastIcTable, FieldIc,
    IndyIc, LdcIc, MH_DISPATCH_ENTRIES, MhDispatchEntry, MhDispatchTable, StaticIc, TypeCheckIc,
};
use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::Ordering;

#[test]
fn fast_ic_table_and_inline_caches_comprehensive_lib_coverage() {
    // 1. Standalone IC structs: FieldIc, StaticIc, IndyIc, AllocIc, TypeCheckIc, LdcIc, AastoreIc.
    let field_ic = FieldIc::default();
    assert_eq!(field_ic.state.load(Ordering::Relaxed), FieldIc::UNRESOLVED);

    let static_ic = StaticIc::default();
    assert_eq!(
        static_ic.state.load(Ordering::Relaxed),
        StaticIc::UNRESOLVED
    );

    let indy_ic = IndyIc::default();
    assert!(!indy_ic.update_or_reset_fn_ptr(0x1000, Some(0x2000)));
    indy_ic.fn_ptr.store(0x1000, Ordering::Release);
    indy_ic.payload.store(0xAAAA, Ordering::Release);
    indy_ic
        .state
        .store(IndyIc::DIRECT_STATIC_FAST, Ordering::Release);
    assert!(indy_ic.update_or_reset_fn_ptr(0x1000, Some(0x2000)));
    assert_eq!(indy_ic.fn_ptr.load(Ordering::Acquire), 0x2000);
    assert!(!indy_ic.update_or_reset_fn_ptr(0x9999, Some(0x3000)));
    assert!(indy_ic.update_or_reset_fn_ptr(0x2000, None));
    assert_eq!(indy_ic.state.load(Ordering::Acquire), IndyIc::UNRESOLVED);

    let alloc_ic = AllocIc::default();
    assert_eq!(alloc_ic.state.load(Ordering::Relaxed), AllocIc::UNRESOLVED);

    let ldc_ic = LdcIc::default();
    assert_eq!(ldc_ic.value.load(Ordering::Relaxed), 0);

    let tc = TypeCheckIc::default();
    tc.record_positive_tid(0);
    tc.record_positive_tid(11);
    tc.record_positive_tid(11);
    tc.record_positive_tid(12);
    tc.record_positive_tid(13);
    tc.record_positive_tid(14);
    tc.record_positive_tid(15);
    tc.record_negative_tid(0);
    tc.record_negative_tid(21);
    tc.record_negative_tid(21);
    tc.record_negative_tid(22);
    tc.record_negative_tid(23);
    tc.record_negative_tid(24);
    tc.record_negative_tid(25);
    assert_eq!(tc.pos_tids[0].load(Ordering::Acquire), 11);
    assert_eq!(tc.neg_tids[0].load(Ordering::Acquire), 21);

    let aas = AastoreIc::default();
    aas.record_valid_pair(0, 5);
    aas.record_valid_pair(5, 0);
    aas.record_valid_pair(7, 9);
    aas.record_valid_pair(7, 9);
    aas.record_valid_pair(8, 10);
    aas.record_valid_pair(9, 11);
    assert_ne!(aas.pair0.load(Ordering::Relaxed), 0);

    // 2. CallIcMega null-address guards and builder dedup/zero-skip paths.
    // SAFETY: `0` is explicitly guarded as a safe no-op address by every CallIcMega helper.
    unsafe {
        assert!(CallIcMega::snapshot_hit_counts(0).is_empty());
        assert!(!CallIcMega::has_hit_at_least(0, 1));
        assert!(!CallIcMega::cost_scaled_hot(0, 1, 1));
        assert_eq!(CallIcMega::snapshot_tids(0, 4), [] as [u32; 0]);
    }
    let mega_empty = CallIcMega::build(&[(0, 0x1000), (5, 0)]);
    assert_ne!(mega_empty.table_addr(), 0);
    let mega_dup = CallIcMega::build(&[(10, 0x1000), (10, 0x2000), (20, 0x3000), (0, 0x4000)]);
    assert_ne!(mega_dup.table_addr(), 0);
    // SAFETY: `mega_dup` is alive for the duration of these queries.
    unsafe {
        let addr = mega_dup.table_addr();
        assert_eq!(CallIcMega::snapshot_tids(addr, 1).len(), 1);
        assert_eq!(CallIcMega::snapshot_tids(addr, 4).len(), 2);
        assert!(!CallIcMega::has_hit_at_least(addr, 1));
        assert!(!CallIcMega::cost_scaled_hot(addr, 1, 1));
        let counts = CallIcMega::snapshot_hit_counts(addr);
        assert!(counts.is_empty());
    }

    // 3. CallIc direct / PIC / megamorphic / MH_FAST transitions, replacements, and invalidations.
    let standalone = CallIc::default();
    assert_eq!(standalone.observed_pic_type_ids(), [] as [u32; 0]);
    assert_eq!(
        standalone.hot_megamorphic_targets(4).0,
        [] as [(u32, u32); 0]
    );
    standalone.reset();

    let table = FastIcTable::with_extended(1, 1, 1, 1, 1, 1, 6, 1, Vec::new());
    let ep = table.call_epoch();
    let owner_a: Arc<dyn Any + Send + Sync> = Arc::new(1u8);
    let owner_b: Arc<dyn Any + Send + Sync> = Arc::new(2u8);

    // Query without call_site_locations set -> covers missing locations early returns!
    assert_eq!(table.observed_call_receivers_at(0), [] as [u32; 0]);
    assert!(!table.is_call_site_megamorphic_at(0));
    assert_eq!(
        table.hot_megamorphic_targets_at(0, 4).0,
        [] as [(u32, u32); 0]
    );
    assert_eq!(
        table.all_megamorphic_profiles(4),
        [] as [(usize, u32, Vec<(u32, u32)>); 0]
    );
    assert!(!table.any_guarded_miss_site_matching(|_, _| true));

    // Slot 0: DirectFast -> replace -> invalidate
    assert!(table.calls.len() >= 6);
    let c0 = &table.calls[0];
    assert!(table.try_populate_call(
        c0,
        ep,
        CallIcTarget::DirectFast {
            fn_ptr: 0x1000,
            owner: Arc::clone(&owner_a),
        },
    ));
    assert!(!table.try_populate_call(c0, ep, CallIcTarget::NoopInit));
    assert!(table.references_target_addr(0x1000));
    assert!(!table.replace_target_addr(0, 0x2000, &owner_b));
    assert!(!table.replace_target_addr(0x1000, 0, &owner_b));
    assert!(!table.replace_target_addr(0x1000, 0x1000, &owner_b));
    assert!(table.replace_target_addr(0x1000, 0x1010, &owner_b));
    assert!(table.references_target_addr(0x1010));
    table.invalidate_target_addr(0x1010);
    assert!(!table.references_target_addr(0x1010));

    // Slot 1: PolymorphicFast (2 targets -> update existing tid -> partial replace -> partial invalidate -> full invalidate)
    let c1 = &table.calls[1];
    let ep1 = table.call_epoch();
    assert!(table.try_populate_call(
        c1,
        ep1,
        CallIcTarget::PolymorphicFast {
            expected_type_id: 101,
            fn_ptr: 0x2001,
            owner: Arc::clone(&owner_a),
        },
    ));
    assert!(table.try_populate_call(
        c1,
        ep1,
        CallIcTarget::PolymorphicFast {
            expected_type_id: 102,
            fn_ptr: 0x2002,
            owner: Arc::clone(&owner_a),
        },
    ));
    // Re-inserting existing tid 101 is an idempotent no-op returning true!
    assert!(table.try_populate_call(
        c1,
        ep1,
        CallIcTarget::PolymorphicFast {
            expected_type_id: 101,
            fn_ptr: 0x2011,
            owner: Arc::clone(&owner_b),
        },
    ));
    assert_eq!(c1.observed_pic_type_ids(), vec![101, 102]);
    // Replace only 0x2001 (leaving 0x2002 untouched -> covers `next_count += 1` non-matching branch!)
    assert!(table.replace_target_addr(0x2001, 0x2021, &owner_b));
    assert!(table.references_target_addr(0x2021));
    assert!(table.references_target_addr(0x2002));
    // Invalidate 0x2021 (1 remains) then 0x2002 (resets to UNRESOLVED!)
    table.invalidate_target_addr(0x2021);
    assert!(table.references_target_addr(0x2002));
    table.invalidate_target_addr(0x2002);
    assert!(!table.references_target_addr(0x2002));

    // Slot 2: Megamorphic (promote past PIC_ENTRIES=4 -> insert duplicate -> partial replace -> partial & full invalidate)
    let c2 = &table.calls[2];
    let ep2 = table.call_epoch();
    for i in 0..5u32 {
        assert!(table.try_populate_call(
            c2,
            ep2,
            CallIcTarget::PolymorphicFast {
                expected_type_id: 200 + i,
                fn_ptr: 0x3000 + usize::try_from(i).unwrap_or(0) * 16,
                owner: Arc::clone(&owner_a),
            },
        ));
    }
    // Duplicate (tid, fn_ptr) in megamorphic returns false!
    assert!(!table.insert_megamorphic(ep2, c2, 200, 0x3000, Arc::clone(&owner_a)));
    // Zero tid / zero fn_ptr / stale epoch rejected
    assert!(!table.insert_megamorphic(ep2, c2, 0, 0x3999, Arc::clone(&owner_a)));
    assert!(!table.insert_megamorphic(ep2, c2, 299, 0, Arc::clone(&owner_a)));
    assert!(!table.insert_megamorphic(ep2 + 5, c2, 299, 0x3999, Arc::clone(&owner_a)));
    // Test foreign CallIc with both lower and higher addresses in `upsert_mh_dispatch` (hits call_ic_index ptr < base!)
    let low_foreign = Box::new(CallIc::default());
    assert!(!table.upsert_mh_dispatch(
        ep2,
        &low_foreign,
        MhDispatchEntry {
            key_ptr: 0x10,
            fn_ptr: 0x3999,
            flags: 0,
            ..MhDispatchEntry::default()
        },
        Arc::clone(&owner_a),
    ));
    // Replace one target in megamorphic, then invalidate one target (partial), then non-matching target
    assert!(table.replace_target_addr(0x3000, 0x3008, &owner_b));
    assert!(table.references_target_addr(0x3008));
    table.invalidate_target_addr(0x3008);
    assert!(!table.references_target_addr(0x3008));
    assert!(table.references_target_addr(0x3010));

    // Slot 3: MH_FAST (fill entries, update existing, overflow, partial replace, partial invalidate, full invalidate)
    let c3 = &table.calls[3];
    let ep3 = table.call_epoch();
    let mk_mh = |key_ptr: usize, fn_ptr: usize| MhDispatchEntry {
        key_ptr,
        fn_ptr,
        flags: 0,
        ..MhDispatchEntry::default()
    };
    assert!(!table.upsert_mh_dispatch(ep3, c3, mk_mh(0, 0x4000), Arc::clone(&owner_a)));
    assert!(!table.upsert_mh_dispatch(ep3, &standalone, mk_mh(0x10, 0x4000), Arc::clone(&owner_a)));
    for i in 0..MH_DISPATCH_ENTRIES {
        assert!(table.upsert_mh_dispatch(
            ep3,
            c3,
            mk_mh(0x5000 + i * 8, 0x4000 + i * 16),
            Arc::clone(&owner_a),
        ));
    }
    assert!(table.upsert_mh_dispatch(ep3, c3, mk_mh(0x5000, 0x4000), Arc::clone(&owner_a)));
    assert!(!table.upsert_mh_dispatch(ep3, c3, mk_mh(0x9999, 0x4999), Arc::clone(&owner_a)));
    assert!(!table.upsert_mh_dispatch(ep3 + 1, c3, mk_mh(0x5000, 0x4000), Arc::clone(&owner_a)));
    // Replace 0x4000 (other MH entries kept -> covers `next.len += 1` non-matching branch!)
    assert!(table.replace_target_addr(0x4000, 0x4008, &owner_b));
    assert!(table.references_target_addr(0x4008));
    // Partial invalidate of MH entry
    table.invalidate_target_addr(0x4008);
    assert!(!table.references_target_addr(0x4008));
    assert!(table.references_target_addr(0x4010));
    // Full invalidate of remaining MH entries
    for i in 1..MH_DISPATCH_ENTRIES {
        table.invalidate_target_addr(0x4000 + i * 16);
    }
    assert_eq!(c3.state.load(Ordering::Acquire), CallIc::UNRESOLVED);

    // Slot 4: Populate IndyIc in table and test replace/invalidate via table!
    table.indys[0].fn_ptr.store(0x6000, Ordering::Release);
    table.indys[0].payload.store(0xBBBB, Ordering::Release);
    table.indys[0]
        .state
        .store(IndyIc::DIRECT_STATIC_FAST, Ordering::Release);
    assert!(table.replace_target_addr(0x6000, 0x6008, &owner_b));
    assert_eq!(table.indys[0].fn_ptr.load(Ordering::Acquire), 0x6008);
    table.invalidate_target_addr(0x6008);
    assert_eq!(
        table.indys[0].state.load(Ordering::Acquire),
        IndyIc::UNRESOLVED
    );

    // Slot 5: Guarded miss + call_site_locations + megamorphic profiles + bundled sub-tables!
    let c5 = &table.calls[5];
    let ep5 = table.call_epoch();
    assert!(table.try_populate_call(
        c5,
        ep5,
        CallIcTarget::PolymorphicFast {
            expected_type_id: 501,
            fn_ptr: 0x7001,
            owner: Arc::clone(&owner_a),
        },
    ));
    c5.mark_guarded_miss();
    table.set_call_site_locations(vec![
        (0, 0xAAA0, 10),
        (0, 0xAAA0, 20),
        (0, 0xAAA0, 30),
        (0, 0xAAA0, 40),
        (0, 0xAAA0, 50),
        (0, 0xAAA0, 60),
    ]);
    assert!(table.call_site_location(2).is_some());
    assert!(table.is_call_site_megamorphic_at(30));
    assert_eq!(table.observed_call_receivers_at(30), [] as [u32; 0]);
    assert_ne!(table.observed_call_receivers_at(60), [] as [u32; 0]);
    assert_ne!(
        table.observed_all_call_receivers_for_method(0xAAA0, 30, 2),
        [] as [u32; 0]
    );
    assert_ne!(
        table.observed_all_guarded_miss_call_receivers_for_method(0xAAA0, 60, 2),
        [] as [u32; 0]
    );
    assert!(table.has_guarded_miss_sites());
    assert!(table.has_populated_guarded_miss());
    assert!(table.any_guarded_miss_site_matching(|m, bci| m == 0xAAA0 && bci == 60));
    let _ = table.all_megamorphic_profiles(2);

    // Bundled sub-table covering delegation across ALL query, signal, profile, replace, and unload APIs!
    let sub_empty = Arc::new(FastIcTable::new(0, 0, 0, 0, 1, 0, Vec::new()));
    let sub = Arc::new(FastIcTable::new(0, 0, 0, 0, 2, 0, Vec::new()));
    sub.set_call_site_locations(vec![(0, 0xBBB0, 10), (0, 0xBBB0, 30)]);
    assert!(sub.calls.len() >= 2);
    let sc0 = &sub.calls[0];
    let sc1 = &sub.calls[1];
    let sep = sub.call_epoch();
    sc0.mark_guarded_miss();
    assert!(sub.try_populate_call(
        sc0,
        sep,
        CallIcTarget::PolymorphicFast {
            expected_type_id: 801,
            fn_ptr: 0x8001,
            owner: Arc::clone(&owner_a),
        },
    ));
    for i in 0..5u32 {
        assert!(sub.try_populate_call(
            sc1,
            sep,
            CallIcTarget::PolymorphicFast {
                expected_type_id: 900 + i,
                fn_ptr: 0x8100 + usize::try_from(i).unwrap_or(0) * 16,
                owner: Arc::clone(&owner_a),
            },
        ));
    }
    sub.mark_pic_miss_reopt_ready();
    // SAFETY: `sub` is alive and pointers refer to its internal `AtomicU32`s.
    unsafe {
        (*sub.mega_profile_ready_ptr()).store(1, Ordering::Release);
        (*sub.t1_promote_ready_ptr()).store(1, Ordering::Release);
    }

    let root = Arc::new(FastIcTable::new(0, 0, 0, 0, 1, 0, Vec::new()));
    root.set_call_site_locations(vec![(0, 0xAAA0, 30)]);
    root.set_bundled_ic_tables(
        vec![Arc::clone(&sub_empty), Arc::clone(&sub)],
        vec![0xC001],
        vec![0xD001],
    );
    assert_eq!(root.bundled_method_ptrs(), &[0xD001]);
    assert!(root.any_guarded_miss_site_matching(|m, bci| m == 0xBBB0 && bci == 10));
    assert!(sub.has_guarded_miss_sites());
    assert!(!root.has_guarded_miss_sites());
    assert!(root.has_populated_guarded_miss());
    assert!(root.has_megamorphic_sites());
    assert!(root.is_call_site_megamorphic_for_method(0xBBB0, 30));
    assert_ne!(
        root.observed_call_receivers_for_method(0xBBB0, 10),
        [] as [u32; 0]
    );
    assert_ne!(
        root.observed_all_call_receivers_for_method(0xBBB0, 30, 2),
        [] as [u32; 0]
    );
    let _ = root.all_megamorphic_profiles(2);
    let _ = root.bundled_root_method_ptrs();
    assert!(!root.has_hot_megamorphic_profile_above(10));
    assert!(!root.has_hot_megamorphic_profile_cost_scaled(10, 2));
    assert!(root.references_target_addr(0x8001));
    assert!(root.references_type_ids(|tid| tid == 801));
    assert!(root.references_type_ids(|tid| tid == 900));
    assert!(root.has_any_reopt_ready());
    assert!(root.take_pic_miss_reopt_ready());
    assert!(root.take_mega_profile_ready());
    assert!(sub.take_t1_promote_ready());
    assert!(!root.take_t1_promote_ready());
    assert!(root.try_claim_safepoint_tier2_check());
    assert!(!root.try_claim_safepoint_tier2_check());
    assert!(root.replace_target_addr(0x8001, 0x8009, &owner_b));
    assert!(root.references_target_addr(0x8009));
    root.invalidate_target_addr(0x8009);
    assert!(!root.references_target_addr(0x8009));
    root.reset_for_unloaded_types(|tid| tid == 900);
    root.reset_calls();
    root.clear_owners_recursive();

    // Also test `set_bundled_ic_tables` with empty slices!
    let empty_root = FastIcTable::new(0, 0, 0, 0, 0, 0, Vec::new());
    empty_root.set_bundled_ic_tables(Vec::new(), Vec::new(), Vec::new());
    assert_eq!(empty_root.bundled_method_ptrs(), [] as [usize; 0]);
    assert_eq!(MhDispatchTable::default().len, 0);
}

#[test]
fn rejection_in_and_all_branch_and_switch_instructions_lib_coverage() -> Result<()> {
    // 1. Cover every branch of `ristretto_jit::rejection_in` in the library crate.
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("RejTest")?;
    let code_idx = cp.add_utf8("Code")?;
    let name_idx = cp.add_utf8("m")?;
    let valid_desc = cp.add_utf8("()V")?;
    let bad_desc = cp.add_utf8("not-a-descriptor")?;
    let huge_args_desc = cp.add_utf8(format!("({})V", "I".repeat(255)))?;

    let mk = |flags, desc_idx, attrs| Method {
        access_flags: flags,
        name_index: name_idx,
        descriptor_index: desc_idx,
        attributes: attrs,
    };
    let cf = ClassFile {
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: cp.clone(),
        this_class,
        ..Default::default()
    };

    // Native
    let r =
        ristretto_jit::rejection_in(&cf, &mk(MethodAccessFlags::NATIVE, valid_desc, Vec::new()));
    assert_eq!(r.map(|x| x.reason), Some("native_method"));

    // Abstract
    let r = ristretto_jit::rejection_in(
        &cf,
        &mk(MethodAccessFlags::ABSTRACT, valid_desc, Vec::new()),
    );
    assert_eq!(r.map(|x| x.reason), Some("abstract_method"));

    // Missing code
    let r =
        ristretto_jit::rejection_in(&cf, &mk(MethodAccessFlags::STATIC, valid_desc, Vec::new()));
    assert_eq!(r.map(|x| x.reason), Some("missing_code"));

    // Empty code
    let empty_code = Attribute::Code {
        name_index: code_idx,
        max_stack: 0,
        max_locals: 0,
        code: Vec::new(),
        exception_table: Vec::new(),
        attributes: Vec::new(),
    };
    let r = ristretto_jit::rejection_in(
        &cf,
        &mk(MethodAccessFlags::STATIC, valid_desc, vec![empty_code]),
    );
    assert_eq!(r.map(|x| x.reason), Some("empty_code"));

    let ret_code = || Attribute::Code {
        name_index: code_idx,
        max_stack: 1,
        max_locals: 1,
        code: vec![Instruction::Return],
        exception_table: Vec::new(),
        attributes: Vec::new(),
    };

    // Invalid descriptor index (999)
    let r = ristretto_jit::rejection_in(&cf, &mk(MethodAccessFlags::STATIC, 999, vec![ret_code()]));
    assert_eq!(r.map(|x| x.reason), Some("invalid_descriptor"));

    // Malformed descriptor syntax
    let r = ristretto_jit::rejection_in(
        &cf,
        &mk(MethodAccessFlags::STATIC, bad_desc, vec![ret_code()]),
    );
    assert_eq!(r.map(|x| x.reason), Some("invalid_descriptor"));

    // Too many arguments (> 255: 255 params + implicit `this` receiver on non-static method)
    let r = ristretto_jit::rejection_in(
        &cf,
        &mk(MethodAccessFlags::PUBLIC, huge_args_desc, vec![ret_code()]),
    );
    assert_eq!(r.map(|x| x.reason), Some("too_many_arguments"));

    // Huge method (>= 8000 bytes)
    let mut huge_insns = vec![Instruction::Nop; 8005];
    huge_insns.push(Instruction::Return);
    let huge_code = Attribute::Code {
        name_index: code_idx,
        max_stack: 1,
        max_locals: 1,
        code: huge_insns,
        exception_table: Vec::new(),
        attributes: Vec::new(),
    };
    let r = ristretto_jit::rejection_in(
        &cf,
        &mk(MethodAccessFlags::STATIC, valid_desc, vec![huge_code]),
    );
    assert_eq!(r.map(|x| x.reason), Some("huge_method"));

    // Unsupported Jsr / Ret
    let jsr_code = Attribute::Code {
        name_index: code_idx,
        max_stack: 1,
        max_locals: 1,
        code: vec![Instruction::Jsr(3), Instruction::Ret(0)],
        exception_table: Vec::new(),
        attributes: Vec::new(),
    };
    let r = ristretto_jit::rejection_in(
        &cf,
        &mk(MethodAccessFlags::STATIC, valid_desc, vec![jsr_code]),
    );
    assert_eq!(r.map(|x| x.reason), Some("unsupported_instruction"));

    // Eligible method
    assert!(
        ristretto_jit::rejection_in(
            &cf,
            &mk(MethodAccessFlags::STATIC, valid_desc, vec![ret_code()])
        )
        .is_none()
    );

    // 2. Compile a method exercising ALL 16 conditional branches, goto, goto_w, tableswitch &
    //    lookupswitch (with non-empty operand stack so switch forwarding blocks are exercised!).
    let mut pool = ConstantPool::default();
    let cls = pool.add_class("BranchLibCov")?;
    let c_idx = pool.add_utf8("Code")?;
    let m_name = pool.add_utf8("branches")?;
    let m_desc = pool.add_utf8("(IILjava/lang/Object;Ljava/lang/Object;)I")?;
    let insns = vec![
        Instruction::Iload_0,
        Instruction::Ifeq(3),
        Instruction::Iload_0,
        Instruction::Ifne(3),
        Instruction::Iload_0,
        Instruction::Iflt(3),
        Instruction::Iload_0,
        Instruction::Ifge(3),
        Instruction::Iload_0,
        Instruction::Ifgt(3),
        Instruction::Iload_0,
        Instruction::Ifle(3),
        Instruction::Iload_0,
        Instruction::Iload_1,
        Instruction::If_icmpeq(3),
        Instruction::Iload_0,
        Instruction::Iload_1,
        Instruction::If_icmpne(3),
        Instruction::Iload_0,
        Instruction::Iload_1,
        Instruction::If_icmplt(3),
        Instruction::Iload_0,
        Instruction::Iload_1,
        Instruction::If_icmpge(3),
        Instruction::Iload_0,
        Instruction::Iload_1,
        Instruction::If_icmpgt(3),
        Instruction::Iload_0,
        Instruction::Iload_1,
        Instruction::If_icmple(3),
        Instruction::Aload_2,
        Instruction::Aload_3,
        Instruction::If_acmpeq(3),
        Instruction::Aload_2,
        Instruction::Aload_3,
        Instruction::If_acmpne(3),
        Instruction::Aload_2,
        Instruction::Ifnull(3),
        Instruction::Aload_3,
        Instruction::Ifnonnull(3),
        Instruction::Goto(3),
        Instruction::Goto_w(5),
        // Tableswitch with non-empty operand stack (pushes extra Iconst_5 below key!)
        Instruction::Iconst_5,
        Instruction::Iload_0,
        Instruction::Tableswitch(Box::new(TableSwitch {
            default: 0,
            low: -1,
            high: 1,
            offsets: vec![0, 0, 0],
        })),
        // Pop/use pushed value + Lookupswitch with non-empty operand stack
        Instruction::Iload_1,
        Instruction::Lookupswitch(Box::new(LookupSwitch {
            default: 0,
            pairs: indexmap::indexmap! { -10 => 0, 42 => 0 },
        })),
        Instruction::Ireturn,
    ];
    // Fix switch offsets dynamically so each switch jumps to the instruction immediately after it.
    let mut fixed = insns;
    let pcs: Vec<usize> = Instruction::with_offsets(&fixed).map(|(p, _)| p).collect();
    let ts_idx = fixed
        .iter()
        .position(|i| matches!(i, Instruction::Tableswitch(_)))
        .expect("tableswitch");
    let ts_delta = i32::try_from(pcs[ts_idx + 1] - pcs[ts_idx])?;
    fixed[ts_idx] = Instruction::Tableswitch(Box::new(TableSwitch {
        default: ts_delta,
        low: -1,
        high: 1,
        offsets: vec![ts_delta, ts_delta, ts_delta],
    }));
    let ls_idx = fixed
        .iter()
        .position(|i| matches!(i, Instruction::Lookupswitch(_)))
        .expect("lookupswitch");
    let ls_delta = i32::try_from(pcs[ls_idx + 1] - pcs[ls_idx])?;
    fixed[ls_idx] = Instruction::Lookupswitch(Box::new(LookupSwitch {
        default: ls_delta,
        pairs: indexmap::indexmap! { -10 => ls_delta, 42 => ls_delta },
    }));

    let max_stack = fixed.max_stack(&pool)?;
    let mut method = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: m_name,
        descriptor_index: m_desc,
        attributes: Vec::new(),
    };
    let max_locals = fixed.max_locals(&pool, &method)?;
    method.attributes.push(Attribute::Code {
        name_index: c_idx,
        max_stack,
        max_locals,
        code: fixed,
        exception_table: Vec::new(),
        attributes: Vec::new(),
    });
    let branch_cf = ClassFile {
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: pool,
        this_class: cls,
        methods: vec![method],
        ..Default::default()
    };
    let compiler = FastCompiler::new()?;
    let syms = stub_symbols();
    let compiled = compiler.compile(
        &branch_cf,
        &branch_cf.methods[0],
        0x1000,
        0x2000,
        TEST_HEAP,
        &syms,
    )?;
    assert!(compiled.code_bytes() > 0);
    Ok(())
}
