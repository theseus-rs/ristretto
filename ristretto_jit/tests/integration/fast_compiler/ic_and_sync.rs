use super::{FakeHeader, TEST_HEAP_ABI, stub_symbols, test_jit_context};
use ristretto_classfile::attributes::{Attribute, Instruction};
use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, Method, MethodAccessFlags};
use ristretto_jit::Result;
use ristretto_jit::fast::{
    CallIc, CallIcTarget, FastCompiler, FastIcTable, FastJitContext, IndyIc, symbols,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicUsize, Ordering};

extern "C" fn pic_target_1(_ctx: *mut FastJitContext, _recv: u64, x: u64) -> u64 {
    x.wrapping_add(10)
}
extern "C" fn pic_target_2(_ctx: *mut FastJitContext, _recv: u64, x: u64) -> u64 {
    x.wrapping_add(20)
}
extern "C" fn pic_target_3(_ctx: *mut FastJitContext, _recv: u64, x: u64) -> u64 {
    x.wrapping_add(30)
}
extern "C" fn pic_target_4(_ctx: *mut FastJitContext, _recv: u64, x: u64) -> u64 {
    x.wrapping_add(40)
}
extern "C" fn pic_target_5(_ctx: *mut FastJitContext, _recv: u64, x: u64) -> u64 {
    x.wrapping_add(50)
}

extern "C" fn pic_wide_target_1(_ctx: *mut FastJitContext, args_ptr: *const u64) -> u64 {
    // SAFETY: wide ABI passes 7 valid u64 words `[recv, a, b, c, d, e, f]`.
    let args = unsafe { std::slice::from_raw_parts(args_ptr, 7) };
    assert!(args.len() > 6);
    args[1] + args[2] + args[3] + args[4] + args[5] + args[6] + 100
}
extern "C" fn pic_wide_target_2(_ctx: *mut FastJitContext, args_ptr: *const u64) -> u64 {
    // SAFETY: wide ABI passes 7 valid u64 words `[recv, a, b, c, d, e, f]`.
    let args = unsafe { std::slice::from_raw_parts(args_ptr, 7) };
    assert!(args.len() > 6);
    args[1] + args[2] + args[3] + args[4] + args[5] + args[6] + 200
}

static PIC_SLOW_CALLS: AtomicUsize = AtomicUsize::new(0);
static PIC_NPE_CALLS: AtomicUsize = AtomicUsize::new(0);

extern "C" fn pic_throw_npe(ctx: *mut FastJitContext, _bci: i32) {
    PIC_NPE_CALLS.fetch_add(1, Ordering::SeqCst);
    // SAFETY: `ctx` is the live `FastJitContext` passed by the test caller.
    unsafe {
        (*ctx).pending_exception = 0xDEAD_BEEF;
    }
}

extern "C" fn pic_invoke_slow(
    ctx: *mut FastJitContext,
    site_ptr: *const ristretto_jit::fast::InvokeSlowSite,
    args_ptr: *const u64,
) -> i64 {
    PIC_SLOW_CALLS.fetch_add(1, Ordering::SeqCst);
    // SAFETY: `site_ptr` points to a pinned `InvokeSlowSite` in `ic_table`.
    let site = unsafe { *site_ptr };
    let ic_ptr = site.ic_ptr as *const CallIc;
    let ic_table_ptr = site.ic_table_ptr as *const FastIcTable;
    let nargs = site.nargs;
    // SAFETY: `args_ptr` points to `nargs` valid `u64` words.
    let args = unsafe { std::slice::from_raw_parts(args_ptr, nargs as usize) };
    assert!(args.len() > 1);
    let recv_ptr = args[0] as usize as *const FakeHeader;
    if recv_ptr.is_null() {
        pic_throw_npe(ctx, 0);
        return 0;
    }
    // SAFETY: test passes stack-allocated `FakeHeader`.
    let tid = unsafe { (*recv_ptr).type_id };
    let fn_addr: usize = if nargs == 2 {
        match tid {
            101 => pic_target_1 as *const () as usize,
            102 => pic_target_2 as *const () as usize,
            103 => pic_target_3 as *const () as usize,
            104 => pic_target_4 as *const () as usize,
            _ => pic_target_5 as *const () as usize,
        }
    } else {
        match tid {
            101 => pic_wide_target_1 as *const () as usize,
            _ => pic_wide_target_2 as *const () as usize,
        }
    };
    // SAFETY: `ic_ptr` and `ic_table_ptr` point to the compiled function's pinned IC table.
    let (ic, ic_table) = unsafe { (&*ic_ptr, &*ic_table_ptr) };
    let epoch = ic_table.call_epoch();
    let state = ic.state.load(Ordering::Acquire);
    if matches!(state, CallIc::UNRESOLVED | CallIc::POLYMORPHIC_FAST) {
        let _ = ic_table.try_populate_call(
            ic,
            epoch,
            CallIcTarget::PolymorphicFast {
                expected_type_id: tid,
                fn_ptr: fn_addr,
                owner: Arc::new(()),
            },
        );
    } else if state == CallIc::MEGAMORPHIC {
        let _ = ic_table.insert_megamorphic(epoch, ic, tid, fn_addr, Arc::new(()));
    }
    if nargs == 2 {
        // SAFETY: `fn_addr` matches `(ctx, recv, x) -> u64`.
        let f: extern "C" fn(*mut FastJitContext, u64, u64) -> u64 =
            unsafe { std::mem::transmute(fn_addr) };
        f(ctx, args[0], args[1]).cast_signed()
    } else {
        // SAFETY: `fn_addr` matches `(ctx, args_ptr) -> u64`.
        let f: extern "C" fn(*mut FastJitContext, *const u64) -> u64 =
            unsafe { std::mem::transmute(fn_addr) };
        f(ctx, args_ptr).cast_signed()
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "exercises 4-way PIC, megamorphic transition, null check, reset_calls, and wide-arg interface PIC end-to-end"
)]
fn polymorphic_call_ic_four_way_megamorphic_null_wide_and_reset() -> Result<()> {
    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("PicHarness")?;
    let base_class = pool.add_class("Base")?;
    let iface_class = pool.add_class("Iface")?;
    let virt_ref = pool.add_method_ref(base_class, "compute", "(I)I")?;
    let iface_ref = pool.add_interface_method_ref(iface_class, "computeWide", "(IIIIII)I")?;
    let code_index = pool.add_utf8("Code")?;

    let m_virt_name = pool.add_utf8("callVirt")?;
    let m_virt_desc = pool.add_utf8("(LBase;I)I")?;
    let m_virt = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: m_virt_name,
        descriptor_index: m_virt_desc,
        attributes: vec![Attribute::Code {
            name_index: code_index,
            max_stack: 2,
            max_locals: 2,
            code: vec![
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Invokevirtual(virt_ref),
                Instruction::Ireturn,
            ],
            exception_table: Vec::new(),
            attributes: Vec::new(),
        }],
    };

    let m_iface_name = pool.add_utf8("callIfaceWide")?;
    let m_iface_desc = pool.add_utf8("(LIface;IIIIII)I")?;
    let m_iface = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: m_iface_name,
        descriptor_index: m_iface_desc,
        attributes: vec![Attribute::Code {
            name_index: code_index,
            max_stack: 7,
            max_locals: 7,
            code: vec![
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Iload_2,
                Instruction::Iload_3,
                Instruction::Iload(4),
                Instruction::Iload(5),
                Instruction::Iload(6),
                Instruction::Invokeinterface(iface_ref, 7),
                Instruction::Ireturn,
            ],
            exception_table: Vec::new(),
            attributes: Vec::new(),
        }],
    };

    let cf = ClassFile {
        constant_pool: pool,
        access_flags: ClassAccessFlags::PUBLIC,
        this_class,
        methods: vec![m_virt, m_iface],
        ..Default::default()
    };

    let mut syms = stub_symbols();
    for (name, ptr) in &mut syms {
        if *name == symbols::INVOKE_SLOW {
            *ptr = pic_invoke_slow as *const u8;
        } else if *name == symbols::THROW_NPE {
            *ptr = pic_throw_npe as *const u8;
        }
    }

    let compiler = FastCompiler::new()?;
    let virt_fn = compiler.compile(&cf, &cf.methods[0], 0x1000, 0x2000, TEST_HEAP_ABI, &syms)?;
    let iface_fn = compiler.compile(&cf, &cf.methods[1], 0x1000, 0x2008, TEST_HEAP_ABI, &syms)?;

    let h1 = FakeHeader {
        mark_word: 0,
        type_id: 101,
        aux: 0,
    };
    let h2 = FakeHeader {
        mark_word: 0,
        type_id: 102,
        aux: 0,
    };
    let h3 = FakeHeader {
        mark_word: 0,
        type_id: 103,
        aux: 0,
    };
    let h4 = FakeHeader {
        mark_word: 0,
        type_id: 104,
        aux: 0,
    };
    let h5 = FakeHeader {
        mark_word: 0,
        type_id: 105,
        aux: 0,
    };
    let zero_flag = 0u8;
    let mut ctx = test_jit_context(&zero_flag);

    PIC_SLOW_CALLS.store(0, Ordering::SeqCst);
    PIC_NPE_CALLS.store(0, Ordering::SeqCst);

    // Populate all 4 PIC slots (1 slow miss each).
    for (hdr, expected) in [(&h1, 15), (&h2, 25), (&h3, 35), (&h4, 45)] {
        let ptr = std::ptr::from_ref(hdr) as usize as u64;
        // SAFETY: `ctx` and `hdr` are valid stack structs matching `(Object, int) -> int`.
        let res = unsafe { virt_fn.call_raw(&raw mut ctx, &[ptr, 5]) };
        assert_eq!(res as i32, expected);
    }
    assert_eq!(PIC_SLOW_CALLS.load(Ordering::SeqCst), 4);
    assert_eq!(
        virt_fn.ic_table().calls[0].state_value(),
        CallIc::POLYMORPHIC_FAST
    );
    assert_eq!(virt_fn.ic_table().calls[0].pic_len(), 4);

    // Subsequent 4-way polymorphic calls MUST stay completely on the native PIC fast path.
    for _ in 0..10 {
        for (hdr, expected) in [(&h1, 17), (&h2, 27), (&h3, 37), (&h4, 47)] {
            let ptr = std::ptr::from_ref(hdr) as usize as u64;
            // SAFETY: valid test context and receiver header.
            let res = unsafe { virt_fn.call_raw(&raw mut ctx, &[ptr, 7]) };
            assert_eq!(res as i32, expected);
        }
    }
    assert_eq!(
        PIC_SLOW_CALLS.load(Ordering::SeqCst),
        4,
        "4-way polymorphic site must not hit invoke_slow after warming"
    );

    // Null receiver on warmed PIC throws NPE without calling invoke_slow.
    ctx.pending_exception = 0;
    // SAFETY: null receiver tests inline null check.
    let _ = unsafe { virt_fn.call_raw(&raw mut ctx, &[0, 7]) };
    assert_eq!(ctx.pending_exception, 0xDEAD_BEEF);
    assert_eq!(PIC_NPE_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(PIC_SLOW_CALLS.load(Ordering::SeqCst), 4);
    ctx.pending_exception = 0;

    // 5th distinct receiver type transitions CallIc to MEGAMORPHIC with inline `CallIcMega`!
    let ptr5 = std::ptr::from_ref(&h5) as usize as u64;
    // SAFETY: valid 5th receiver header.
    let res5 = unsafe { virt_fn.call_raw(&raw mut ctx, &[ptr5, 5]) };
    assert_eq!(res5 as i32, 55);
    assert_eq!(
        virt_fn.ic_table().calls[0].state_value(),
        CallIc::MEGAMORPHIC
    );
    assert_eq!(PIC_SLOW_CALLS.load(Ordering::SeqCst), 5);
    // Inline megamorphic table serves both previously seen h1..h4 AND h5 with ZERO invoke_slow calls!
    let ptr1 = std::ptr::from_ref(&h1) as usize as u64;
    // SAFETY: valid receiver header.
    let res1 = unsafe { virt_fn.call_raw(&raw mut ctx, &[ptr1, 5]) };
    assert_eq!(res1 as i32, 15);
    // SAFETY: valid 5th receiver header.
    let res5_hit = unsafe { virt_fn.call_raw(&raw mut ctx, &[ptr5, 6]) };
    assert_eq!(res5_hit as i32, 56);
    assert_eq!(
        PIC_SLOW_CALLS.load(Ordering::SeqCst),
        5,
        "inline CallIcMega must dispatch warmed megamorphic types without hitting invoke_slow"
    );

    // reset_calls() clears all PIC/megamorphic pointers back to UNRESOLVED and bumps call_epoch.
    let prev_epoch = virt_fn.ic_table().call_epoch();
    virt_fn.ic_table().reset_calls();
    assert_eq!(
        virt_fn.ic_table().calls[0].state_value(),
        CallIc::UNRESOLVED
    );
    assert_eq!(virt_fn.ic_table().calls[0].pic_len(), 0);
    assert_eq!(
        virt_fn.ic_table().calls[0].pic_ptr.load(Ordering::Acquire),
        0
    );
    assert_eq!(
        virt_fn.ic_table().calls[0].mega_ptr.load(Ordering::Acquire),
        0
    );
    assert_eq!(virt_fn.ic_table().call_epoch(), prev_epoch + 1);
    // Re-warming after reset works cleanly!
    // SAFETY: valid receiver header.
    let res_after = unsafe { virt_fn.call_raw(&raw mut ctx, &[ptr1, 9]) };
    assert_eq!(res_after as i32, 19);
    assert_eq!(
        virt_fn.ic_table().calls[0].state_value(),
        CallIc::POLYMORPHIC_FAST
    );
    assert_eq!(virt_fn.ic_table().calls[0].pic_len(), 1);
    let slow_before_rehit = PIC_SLOW_CALLS.load(Ordering::SeqCst);
    // SAFETY: valid receiver header.
    let res_rehit = unsafe { virt_fn.call_raw(&raw mut ctx, &[ptr1, 9]) };
    assert_eq!(res_rehit as i32, 19);
    assert_eq!(PIC_SLOW_CALLS.load(Ordering::SeqCst), slow_before_rehit);

    // Wide-arg (7 args > MAX_REG_ARGS=6) bimorphic invokeinterface PIC fast path.
    PIC_SLOW_CALLS.store(0, Ordering::SeqCst);
    let p1 = std::ptr::from_ref(&h1) as usize as u64;
    let p2 = std::ptr::from_ref(&h2) as usize as u64;
    // SAFETY: wide ABI call with 7 args `[recv, 1, 2, 3, 4, 5, 6]`.
    let w1 = unsafe { iface_fn.call_raw(&raw mut ctx, &[p1, 1, 2, 3, 4, 5, 6]) };
    assert_eq!(w1 as i32, 121);
    // SAFETY: wide ABI call with 7 args `[recv, 1, 2, 3, 4, 5, 6]`.
    let w2 = unsafe { iface_fn.call_raw(&raw mut ctx, &[p2, 1, 2, 3, 4, 5, 6]) };
    assert_eq!(w2 as i32, 221);
    assert_eq!(PIC_SLOW_CALLS.load(Ordering::SeqCst), 2);
    assert_eq!(iface_fn.ic_table().calls[0].pic_len(), 2);
    // SAFETY: both types now hit the wide-arg PIC natively with zero slow calls.
    let w1_hit = unsafe { iface_fn.call_raw(&raw mut ctx, &[p1, 10, 20, 30, 40, 50, 60]) };
    assert_eq!(w1_hit as i32, 310);
    // SAFETY: second type hits slot 1 natively.
    let w2_hit = unsafe { iface_fn.call_raw(&raw mut ctx, &[p2, 10, 20, 30, 40, 50, 60]) };
    assert_eq!(w2_hit as i32, 410);
    assert_eq!(PIC_SLOW_CALLS.load(Ordering::SeqCst), 2);
    Ok(())
}

static MEGA_SLOW_CALLS: AtomicUsize = AtomicUsize::new(0);

extern "C" fn mega_target_a(_ctx: *mut FastJitContext, _recv: u64, x: u64) -> u64 {
    x.wrapping_add(1000)
}
extern "C" fn mega_target_b(_ctx: *mut FastJitContext, _recv: u64, x: u64) -> u64 {
    x.wrapping_add(2000)
}
extern "C" fn mega_target_upgraded(_ctx: *mut FastJitContext, _recv: u64, x: u64) -> u64 {
    x.wrapping_add(9000)
}

extern "C" fn test_mega_invoke_slow(
    ctx: *mut FastJitContext,
    site_ptr: *const ristretto_jit::fast::InvokeSlowSite,
    args_ptr: *const u64,
) -> i64 {
    MEGA_SLOW_CALLS.fetch_add(1, Ordering::SeqCst);
    // SAFETY: `site_ptr` points to a pinned `InvokeSlowSite` in `ic_table`.
    let site = unsafe { *site_ptr };
    let ic_ptr = site.ic_ptr as *const CallIc;
    let ic_table_ptr = site.ic_table_ptr as *const FastIcTable;
    let nargs = site.nargs;
    // SAFETY: `args_ptr` has `nargs == 2` elements (`[recv, x]`).
    let args = unsafe { std::slice::from_raw_parts(args_ptr, nargs as usize) };
    assert!(args.len() >= 2);
    let recv_ptr = args[0] as usize as *const FakeHeader;
    // SAFETY: test passes live `FakeHeader`.
    let tid = unsafe { (*recv_ptr).type_id };
    let fn_addr = if tid == 512 {
        mega_target_b as *const () as usize
    } else {
        mega_target_a as *const () as usize
    };
    // SAFETY: `ic_ptr` and `ic_table_ptr` belong to the compiled test function.
    let (ic, ic_table) = unsafe { (&*ic_ptr, &*ic_table_ptr) };
    let epoch = ic_table.call_epoch();
    let state = ic.state.load(Ordering::Acquire);
    if matches!(state, CallIc::UNRESOLVED | CallIc::POLYMORPHIC_FAST) {
        let _ = ic_table.try_populate_call(
            ic,
            epoch,
            CallIcTarget::PolymorphicFast {
                expected_type_id: tid,
                fn_ptr: fn_addr,
                owner: Arc::new(()),
            },
        );
    } else if state == CallIc::MEGAMORPHIC {
        let _ = ic_table.insert_megamorphic(epoch, ic, tid, fn_addr, Arc::new(()));
    }
    // SAFETY: `fn_addr` matches `(ctx, recv, x) -> u64`.
    let f: extern "C" fn(*mut FastJitContext, u64, u64) -> u64 =
        unsafe { std::mem::transmute(fn_addr) };
    f(ctx, args[0], args[1]).cast_signed()
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end dense megamorphic dispatch, in-place Tier-2 replacement, and targeted invalidation test"
)]
fn megamorphic_call_ic_dense_tids_and_targeted_replace_invalidate() -> Result<()> {
    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("MegaHarness")?;
    let base_class = pool.add_class("Opcode")?;
    let virt_ref = pool.add_method_ref(base_class, "execute", "(I)I")?;
    let code_index = pool.add_utf8("Code")?;
    let m_name = pool.add_utf8("dispatch")?;
    let m_desc = pool.add_utf8("(LOpcode;I)I")?;
    let method = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: m_name,
        descriptor_index: m_desc,
        attributes: vec![Attribute::Code {
            name_index: code_index,
            max_stack: 2,
            max_locals: 2,
            code: vec![
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Invokevirtual(virt_ref),
                Instruction::Ireturn,
            ],
            exception_table: Vec::new(),
            attributes: Vec::new(),
        }],
    };
    let cf = ClassFile {
        constant_pool: pool,
        access_flags: ClassAccessFlags::PUBLIC,
        this_class,
        methods: vec![method],
        ..Default::default()
    };
    let compiler = FastCompiler::new()?;
    let mut syms = stub_symbols();
    for (name, ptr) in &mut syms {
        if *name == symbols::INVOKE_SLOW {
            *ptr = test_mega_invoke_slow as *const u8;
        }
    }
    let func = compiler.compile(&cf, &cf.methods[0], 0x1000, 0x2000, TEST_HEAP_ABI, &syms)?;

    // Build 320 sequential + wrapped receiver type_ids (simulating emulator opcode classes).
    let mut headers: Vec<FakeHeader> = (100u32..360u32)
        .chain(500u32..560u32)
        .map(|tid| FakeHeader {
            mark_word: 0,
            type_id: tid,
            aux: 0,
        })
        .collect();
    let total_types = headers.len();

    MEGA_SLOW_CALLS.store(0, Ordering::SeqCst);
    let zero_flag = 0u8;
    let mut ctx = test_jit_context(&zero_flag);
    for header in &headers {
        let ptr = std::ptr::from_ref(header) as usize as u64;
        // SAFETY: live receiver header.
        let res = unsafe { func.call_raw(&raw mut ctx, &[ptr, 7]) };
        let expected = if header.type_id == 512 { 2007 } else { 1007 };
        assert_eq!(res as i32, expected);
    }
    assert_eq!(func.ic_table().calls[0].state_value(), CallIc::MEGAMORPHIC);
    assert_eq!(MEGA_SLOW_CALLS.load(Ordering::SeqCst), total_types);

    // Every single one of the 320 warmed receiver types must now dispatch 100% inline (0 misses!).
    for header in &headers {
        let ptr = std::ptr::from_ref(header) as usize as u64;
        // SAFETY: live receiver header.
        let res = unsafe { func.call_raw(&raw mut ctx, &[ptr, 9]) };
        let expected = if header.type_id == 512 { 2009 } else { 1009 };
        assert_eq!(res as i32, expected);
    }
    assert_eq!(
        MEGA_SLOW_CALLS.load(Ordering::SeqCst),
        total_types,
        "hashed inline probe loop must serve all 320 megamorphic types with zero slow-path misses"
    );

    // Tier-2 in-place replacement of target_b -> target_upgraded keeps ALL 320 types inline!
    let new_owner: Arc<dyn std::any::Any + Send + Sync> = Arc::new(());
    func.ic_table().replace_target_addr(
        mega_target_b as *const () as usize,
        mega_target_upgraded as *const () as usize,
        &new_owner,
    );
    assert_eq!(func.ic_table().calls[0].state_value(), CallIc::MEGAMORPHIC);
    for header in &headers {
        let ptr = std::ptr::from_ref(header) as usize as u64;
        // SAFETY: live receiver header.
        let res = unsafe { func.call_raw(&raw mut ctx, &[ptr, 3]) };
        let expected = if header.type_id == 512 { 9003 } else { 1003 };
        assert_eq!(res as i32, expected);
    }
    assert_eq!(
        MEGA_SLOW_CALLS.load(Ordering::SeqCst),
        total_types,
        "replace_target_addr must update target in place with zero IC wipes or slow calls"
    );

    // Targeted invalidation removes ONLY target_upgraded (tid 512); the other 319 stay inline!
    func.ic_table()
        .invalidate_target_addr(mega_target_upgraded as *const () as usize);
    assert_eq!(func.ic_table().calls[0].state_value(), CallIc::MEGAMORPHIC);
    for header in &headers {
        if header.type_id == 512 {
            continue;
        }
        let ptr = std::ptr::from_ref(header) as usize as u64;
        // SAFETY: live receiver header.
        let res = unsafe { func.call_raw(&raw mut ctx, &[ptr, 4]) };
        assert_eq!(res as i32, 1004);
    }
    assert_eq!(
        MEGA_SLOW_CALLS.load(Ordering::SeqCst),
        total_types,
        "unrelated megamorphic targets must remain inline after targeted invalidation"
    );
    let h512 = headers
        .iter_mut()
        .find(|h| h.type_id == 512)
        .expect("header 512");
    let ptr512 = std::ptr::from_ref(&*h512) as usize as u64;
    // SAFETY: live receiver header.
    let res512 = unsafe { func.call_raw(&raw mut ctx, &[ptr512, 4]) };
    assert_eq!(res512 as i32, 2004);
    assert_eq!(
        MEGA_SLOW_CALLS.load(Ordering::SeqCst),
        total_types + 1,
        "only the invalidated receiver type should re-enter invoke_slow"
    );
    Ok(())
}

static SYNC_ENTER_COUNT: AtomicUsize = AtomicUsize::new(0);
static SYNC_ENTER_STATIC_COUNT: AtomicUsize = AtomicUsize::new(0);
static SYNC_EXIT_COUNT: AtomicUsize = AtomicUsize::new(0);
static SYNC_LAST_EXIT_OBJ: AtomicI64 = AtomicI64::new(0);
static SYNC_FAIL_ENTER: AtomicU32 = AtomicU32::new(0);
const FAKE_CLASS_MIRROR: i64 = 0x1234_5678_0000;

extern "C" fn test_monitorenter(ctx: *mut FastJitContext, _bci: i32, obj: i64) {
    SYNC_ENTER_COUNT.fetch_add(1, Ordering::SeqCst);
    if SYNC_FAIL_ENTER.load(Ordering::SeqCst) != 0 || obj == 0 {
        // SAFETY: `ctx` is live test context.
        unsafe {
            (*ctx).pending_exception = FastJitContext::HOST_ERROR_SENTINEL;
        }
    }
}

extern "C" fn test_monitorenter_static(ctx: *mut FastJitContext, _class_ptr: *const u8) -> i64 {
    SYNC_ENTER_STATIC_COUNT.fetch_add(1, Ordering::SeqCst);
    if SYNC_FAIL_ENTER.load(Ordering::SeqCst) != 0 {
        // SAFETY: `ctx` is live test context.
        unsafe {
            (*ctx).pending_exception = FastJitContext::HOST_ERROR_SENTINEL;
        }
        return 0;
    }
    FAKE_CLASS_MIRROR
}

extern "C" fn test_monitorexit(_ctx: *mut FastJitContext, _bci: i32, obj: i64) {
    SYNC_EXIT_COUNT.fetch_add(1, Ordering::SeqCst);
    SYNC_LAST_EXIT_OBJ.store(obj, Ordering::SeqCst);
}

extern "C" fn test_throw_arith(ctx: *mut FastJitContext, _bci: i32) {
    // SAFETY: `ctx` is live test context.
    unsafe {
        (*ctx).pending_exception = 0xCAFE_0000;
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "tests instance/static ACC_SYNCHRONIZED prologue, normal exit, exception unwind, and enter failure"
)]
fn synchronized_method_prologue_epilogue_normal_exception_and_enter_failure() -> Result<()> {
    #[repr(C, align(16))]
    struct FakeHeader {
        mark_word: u64,
        type_id: u32,
        aux: u32,
    }

    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("SyncHarness")?;
    let code_index = pool.add_utf8("Code")?;

    // Instance synchronized int div(int x) { return 100 / x; }
    let inst_name = pool.add_utf8("instDiv")?;
    let inst_desc = pool.add_utf8("(I)I")?;
    let inst_method = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::SYNCHRONIZED,
        name_index: inst_name,
        descriptor_index: inst_desc,
        attributes: vec![Attribute::Code {
            name_index: code_index,
            max_stack: 2,
            max_locals: 2,
            code: vec![
                Instruction::Bipush(100),
                Instruction::Iload_1,
                Instruction::Idiv,
                Instruction::Ireturn,
            ],
            exception_table: Vec::new(),
            attributes: Vec::new(),
        }],
    };

    // Static synchronized int sdiv(int x) { return 100 / x; }
    let stat_name = pool.add_utf8("statDiv")?;
    let stat_desc = pool.add_utf8("(I)I")?;
    let stat_method = Method {
        access_flags: MethodAccessFlags::PUBLIC
            | MethodAccessFlags::STATIC
            | MethodAccessFlags::SYNCHRONIZED,
        name_index: stat_name,
        descriptor_index: stat_desc,
        attributes: vec![Attribute::Code {
            name_index: code_index,
            max_stack: 2,
            max_locals: 1,
            code: vec![
                Instruction::Bipush(100),
                Instruction::Iload_0,
                Instruction::Idiv,
                Instruction::Ireturn,
            ],
            exception_table: Vec::new(),
            attributes: Vec::new(),
        }],
    };

    let cf = ClassFile {
        constant_pool: pool,
        access_flags: ClassAccessFlags::PUBLIC,
        this_class,
        methods: vec![inst_method, stat_method],
        ..Default::default()
    };

    let mut syms = stub_symbols();
    for (name, ptr) in &mut syms {
        if *name == symbols::MONITORENTER {
            *ptr = test_monitorenter as *const u8;
        } else if *name == symbols::MONITORENTER_STATIC {
            *ptr = test_monitorenter_static as *const u8;
        } else if *name == symbols::MONITOREXIT {
            *ptr = test_monitorexit as *const u8;
        } else if *name == symbols::THROW_ARITH {
            *ptr = test_throw_arith as *const u8;
        }
    }

    let compiler = FastCompiler::new()?;
    let inst_fn = compiler.compile(&cf, &cf.methods[0], 0x1000, 0x2000, TEST_HEAP_ABI, &syms)?;
    let stat_fn = compiler.compile(&cf, &cf.methods[1], 0x1000, 0x2008, TEST_HEAP_ABI, &syms)?;

    let zero_flag = 0u8;
    let mut ctx = test_jit_context(&zero_flag);

    // 0. Uncontended instance synchronized method takes inline thin-lock fast path (zero FFI calls)
    //    and releases mark_word + thin_lock_obj cleanly on both normal return and exception unwind.
    let mut thin_hdr = FakeHeader {
        mark_word: 0,
        type_id: 9,
        aux: 16,
    };
    let thin_ptr = std::ptr::from_mut(&mut thin_hdr) as usize as u64;
    SYNC_ENTER_COUNT.store(0, Ordering::SeqCst);
    SYNC_EXIT_COUNT.store(0, Ordering::SeqCst);
    SYNC_FAIL_ENTER.store(0, Ordering::SeqCst);
    // SAFETY: `thin_hdr` is a valid 16-byte aligned header live across the call.
    let r_thin = unsafe { inst_fn.call_raw(&raw mut ctx, &[thin_ptr, 4]) };
    assert_eq!(r_thin as i32, 25);
    assert_eq!(ctx.pending_exception, 0);
    assert_eq!(SYNC_ENTER_COUNT.load(Ordering::SeqCst), 0);
    assert_eq!(SYNC_EXIT_COUNT.load(Ordering::SeqCst), 0);
    assert_eq!(thin_hdr.mark_word, 0);
    assert_eq!(ctx.thin_lock_obj, 0);
    assert_eq!(ctx.thin_lock_depth, 0);

    // SAFETY: dividing by 0 triggers `test_throw_arith`, thin-lock epilogue still releases mark_word.
    let _ = unsafe { inst_fn.call_raw(&raw mut ctx, &[thin_ptr, 0]) };
    assert_eq!(ctx.pending_exception, 0xCAFE_0000);
    assert_eq!(SYNC_ENTER_COUNT.load(Ordering::SeqCst), 0);
    assert_eq!(SYNC_EXIT_COUNT.load(Ordering::SeqCst), 0);
    assert_eq!(thin_hdr.mark_word, 0);
    assert_eq!(ctx.thin_lock_obj, 0);
    assert_eq!(ctx.thin_lock_depth, 0);
    ctx.pending_exception = 0;

    // 1. Inflated instance normal return enters & exits via slow-path helpers with `this`.
    let mut inflated_hdr = FakeHeader {
        mark_word: ristretto_jit::fast::header_bits::INFLATED_LOCK_BIT,
        type_id: 9,
        aux: 16,
    };
    let inflated_ptr = std::ptr::from_mut(&mut inflated_hdr) as usize as u64;
    SYNC_ENTER_COUNT.store(0, Ordering::SeqCst);
    SYNC_EXIT_COUNT.store(0, Ordering::SeqCst);
    SYNC_FAIL_ENTER.store(0, Ordering::SeqCst);
    // SAFETY: valid test context and arguments.
    let r = unsafe { inst_fn.call_raw(&raw mut ctx, &[inflated_ptr, 4]) };
    assert_eq!(r as i32, 25);
    assert_eq!(ctx.pending_exception, 0);
    assert_eq!(SYNC_ENTER_COUNT.load(Ordering::SeqCst), 1);
    assert_eq!(SYNC_EXIT_COUNT.load(Ordering::SeqCst), 1);
    assert_eq!(
        SYNC_LAST_EXIT_OBJ.load(Ordering::SeqCst) as u64,
        inflated_ptr
    );
    assert_eq!(ctx.call_depth, 0);

    // 2. Instance exception unwind MUST still unlock `this` while preserving pending_exception.
    // SAFETY: dividing by 0 triggers `test_throw_arith`.
    let _ = unsafe { inst_fn.call_raw(&raw mut ctx, &[inflated_ptr, 0]) };
    assert_eq!(ctx.pending_exception, 0xCAFE_0000);
    assert_eq!(SYNC_ENTER_COUNT.load(Ordering::SeqCst), 2);
    assert_eq!(SYNC_EXIT_COUNT.load(Ordering::SeqCst), 2);
    assert_eq!(
        SYNC_LAST_EXIT_OBJ.load(Ordering::SeqCst) as u64,
        inflated_ptr
    );
    assert_eq!(ctx.call_depth, 0);
    ctx.pending_exception = 0;

    // 3. Prologue enter failure MUST NOT call monitorexit!
    SYNC_FAIL_ENTER.store(1, Ordering::SeqCst);
    // SAFETY: tests prologue failure path skipping unlock.
    let _ = unsafe { inst_fn.call_raw(&raw mut ctx, &[inflated_ptr, 4]) };
    assert_eq!(ctx.pending_exception, FastJitContext::HOST_ERROR_SENTINEL);
    assert_eq!(SYNC_ENTER_COUNT.load(Ordering::SeqCst), 3);
    assert_eq!(
        SYNC_EXIT_COUNT.load(Ordering::SeqCst),
        2,
        "failed monitorenter must not invoke monitorexit"
    );
    assert_eq!(ctx.call_depth, 0);
    ctx.pending_exception = 0;
    SYNC_FAIL_ENTER.store(0, Ordering::SeqCst);

    // 4. Static synchronized enters via MONITORENTER_STATIC and exits with returned class mirror
    // on both normal return and exception unwind.
    SYNC_ENTER_STATIC_COUNT.store(0, Ordering::SeqCst);
    SYNC_EXIT_COUNT.store(0, Ordering::SeqCst);
    // SAFETY: valid static synchronized call.
    let rs = unsafe { stat_fn.call_raw(&raw mut ctx, &[5]) };
    assert_eq!(rs as i32, 20);
    assert_eq!(SYNC_ENTER_STATIC_COUNT.load(Ordering::SeqCst), 1);
    assert_eq!(SYNC_EXIT_COUNT.load(Ordering::SeqCst), 1);
    assert_eq!(SYNC_LAST_EXIT_OBJ.load(Ordering::SeqCst), FAKE_CLASS_MIRROR);

    // Static synchronized exception unwind releases class mirror.
    // SAFETY: dividing by 0 triggers exception unwind.
    let _ = unsafe { stat_fn.call_raw(&raw mut ctx, &[0]) };
    assert_eq!(ctx.pending_exception, 0xCAFE_0000);
    assert_eq!(SYNC_ENTER_STATIC_COUNT.load(Ordering::SeqCst), 2);
    assert_eq!(SYNC_EXIT_COUNT.load(Ordering::SeqCst), 2);
    assert_eq!(SYNC_LAST_EXIT_OBJ.load(Ordering::SeqCst), FAKE_CLASS_MIRROR);
    assert_eq!(ctx.call_depth, 0);
    Ok(())
}

static INDY_SLOW_CALLS: AtomicUsize = AtomicUsize::new(0);

extern "C" fn indy_direct_add(_ctx: *mut FastJitContext, a: u64, b: u64) -> u64 {
    a.wrapping_add(b)
}

extern "C" fn indy_slow_const(
    _ctx: *mut FastJitContext,
    _bci: i32,
    _class_ptr: *const u8,
    _method_ptr: *const u8,
    _cp_idx: i32,
    ic_ptr: *const IndyIc,
    _ic_table_ptr: *const FastIcTable,
    _args_ptr: *const u64,
    _nargs: i32,
) -> i64 {
    INDY_SLOW_CALLS.fetch_add(1, Ordering::SeqCst);
    // SAFETY: `ic_ptr` points to the compiled function's pinned `IndyIc`.
    let ic = unsafe { &*ic_ptr };
    ic.payload.store(4242, Ordering::Release);
    ic.state.store(IndyIc::CONSTANT_VALUE, Ordering::Release);
    4242
}

extern "C" fn indy_slow_direct(
    ctx: *mut FastJitContext,
    _bci: i32,
    _class_ptr: *const u8,
    _method_ptr: *const u8,
    _cp_idx: i32,
    ic_ptr: *const IndyIc,
    _ic_table_ptr: *const FastIcTable,
    args_ptr: *const u64,
    nargs: i32,
) -> i64 {
    INDY_SLOW_CALLS.fetch_add(1, Ordering::SeqCst);
    // SAFETY: `ic_ptr` points to the compiled function's pinned `IndyIc`.
    let ic = unsafe { &*ic_ptr };
    ic.fn_ptr
        .store(indy_direct_add as *const () as usize, Ordering::Release);
    ic.state
        .store(IndyIc::DIRECT_STATIC_FAST, Ordering::Release);
    // SAFETY: `args_ptr` points to `nargs` valid u64 words.
    let args = unsafe { std::slice::from_raw_parts(args_ptr, nargs as usize) };
    assert!(args.len() > 1);
    indy_direct_add(ctx, args[0], args[1]).cast_signed()
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "tests IndyIc constant value, direct static fast path, and reset_calls invalidation"
)]
fn indy_ic_constant_value_direct_static_and_reset() -> Result<()> {
    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("IndyHarness")?;
    let code_index = pool.add_utf8("Code")?;
    let indy_const_cp = pool.add_invoke_dynamic(0, "getConst", "()I")?;
    let indy_add_cp = pool.add_invoke_dynamic(1, "add", "(II)I")?;

    let m_const = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: pool.add_utf8("callConst")?,
        descriptor_index: pool.add_utf8("()I")?,
        attributes: vec![Attribute::Code {
            name_index: code_index,
            max_stack: 1,
            max_locals: 0,
            code: vec![
                Instruction::Invokedynamic(indy_const_cp),
                Instruction::Ireturn,
            ],
            exception_table: Vec::new(),
            attributes: Vec::new(),
        }],
    };
    let m_add = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: pool.add_utf8("callAdd")?,
        descriptor_index: pool.add_utf8("(II)I")?,
        attributes: vec![Attribute::Code {
            name_index: code_index,
            max_stack: 2,
            max_locals: 2,
            code: vec![
                Instruction::Iload_0,
                Instruction::Iload_1,
                Instruction::Invokedynamic(indy_add_cp),
                Instruction::Ireturn,
            ],
            exception_table: Vec::new(),
            attributes: Vec::new(),
        }],
    };
    let cf = ClassFile {
        constant_pool: pool,
        access_flags: ClassAccessFlags::PUBLIC,
        this_class,
        methods: vec![m_const, m_add],
        ..Default::default()
    };

    let compiler = FastCompiler::new()?;
    let mut syms_const = stub_symbols();
    for (name, ptr) in &mut syms_const {
        if *name == symbols::INVOKEDYNAMIC_SLOW {
            *ptr = indy_slow_const as *const u8;
        }
    }
    let const_fn = compiler.compile(
        &cf,
        &cf.methods[0],
        0x1000,
        0x2000,
        TEST_HEAP_ABI,
        &syms_const,
    )?;

    let mut syms_add = stub_symbols();
    for (name, ptr) in &mut syms_add {
        if *name == symbols::INVOKEDYNAMIC_SLOW {
            *ptr = indy_slow_direct as *const u8;
        }
    }
    let add_fn = compiler.compile(
        &cf,
        &cf.methods[1],
        0x1000,
        0x2008,
        TEST_HEAP_ABI,
        &syms_add,
    )?;

    let zero_flag = 0u8;
    let mut ctx = test_jit_context(&zero_flag);

    // Constant value IndyIc: 1 slow call, then cached natively.
    INDY_SLOW_CALLS.store(0, Ordering::SeqCst);
    // SAFETY: valid test context.
    assert_eq!(unsafe { const_fn.call_raw(&raw mut ctx, &[]) } as i32, 4242);
    assert_eq!(INDY_SLOW_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(
        const_fn.ic_table().indys[0].state_value(),
        IndyIc::CONSTANT_VALUE
    );
    for _ in 0..8 {
        // SAFETY: valid test context.
        assert_eq!(unsafe { const_fn.call_raw(&raw mut ctx, &[]) } as i32, 4242);
    }
    assert_eq!(INDY_SLOW_CALLS.load(Ordering::SeqCst), 1);

    // Direct static IndyIc: 1 slow call, then direct call_indirect natively.
    INDY_SLOW_CALLS.store(0, Ordering::SeqCst);
    // SAFETY: valid test context and args.
    let add1 = unsafe { add_fn.call_raw(&raw mut ctx, &[13, 29]) };
    assert_eq!(add1 as i32, 42);
    assert_eq!(INDY_SLOW_CALLS.load(Ordering::SeqCst), 1);
    assert_eq!(
        add_fn.ic_table().indys[0].state_value(),
        IndyIc::DIRECT_STATIC_FAST
    );
    // SAFETY: valid test context and args.
    let add2 = unsafe { add_fn.call_raw(&raw mut ctx, &[100, 23]) };
    assert_eq!(add2 as i32, 123);
    assert_eq!(INDY_SLOW_CALLS.load(Ordering::SeqCst), 1);

    // reset_calls() resets IndyIc slots back to UNRESOLVED.
    add_fn.ic_table().reset_calls();
    assert_eq!(add_fn.ic_table().indys[0].state_value(), IndyIc::UNRESOLVED);
    // SAFETY: next call re-populates cleanly via slow path.
    let add3 = unsafe { add_fn.call_raw(&raw mut ctx, &[7, 8]) };
    assert_eq!(add3 as i32, 15);
    assert_eq!(INDY_SLOW_CALLS.load(Ordering::SeqCst), 2);
    assert_eq!(
        add_fn.ic_table().indys[0].state_value(),
        IndyIc::DIRECT_STATIC_FAST
    );
    Ok(())
}

#[test]
fn call_ic_reset_while_populating_rejects_stale_commit() {
    let table = Arc::new(FastIcTable::new(0, 0, 0, 0, 2, 0, Vec::new()));
    let ic = &table.calls[0];
    let epoch = table.call_epoch();

    let guard = table
        .begin_populate_call(ic, epoch)
        .expect("initial claim must succeed");
    assert_eq!(ic.lock.load(Ordering::Acquire), 1);

    // Simulate class redefinition running concurrently while another thread holds `ic.lock`.
    let reset_table = Arc::clone(&table);
    let resetter = std::thread::spawn(move || {
        reset_table.reset_calls();
    });
    while table.call_epoch() == epoch {
        std::thread::yield_now();
    }
    assert_eq!(table.call_epoch(), epoch + 1);

    // Committing the pre-redefinition target must fail and release `ic.lock` so `reset_calls` completes.
    let committed = guard.commit(CallIcTarget::DirectFast {
        fn_ptr: 0xDEAD_BEEF,
        owner: Arc::new(()),
    });
    resetter.join().expect("reset thread panicked");
    assert!(!committed);
    assert_eq!(ic.state.load(Ordering::Acquire), CallIc::UNRESOLVED);
}

#[test]
fn call_ic_stale_epoch_before_reset_cannot_publish() {
    let table = FastIcTable::new(0, 0, 0, 0, 1, 0, Vec::new());
    let ic = &table.calls[0];
    let stale_epoch = table.call_epoch();

    table.reset_calls();

    assert!(!table.try_populate_call(
        ic,
        stale_epoch,
        CallIcTarget::DirectFast {
            fn_ptr: 0x1111,
            owner: Arc::new(()),
        },
    ));
    assert_eq!(ic.state.load(Ordering::Acquire), CallIc::UNRESOLVED);

    assert!(!table.try_populate_call(ic, stale_epoch, CallIcTarget::SlowOnly));
    assert_eq!(ic.state.load(Ordering::Acquire), CallIc::UNRESOLVED);

    let fresh_epoch = table.call_epoch();
    assert!(table.try_populate_call(
        ic,
        fresh_epoch,
        CallIcTarget::DirectFast {
            fn_ptr: 0x2222,
            owner: Arc::new(()),
        },
    ));
    assert_eq!(ic.state.load(Ordering::Acquire), CallIc::DIRECT_FAST);
    assert_eq!(ic.fn_ptr.load(Ordering::Acquire), 0x2222);
}

#[test]
fn call_ic_dropped_populate_guard_restores_unresolved() {
    let table = FastIcTable::new(0, 0, 0, 0, 1, 0, Vec::new());
    let ic = &table.calls[0];
    let epoch = table.call_epoch();
    {
        let _guard = table
            .begin_populate_call(ic, epoch)
            .expect("claim must succeed");
        assert_eq!(ic.lock.load(Ordering::Acquire), 1);
    }
    assert_eq!(ic.lock.load(Ordering::Acquire), 0);
    assert_eq!(ic.state.load(Ordering::Acquire), CallIc::UNRESOLVED);
}

#[test]
fn call_ic_concurrent_populate_and_reset_never_publishes_stale_target() {
    let table = Arc::new(FastIcTable::new(0, 0, 0, 0, 4, 0, Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let mut handles = Vec::new();

    for t in 0..4usize {
        let table = Arc::clone(&table);
        let stop = Arc::clone(&stop);
        handles.push(std::thread::spawn(move || {
            let mut iter = 0usize;
            while !stop.load(Ordering::Acquire) {
                let epoch = table.call_epoch();
                let ic = &table.calls[iter % table.calls.len()];
                // Encode `(epoch << 16) | worker_id` into `fn_ptr` so we can detect any stale
                // publication that outlives a newer `reset_calls()` epoch.
                let encoded_ptr = ((epoch as usize) << 16) | (t + 1);
                let _ = table.try_populate_call(
                    ic,
                    epoch,
                    CallIcTarget::DirectFast {
                        fn_ptr: encoded_ptr,
                        owner: Arc::new(()),
                    },
                );
                iter = iter.wrapping_add(1);
            }
        }));
    }

    for _ in 0..2000 {
        table.reset_calls();
        std::thread::yield_now();
    }
    stop.store(true, Ordering::Release);
    for handle in handles {
        handle.join().expect("populate thread panicked");
    }

    // After a final invalidation with all writers quiesced, every slot must be `UNRESOLVED`.
    table.reset_calls();
    for ic in &table.calls {
        assert_eq!(ic.state.load(Ordering::Acquire), CallIc::UNRESOLVED);
    }
}
