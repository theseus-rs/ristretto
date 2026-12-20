#![allow(unsafe_code)]
#![cfg(all(
    not(target_family = "wasm"),
    target_endian = "little",
    target_pointer_width = "64",
    not(any(
        target_arch = "mips",
        target_arch = "mips64",
        target_os = "dragonfly",
        target_os = "solaris"
    ))
))]
#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::indexing_slicing,
    clippy::panic_in_result_fn,
    reason = "focused FastCompiler integration tests use direct fixture indexing and raw ABI calls"
)]

use ristretto_classfile::attributes::{Attribute, Instruction, MaxLocals, MaxStack};
use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, Method, MethodAccessFlags};
use ristretto_jit::fast::{
    CallIc, CallIcTarget, FastCompiler, FastIcTable, FastJitContext, FastValueKind, FlatHeapAbi,
    IndyIc, InlineCalleeCallback, InlineProvider, MAX_FAST_CALL_DEPTH, ResolvedInstanceField,
    symbols,
};
use ristretto_jit::{CompilationRejection, Result};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

#[path = "data/narrow_return_cases.rs"]
mod narrow_cases;

const TEST_HEAP_ABI: FlatHeapAbi = FlatHeapAbi {
    header_size: 16,
    mark_word_offset: 0,
    type_id_offset: 8,
    aux_offset: 12,
    block_mask: 0x7FFF,
    obj_start_bitmap_offset: 0,
    inline_cards_offset: 0,
    max_immix_object_size: 8192,
    card_shift: 9,
    card_dirty: 1,
    arena_always_contiguous: false,
    type_id_boolean_array: 1,
    type_id_byte_array: 2,
    type_id_char_array: 3,
    type_id_short_array: 4,
    type_id_int_array: 5,
    type_id_long_array: 6,
    type_id_float_array: 7,
    type_id_double_array: 8,
};

extern "C" fn stub_void() {}
extern "C" fn stub_i64() -> i64 {
    0
}
extern "C" fn stub_i32() -> i32 {
    0
}

fn stub_symbols() -> Vec<(&'static str, *const u8)> {
    vec![
        (symbols::SAFEPOINT_POLL, stub_void as *const u8),
        (symbols::SATB_BARRIER, stub_void as *const u8),
        (symbols::CARD_MARK_SLOW, stub_void as *const u8),
        (symbols::ALLOC_OBJECT_SLOW, stub_i64 as *const u8),
        (symbols::NEWARRAY_SLOW, stub_i64 as *const u8),
        (symbols::ANEWARRAY_SLOW, stub_i64 as *const u8),
        (symbols::MULTIANEWARRAY_SLOW, stub_i64 as *const u8),
        (symbols::GETFIELD_SLOW, stub_i64 as *const u8),
        (symbols::PUTFIELD_SLOW, stub_void as *const u8),
        (symbols::GETSTATIC_SLOW, stub_i64 as *const u8),
        (symbols::PUTSTATIC_SLOW, stub_void as *const u8),
        (symbols::AASTORE_SLOW, stub_void as *const u8),
        (symbols::CHECKCAST_SLOW, stub_void as *const u8),
        (symbols::INSTANCEOF_SLOW, stub_i32 as *const u8),
        (symbols::LDC_SLOW, stub_i64 as *const u8),
        (symbols::INVOKE_SLOW, stub_i64 as *const u8),
        (symbols::INVOKEDYNAMIC_SLOW, stub_i64 as *const u8),
        (symbols::MONITORENTER, stub_void as *const u8),
        (symbols::MONITORENTER_STATIC, stub_i64 as *const u8),
        (symbols::MONITOREXIT, stub_void as *const u8),
        (symbols::THROW_NPE, stub_void as *const u8),
        (symbols::THROW_AIOOBE, stub_void as *const u8),
        (symbols::THROW_ARITH, stub_void as *const u8),
        (symbols::THROW_STACK_OVERFLOW, stub_void as *const u8),
        (symbols::ATHROW, stub_void as *const u8),
        (symbols::EXCEPTION_MATCHES, stub_i32 as *const u8),
        (symbols::TAKE_EXCEPTION, stub_i64 as *const u8),
        (symbols::CALL_SYNC_INTRINSIC, stub_i64 as *const u8),
    ]
}

fn test_jit_context(flag: &u8) -> FastJitContext {
    FastJitContext {
        tlab_cursor: std::ptr::null_mut(),
        tlab_limit: std::ptr::null_mut(),
        tlab_span_start: std::ptr::null_mut(),
        alloc_mark_word: 0,
        local_alloc_objects: 0,
        safepoint_flag: std::ptr::from_ref(flag),
        satb_active: std::ptr::from_ref(flag),
        card_table_bias: std::ptr::null_mut(),
        arena_base: 0,
        arena_len: 0,
        shadow_frame_top: std::ptr::null(),
        pending_exception: 0,
        vm_ctx: std::ptr::null_mut(),
        object_array_type_id: 0,
        call_depth: 0,
        vector_tids: std::ptr::null(),
        thin_lock_obj: 0,
        thin_lock_depth: 0,
        thin_lock_prev_len: 0,
        thin_lock_prev_objs: [0; FastJitContext::THIN_LOCK_PREV_SLOTS],
        thin_lock_prev_depths: [0; FastJitContext::THIN_LOCK_PREV_SLOTS],
        thin_lock_pad: 0,
        jit_stack_ptr: std::ptr::null_mut(),
        coop_budget: 0,
        coop_yield_pending: 0,
    }
}

fn build_static_class<'a>(
    descriptor: &str,
    instructions: &[Instruction],
    max_locals_override: Option<u16>,
) -> Result<ClassFile<'a>> {
    let mut constant_pool = ConstantPool::default();
    let this_class = constant_pool.add_class("Test")?;
    let code_index = constant_pool.add_utf8("Code")?;
    let name_index = constant_pool.add_utf8("test")?;
    let descriptor_index = constant_pool.add_utf8(descriptor)?;
    let max_stack = instructions.max_stack(&constant_pool)?;
    let mut method = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index,
        descriptor_index,
        attributes: Vec::new(),
    };
    let computed_locals = instructions.max_locals(&constant_pool, &method)?;
    let max_locals = max_locals_override.unwrap_or(computed_locals);
    method.attributes.push(Attribute::Code {
        name_index: code_index,
        max_stack,
        max_locals,
        code: instructions.to_vec(),
        exception_table: Vec::new(),
        attributes: Vec::new(),
    });
    Ok(ClassFile {
        constant_pool,
        access_flags: ClassAccessFlags::PUBLIC,
        this_class,
        methods: vec![method],
        ..Default::default()
    })
}

#[test]
fn frem_exact_ieee754_semantics() -> Result<()> {
    let cf = build_static_class(
        "(FF)F",
        &[
            Instruction::Fload_0,
            Instruction::Fload_1,
            Instruction::Frem,
            Instruction::Freturn,
        ],
        None,
    )?;
    let compiler = FastCompiler::new()?;
    let func = compiler.compile(
        &cf,
        &cf.methods[0],
        0x1000,
        0x2000,
        TEST_HEAP_ABI,
        &stub_symbols(),
    )?;
    assert!(func.code_bytes() > 0);
    let zero_flag = 0u8;
    let mut ctx = test_jit_context(&zero_flag);

    let cases: [(f32, f32); 9] = [
        (5.0, f32::INFINITY),
        (-5.0, f32::NEG_INFINITY),
        (5.0, f32::NEG_INFINITY),
        (-0.0, f32::INFINITY),
        (1.0e20, 3.0),
        (f32::MAX, 3.0),
        (f32::MIN_POSITIVE, 2.0),
        (5.0, 0.0),
        (f32::INFINITY, 2.0),
    ];
    for (a, b) in cases {
        // SAFETY: `ctx` is initialized for this pure arithmetic test method and `args` matches `(FF)F`.
        let raw = unsafe {
            func.call_raw(
                &raw mut ctx,
                &[u64::from(a.to_bits()), u64::from(b.to_bits())],
            )
        };
        let actual = f32::from_bits(raw as u32);
        let expected = a % b;
        if expected.is_nan() {
            assert!(actual.is_nan(), "expected NaN for {a} % {b}, got {actual}");
        } else {
            assert_eq!(
                actual.to_bits(),
                expected.to_bits(),
                "mismatch for {a} % {b}: actual={actual}, expected={expected}"
            );
        }
    }
    Ok(())
}

#[test]
fn drem_exact_ieee754_semantics() -> Result<()> {
    let cf = build_static_class(
        "(DD)D",
        &[
            Instruction::Dload_0,
            Instruction::Dload_2,
            Instruction::Drem,
            Instruction::Dreturn,
        ],
        None,
    )?;
    let compiler = FastCompiler::new()?;
    let func = compiler.compile(
        &cf,
        &cf.methods[0],
        0x1000,
        0x2000,
        TEST_HEAP_ABI,
        &stub_symbols(),
    )?;
    let zero_flag = 0u8;
    let mut ctx = test_jit_context(&zero_flag);

    let cases: [(f64, f64); 9] = [
        (5.0, f64::INFINITY),
        (-5.0, f64::NEG_INFINITY),
        (5.0, f64::NEG_INFINITY),
        (-0.0, f64::INFINITY),
        (1.0e30, 3.0),
        (f64::MAX, 3.0),
        (f64::MIN_POSITIVE, 2.0),
        (5.0, 0.0),
        (f64::INFINITY, 2.0),
    ];
    for (a, b) in cases {
        // SAFETY: `ctx` is initialized for this pure arithmetic test method and `args` matches `(DD)D`.
        let raw = unsafe { func.call_raw(&raw mut ctx, &[a.to_bits(), b.to_bits()]) };
        let actual = f64::from_bits(raw);
        let expected = a % b;
        if expected.is_nan() {
            assert!(actual.is_nan(), "expected NaN for {a} % {b}, got {actual}");
        } else {
            assert_eq!(
                actual.to_bits(),
                expected.to_bits(),
                "mismatch for {a} % {b}: actual={actual}, expected={expected}"
            );
        }
    }
    Ok(())
}

#[test]
fn ireturn_narrows_sub_int_descriptors() -> Result<()> {
    let cf = ClassFile::from_bytes(include_bytes!(
        "fixtures/narrow_return/NarrowReturnWorkload.class"
    ))?;
    let compiler = FastCompiler::new()?;
    let symbols = stub_symbols();
    let zero_flag = 0u8;
    let mut ctx = test_jit_context(&zero_flag);

    for (name, cases) in narrow_cases::cases() {
        let method = cf
            .methods
            .iter()
            .find(|m| {
                cf.constant_pool
                    .try_get_utf8(m.name_index)
                    .is_ok_and(|value| value == name)
            })
            .expect("narrow-return fixture method");
        let func = compiler.compile(&cf, method, 0x1000, 0x2000, TEST_HEAP_ABI, &symbols)?;
        for (input, expected) in cases {
            // SAFETY: `ctx` is initialized for this pure fixture method and `args` matches `(I)*`.
            let raw = unsafe { func.call_raw(&raw mut ctx, &[i64::from(input) as u64]) };
            assert_eq!(raw as i32, expected, "{name}({input})");
        }
    }
    Ok(())
}

#[test]
fn large_shadow_frame_probestack_executes_safely() -> Result<()> {
    // 2048 locals -> 16 KiB shadow roots stack slot (> 4 KiB Windows guard page).
    let cf = build_static_class(
        "(I)I",
        &[
            Instruction::Iload_0,
            Instruction::Bipush(17),
            Instruction::Iadd,
            Instruction::Ireturn,
        ],
        Some(2048),
    )?;
    let compiler = FastCompiler::new()?;
    let func = compiler.compile(
        &cf,
        &cf.methods[0],
        0x1000,
        0x2000,
        TEST_HEAP_ABI,
        &stub_symbols(),
    )?;
    let zero_flag = 0u8;
    let mut ctx = test_jit_context(&zero_flag);
    // SAFETY: `ctx` is initialized for this pure test method and `args` matches `(I)I`.
    let raw = unsafe { func.call_raw(&raw mut ctx, &[25]) };
    assert_eq!(raw as i32, 42);
    assert!(ctx.shadow_frame_top.is_null());
    assert_eq!(ctx.call_depth, 0);
    Ok(())
}

#[test]
fn jit_eligibility_distinguishes_declarations_from_bytecode_methods() -> Result<()> {
    let mut cf = build_static_class("()V", &[Instruction::Return], None)?;
    let mut declaration = cf.methods[0].clone();
    declaration.attributes.clear();
    for (flags, reason) in [
        (MethodAccessFlags::NATIVE, "native_method"),
        (MethodAccessFlags::ABSTRACT, "abstract_method"),
        (MethodAccessFlags::empty(), "missing_code"),
    ] {
        declaration.access_flags = flags | MethodAccessFlags::PUBLIC;
        assert_eq!(
            FastCompiler::rejection_in(&cf, &declaration),
            Some(CompilationRejection {
                reason,
                bytecode: None
            })
        );
    }
    let mut bytecode_method = cf.methods[0].clone();
    bytecode_method.descriptor_index = cf.constant_pool.add_utf8("I")?;
    assert_eq!(
        FastCompiler::rejection_in(&cf, &bytecode_method),
        Some(CompilationRejection {
            reason: "invalid_descriptor",
            bytecode: None
        })
    );
    let signature = format!("({})V", "I".repeat(ristretto_jit::CALL_ARGUMENT_CAPACITY));
    bytecode_method.descriptor_index = cf.constant_pool.add_utf8(&signature)?;
    assert!(FastCompiler::can_compile(&cf, &bytecode_method));
    bytecode_method
        .access_flags
        .remove(MethodAccessFlags::STATIC);
    assert_eq!(
        FastCompiler::rejection_in(&cf, &bytecode_method),
        Some(CompilationRejection {
            reason: "too_many_arguments",
            bytecode: None
        })
    );
    Ok(())
}

#[test]
fn rejection_in_reports_exclusions() -> Result<()> {
    let jsr_cf = build_static_class(
        "()V",
        &[
            Instruction::Nop,
            Instruction::Jsr(4),
            Instruction::Return,
            Instruction::Pop,
            Instruction::Return,
        ],
        None,
    )?;
    assert_eq!(
        FastCompiler::rejection_in(&jsr_cf, &jsr_cf.methods[0]),
        Some(CompilationRejection {
            reason: "unsupported_instruction",
            bytecode: Some((1, Instruction::Jsr(4).code())),
        })
    );
    assert!(!FastCompiler::can_compile(&jsr_cf, &jsr_cf.methods[0]));

    // Monitors, ACC_SYNCHRONIZED, and invokedynamic are now eligible for FastCompiler.
    let monitor_cf = build_static_class(
        "()V",
        &[
            Instruction::Aconst_null,
            Instruction::Monitorenter,
            Instruction::Aconst_null,
            Instruction::Monitorexit,
            Instruction::Return,
        ],
        None,
    )?;
    assert_eq!(
        FastCompiler::rejection_in(&monitor_cf, &monitor_cf.methods[0]),
        None
    );
    assert!(FastCompiler::can_compile(
        &monitor_cf,
        &monitor_cf.methods[0]
    ));

    let mut sync_cf = build_static_class("()V", &[Instruction::Return], None)?;
    sync_cf.methods[0].access_flags |= MethodAccessFlags::SYNCHRONIZED;
    assert_eq!(
        FastCompiler::rejection_in(&sync_cf, &sync_cf.methods[0]),
        None
    );
    assert!(FastCompiler::can_compile(&sync_cf, &sync_cf.methods[0]));

    let mut indy_pool = ConstantPool::default();
    let this_class = indy_pool.add_class("IndyTest")?;
    let code_index = indy_pool.add_utf8("Code")?;
    let name_index = indy_pool.add_utf8("run")?;
    let desc_index = indy_pool.add_utf8("()I")?;
    let indy_cp = indy_pool.add_invoke_dynamic(0, "call", "()I")?;
    let indy_method = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index,
        descriptor_index: desc_index,
        attributes: vec![Attribute::Code {
            name_index: code_index,
            max_stack: 1,
            max_locals: 0,
            code: vec![Instruction::Invokedynamic(indy_cp), Instruction::Ireturn],
            exception_table: Vec::new(),
            attributes: Vec::new(),
        }],
    };
    let indy_class = ClassFile {
        constant_pool: indy_pool,
        access_flags: ClassAccessFlags::PUBLIC,
        this_class,
        methods: vec![indy_method],
        ..Default::default()
    };
    assert_eq!(
        FastCompiler::rejection_in(&indy_class, &indy_class.methods[0]),
        None
    );
    assert!(FastCompiler::can_compile(
        &indy_class,
        &indy_class.methods[0]
    ));
    Ok(())
}

#[repr(C, align(16))]
struct FakeHeader {
    mark_word: u64,
    type_id: u32,
    aux: u32,
}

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
    // SAFETY: wide ABI passes 5 valid u64 words `[recv, a, b, c, d]`.
    let args = unsafe { std::slice::from_raw_parts(args_ptr, 5) };
    assert!(args.len() > 4);
    args[1] + args[2] + args[3] + args[4] + 100
}
extern "C" fn pic_wide_target_2(_ctx: *mut FastJitContext, args_ptr: *const u64) -> u64 {
    // SAFETY: wide ABI passes 5 valid u64 words `[recv, a, b, c, d]`.
    let args = unsafe { std::slice::from_raw_parts(args_ptr, 5) };
    assert!(args.len() > 4);
    args[1] + args[2] + args[3] + args[4] + 200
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
    _bci: i32,
    _class_ptr: *const u8,
    _kind_code: i32,
    _cp_idx: i32,
    ic_ptr: *const CallIc,
    ic_table_ptr: *const FastIcTable,
    args_ptr: *const u64,
    nargs: i32,
) -> i64 {
    PIC_SLOW_CALLS.fetch_add(1, Ordering::SeqCst);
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
    let iface_ref = pool.add_interface_method_ref(iface_class, "computeWide", "(IIII)I")?;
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
    let m_iface_desc = pool.add_utf8("(LIface;IIII)I")?;
    let m_iface = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: m_iface_name,
        descriptor_index: m_iface_desc,
        attributes: vec![Attribute::Code {
            name_index: code_index,
            max_stack: 5,
            max_locals: 5,
            code: vec![
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Iload_2,
                Instruction::Iload_3,
                Instruction::Iload(4),
                Instruction::Invokeinterface(iface_ref, 5),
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

    // Wide-arg (5 args) bimorphic invokeinterface PIC fast path.
    PIC_SLOW_CALLS.store(0, Ordering::SeqCst);
    let p1 = std::ptr::from_ref(&h1) as usize as u64;
    let p2 = std::ptr::from_ref(&h2) as usize as u64;
    // SAFETY: wide ABI call with 5 args `[recv, 1, 2, 3, 4]`.
    let w1 = unsafe { iface_fn.call_raw(&raw mut ctx, &[p1, 1, 2, 3, 4]) };
    assert_eq!(w1 as i32, 110);
    // SAFETY: wide ABI call with 5 args `[recv, 1, 2, 3, 4]`.
    let w2 = unsafe { iface_fn.call_raw(&raw mut ctx, &[p2, 1, 2, 3, 4]) };
    assert_eq!(w2 as i32, 210);
    assert_eq!(PIC_SLOW_CALLS.load(Ordering::SeqCst), 2);
    assert_eq!(iface_fn.ic_table().calls[0].pic_len(), 2);
    // SAFETY: both types now hit the wide-arg PIC natively with zero slow calls.
    let w1_hit = unsafe { iface_fn.call_raw(&raw mut ctx, &[p1, 10, 20, 30, 40]) };
    assert_eq!(w1_hit as i32, 200);
    // SAFETY: second type hits slot 1 natively.
    let w2_hit = unsafe { iface_fn.call_raw(&raw mut ctx, &[p2, 10, 20, 30, 40]) };
    assert_eq!(w2_hit as i32, 300);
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
    _bci: i32,
    _class_ptr: *const u8,
    _kind: i32,
    _cp_idx: i32,
    ic_ptr: *const CallIc,
    ic_table_ptr: *const FastIcTable,
    args_ptr: *const u64,
    nargs: i32,
) -> i64 {
    MEGA_SLOW_CALLS.fetch_add(1, Ordering::SeqCst);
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
fn shared_arena_compiles_200_methods_in_few_chunks() -> Result<()> {
    let compiler = FastCompiler::new()?;
    let syms = stub_symbols();
    let mut functions = Vec::with_capacity(200);

    for k in 0..200i16 {
        let cf = build_static_class(
            "(I)I",
            &[
                Instruction::Iload_0,
                Instruction::Sipush(k),
                Instruction::Iadd,
                Instruction::Ireturn,
            ],
            None,
        )?;
        let func = compiler.compile(&cf, &cf.methods[0], 0, 0, TEST_HEAP_ABI, &syms)?;
        functions.push((func, i32::from(k)));
    }

    assert_eq!(compiler.arena_module_count(), 1);
    assert_eq!(compiler.compiled_function_count(), 200);
    // 200 compiled methods share a single chunked arena instead of allocating 200 OS mappings.
    let allocated_chunks = compiler.arena_allocated_chunk_count();
    assert!(
        (1..=8).contains(&allocated_chunks),
        "expected <= 8 executable arena chunks for 200 methods, got {allocated_chunks}"
    );
    assert_eq!(compiler.arena_live_chunk_count(), allocated_chunks);

    let flag = 0u8;
    let mut ctx = test_jit_context(&flag);
    for (func, k) in &functions {
        // SAFETY: `ctx` is initialized for pure `(I)I` test methods.
        let out = unsafe { func.call_raw(&raw mut ctx, &[10]) };
        assert_eq!(out as i32, 10 + *k);
    }
    Ok(())
}

#[test]
fn shared_arena_concurrent_compile_and_execute_is_thread_safe() -> Result<()> {
    let compiler = Arc::new(FastCompiler::new()?);
    let syms = stub_symbols();

    // Seed with an initial compiled method so executors can hammer RX pages immediately while
    // compiler threads allocate and finalize new pages in the same shared arena.
    let seed_cf = build_static_class(
        "(I)I",
        &[
            Instruction::Iload_0,
            Instruction::Iconst_1,
            Instruction::Iadd,
            Instruction::Ireturn,
        ],
        None,
    )?;
    let seed_fn = compiler.compile(&seed_cf, &seed_cf.methods[0], 0, 0, TEST_HEAP_ABI, &syms)?;
    let published = Arc::new(RwLock::new(vec![(seed_fn, 1i32)]));
    let compilers_done = Arc::new(AtomicBool::new(false));
    let total_calls = Arc::new(AtomicUsize::new(0));

    let mut handles = Vec::new();
    for worker in 0..4i16 {
        let compiler = Arc::clone(&compiler);
        let published = Arc::clone(&published);
        handles.push(std::thread::spawn(move || {
            let syms = stub_symbols();
            for i in 0..20i16 {
                let offset = worker * 100 + i + 2;
                let cf = build_static_class(
                    "(I)I",
                    &[
                        Instruction::Iload_0,
                        Instruction::Sipush(offset),
                        Instruction::Iadd,
                        Instruction::Ireturn,
                    ],
                    None,
                )
                .expect("build class");
                let func = compiler
                    .compile(&cf, &cf.methods[0], 0, 0, TEST_HEAP_ABI, &syms)
                    .expect("compile in shared arena");
                published
                    .write()
                    .expect("published lock")
                    .push((func, i32::from(offset)));
            }
        }));
    }

    for _ in 0..4 {
        let published = Arc::clone(&published);
        let compilers_done = Arc::clone(&compilers_done);
        let total_calls = Arc::clone(&total_calls);
        handles.push(std::thread::spawn(move || {
            let flag = 0u8;
            let mut ctx = test_jit_context(&flag);
            loop {
                let snapshot: Vec<_> = published.read().expect("published lock").clone();
                for (func, offset) in &snapshot {
                    // SAFETY: `ctx` is initialized for pure `(I)I` test methods and `func` owns
                    // `Arc<SharedJitArena>`.
                    let out = unsafe { func.call_raw(&raw mut ctx, &[7]) };
                    assert_eq!(out as i32, 7 + *offset);
                    total_calls.fetch_add(1, Ordering::Relaxed);
                }
                if compilers_done.load(Ordering::Acquire) && snapshot.len() == 81 {
                    break;
                }
            }
        }));
    }

    for handle in handles.drain(..4) {
        assert!(handle.join().is_ok(), "compiler thread panicked");
    }
    compilers_done.store(true, Ordering::Release);
    for handle in handles {
        assert!(handle.join().is_ok(), "executor thread panicked");
    }

    assert_eq!(compiler.arena_module_count(), 1);
    assert_eq!(compiler.compiled_function_count(), 81);
    assert!(compiler.arena_allocated_chunk_count() <= 8);
    assert!(total_calls.load(Ordering::Relaxed) >= 81);
    Ok(())
}

#[test]
fn large_shadow_frame_triggers_weighted_depth_overflow_before_512() -> Result<()> {
    static OVERFLOW_HIT: AtomicBool = AtomicBool::new(false);
    extern "C" fn record_overflow(_ctx: *mut FastJitContext, _bci: i32) {
        OVERFLOW_HIT.store(true, Ordering::SeqCst);
    }

    OVERFLOW_HIT.store(false, Ordering::SeqCst);
    let compiler = FastCompiler::new()?;
    let mut syms = stub_symbols();
    for (name, ptr) in &mut syms {
        if *name == symbols::THROW_STACK_OVERFLOW {
            *ptr = record_overflow as *const u8;
        }
    }

    // 2048 locals -> 16 KiB `roots_slot` -> depth_cost = 1 + (16448 / 2048) = 9,
    // so max_allowed_depth = MAX_FAST_CALL_DEPTH - 9.
    let cf = build_static_class(
        "(I)I",
        &[
            Instruction::Iload_0,
            Instruction::Iconst_1,
            Instruction::Iadd,
            Instruction::Ireturn,
        ],
        Some(2048),
    )?;
    let func = compiler.compile(&cf, &cf.methods[0], 0, 0, TEST_HEAP_ABI, &syms)?;

    let flag = 0u8;
    let mut ctx = test_jit_context(&flag);
    ctx.call_depth = MAX_FAST_CALL_DEPTH - 9;
    // SAFETY: `ctx` is initialized for `(I)I`.
    let ok_val = unsafe { func.call_raw(&raw mut ctx, &[41]) };
    assert!(!OVERFLOW_HIT.load(Ordering::SeqCst));
    assert_eq!(ok_val as i32, 42);
    assert_eq!(ctx.call_depth, MAX_FAST_CALL_DEPTH - 9);

    ctx.call_depth = MAX_FAST_CALL_DEPTH - 8;
    // SAFETY: `ctx` is initialized for `(I)I` and overflow helper records the trap cleanly.
    let _ = unsafe { func.call_raw(&raw mut ctx, &[41]) };
    assert!(OVERFLOW_HIT.load(Ordering::SeqCst));
    assert_eq!(ctx.call_depth, MAX_FAST_CALL_DEPTH - 8);
    Ok(())
}

struct BarrierTestInliner {
    field_a_cp: u16,
    field_b_cp: u16,
}

impl InlineProvider for BarrierTestInliner {
    fn with_inline_callee(
        &self,
        _caller_class_ptr: usize,
        _invoke_kind: u32,
        _cp_index: u16,
        _f: &mut InlineCalleeCallback<'_>,
    ) -> bool {
        false
    }

    fn resolve_instance_field(
        &self,
        caller_class_ptr: usize,
        cp_index: u16,
    ) -> Option<ResolvedInstanceField> {
        let byte_offset = if cp_index == self.field_a_cp {
            16
        } else if cp_index == self.field_b_cp {
            24
        } else {
            return None;
        };
        Some(ResolvedInstanceField {
            byte_offset,
            field_kind: ristretto_jit::fast::FastFieldKind::Reference,
            is_volatile: false,
            is_final: false,
            in_arena: true,
            declaring_class_ptr: caller_class_ptr,
            owner: None,
        })
    }
}

static SATB_COUNT: AtomicUsize = AtomicUsize::new(0);
static SATB_LAST_OLD: AtomicUsize = AtomicUsize::new(0);

extern "C" fn record_satb(_ctx: *mut FastJitContext, old_val: i64) {
    SATB_COUNT.fetch_add(1, Ordering::SeqCst);
    SATB_LAST_OLD.store(old_val as usize, Ordering::SeqCst);
}

#[repr(align(512))]
struct AlignedTestObj([u64; 8]);

#[expect(
    clippy::cast_possible_wrap,
    reason = "JIT FFI ABI passes 64-bit object pointers as i64"
)]
extern "C" fn alloc_from_vm_ctx(ctx: *mut FastJitContext) -> i64 {
    // SAFETY: `ctx` is initialized by the test harness with `vm_ctx` pointing to a zeroed buffer.
    unsafe { (*ctx).vm_ctx as usize as i64 }
}

fn barrier_test_heap_abi() -> FlatHeapAbi {
    FlatHeapAbi {
        card_dirty: 0,
        arena_always_contiguous: true,
        ..TEST_HEAP_ABI
    }
}

fn barrier_test_symbols() -> Vec<(&'static str, *const u8)> {
    let mut syms = stub_symbols();
    for (name, ptr) in &mut syms {
        if *name == symbols::SATB_BARRIER {
            *ptr = record_satb as *const u8;
        } else if *name == symbols::ALLOC_OBJECT_SLOW {
            *ptr = alloc_from_vm_ctx as *const u8;
        }
    }
    syms
}

fn build_barrier_test_class<'a>(
    descriptor: &str,
    build_code: impl FnOnce(u16, u16, u16) -> Vec<Instruction>,
) -> Result<(ClassFile<'a>, u16, u16)> {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("Node")?;
    let field_a = cp.add_field_ref(this_class, "a", "Ljava/lang/Object;")?;
    let field_b = cp.add_field_ref(this_class, "b", "Ljava/lang/Object;")?;
    let code_index = cp.add_utf8("Code")?;
    let name_index = cp.add_utf8("test")?;
    let descriptor_index = cp.add_utf8(descriptor)?;
    let instructions = build_code(this_class, field_a, field_b);
    let max_stack = instructions.max_stack(&cp)?;
    let mut method = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index,
        descriptor_index,
        attributes: Vec::new(),
    };
    let max_locals = instructions.max_locals(&cp, &method)?;
    method.attributes.push(Attribute::Code {
        name_index: code_index,
        max_stack,
        max_locals,
        code: instructions,
        exception_table: Vec::new(),
        attributes: Vec::new(),
    });
    let cf = ClassFile {
        constant_pool: cp,
        access_flags: ClassAccessFlags::PUBLIC,
        this_class,
        methods: vec![method],
        ..Default::default()
    };
    Ok((cf, field_a, field_b))
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end JIT barrier elision integration test"
)]
fn barrier_elision_skips_fresh_initializing_barriers_and_preserves_second_satb() -> Result<()> {
    let compiler = FastCompiler::new()?;
    let abi = barrier_test_heap_abi();
    let syms = barrier_test_symbols();

    // 1. Fresh `new` + initializing stores to two distinct fields: elides BOTH SATB and card marks.
    let (init_cf, init_first_cp, init_second_cp) = build_barrier_test_class(
        "(Ljava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;",
        |cls, first, second| {
            vec![
                Instruction::New(cls),
                Instruction::Dup,
                Instruction::Aload_0,
                Instruction::Putfield(first),
                Instruction::Dup,
                Instruction::Aload_1,
                Instruction::Putfield(second),
                Instruction::Areturn,
            ]
        },
    )?;
    let init_inliner = BarrierTestInliner {
        field_a_cp: init_first_cp,
        field_b_cp: init_second_cp,
    };
    let init_fn = compiler.compile_with_inliner(
        &init_cf,
        &init_cf.methods[0],
        0x1000,
        0x2000,
        abi,
        &syms,
        &init_inliner,
    )?;

    let mut obj_buf = AlignedTestObj([0; 8]);
    let mut cards = [1u8; 4]; // 1 = CARD_CLEAN, 0 = CARD_DIRTY
    let obj_addr = std::ptr::from_mut(&mut obj_buf).cast::<u8>() as usize;
    let bias = cards.as_mut_ptr().wrapping_sub(obj_addr >> abi.card_shift);
    let active_satb = 1u8;
    let zero_sp = 0u8;
    let mut ctx = test_jit_context(&zero_sp);
    ctx.satb_active = std::ptr::from_ref(&active_satb);
    ctx.card_table_bias = bias;
    ctx.arena_base = obj_addr;
    ctx.arena_len = 2048;
    ctx.vm_ctx = std::ptr::from_mut(&mut obj_buf).cast();

    SATB_COUNT.store(0, Ordering::SeqCst);
    SATB_LAST_OLD.store(0, Ordering::SeqCst);
    // SAFETY: `ctx` and `obj_buf` are valid for the compiled static `(Object, Object) -> Object` method.
    let ret1 = unsafe { init_fn.call_raw(&raw mut ctx, &[0x1111, 0x2222]) };
    assert_eq!(ret1 as usize, obj_addr);
    assert_eq!(obj_buf.0[2], 0x1111);
    assert_eq!(obj_buf.0[3], 0x2222);
    assert_eq!(
        SATB_COUNT.load(Ordering::SeqCst),
        0,
        "fresh init stores must elide SATB"
    );
    assert_eq!(cards[0], 1, "fresh init stores must elide card mark");

    // 2. Second write to the SAME field on the fresh object must re-enable SATB while still
    //    eliding the card mark.
    let (overwrite_cf, overwrite_first_cp, overwrite_second_cp) = build_barrier_test_class(
        "(Ljava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;",
        |cls, first, _second| {
            vec![
                Instruction::New(cls),
                Instruction::Dup,
                Instruction::Aload_0,
                Instruction::Putfield(first),
                Instruction::Dup,
                Instruction::Aload_1,
                Instruction::Putfield(first),
                Instruction::Areturn,
            ]
        },
    )?;
    let overwrite_inliner = BarrierTestInliner {
        field_a_cp: overwrite_first_cp,
        field_b_cp: overwrite_second_cp,
    };
    let overwrite_fn = compiler.compile_with_inliner(
        &overwrite_cf,
        &overwrite_cf.methods[0],
        0x1000,
        0x2000,
        abi,
        &syms,
        &overwrite_inliner,
    )?;
    obj_buf.0 = [0; 8];
    cards = [1u8; 4];
    SATB_COUNT.store(0, Ordering::SeqCst);
    SATB_LAST_OLD.store(0, Ordering::SeqCst);
    // SAFETY: `ctx` and `obj_buf` are valid for the compiled static method.
    let ret2 = unsafe { overwrite_fn.call_raw(&raw mut ctx, &[0xAAAA, 0xBBBB]) };
    assert_eq!(ret2 as usize, obj_addr);
    assert_eq!(obj_buf.0[2], 0xBBBB);
    assert_eq!(
        SATB_COUNT.load(Ordering::SeqCst),
        1,
        "second write to fresh field must run SATB"
    );
    assert_eq!(SATB_LAST_OLD.load(Ordering::SeqCst), 0xAAAA);
    assert_eq!(
        cards[0], 1,
        "fresh object still skips card mark on second write"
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

#[test]
fn barrier_elision_known_null_skips_card_and_non_fresh_relaxed_store_dirties_card() -> Result<()> {
    let compiler = FastCompiler::new()?;
    let abi = barrier_test_heap_abi();
    let syms = barrier_test_symbols();

    // 1. Existing object + `aconst_null`: preserves SATB, elides card mark.
    let (null_cf, null_first_cp, null_second_cp) =
        build_barrier_test_class("(Ljava/lang/Object;)V", |_cls, first, _second| {
            vec![
                Instruction::Aload_0,
                Instruction::Aconst_null,
                Instruction::Putfield(first),
                Instruction::Return,
            ]
        })?;
    let null_fn = compiler.compile_with_inliner(
        &null_cf,
        &null_cf.methods[0],
        0x1000,
        0x2000,
        abi,
        &syms,
        &BarrierTestInliner {
            field_a_cp: null_first_cp,
            field_b_cp: null_second_cp,
        },
    )?;

    // 2. Existing object + non-null reference: runs SATB and dirties card via relaxed store.
    let (store_cf, store_first_cp, store_second_cp) = build_barrier_test_class(
        "(Ljava/lang/Object;Ljava/lang/Object;)V",
        |_cls, first, _second| {
            vec![
                Instruction::Aload_0,
                Instruction::Aload_1,
                Instruction::Putfield(first),
                Instruction::Return,
            ]
        },
    )?;
    let store_fn = compiler.compile_with_inliner(
        &store_cf,
        &store_cf.methods[0],
        0x1000,
        0x2000,
        abi,
        &syms,
        &BarrierTestInliner {
            field_a_cp: store_first_cp,
            field_b_cp: store_second_cp,
        },
    )?;

    let mut obj_buf = AlignedTestObj([0; 8]);
    let mut cards = [1u8; 4];
    let obj_addr = std::ptr::from_mut(&mut obj_buf).cast::<u8>() as usize;
    let bias = cards.as_mut_ptr().wrapping_sub(obj_addr >> abi.card_shift);
    let active_satb = 1u8;
    let zero_sp = 0u8;
    let mut ctx = test_jit_context(&zero_sp);
    ctx.satb_active = std::ptr::from_ref(&active_satb);
    ctx.card_table_bias = bias;
    ctx.arena_base = obj_addr;
    ctx.arena_len = 2048;

    // Known null store on old object: SATB fires for old value `0xDEAD`, card stays CLEAN.
    obj_buf.0[2] = 0xDEAD;
    SATB_COUNT.store(0, Ordering::SeqCst);
    SATB_LAST_OLD.store(0, Ordering::SeqCst);
    // SAFETY: `obj_addr` points to 64-byte aligned buffer matching offset +16.
    unsafe {
        let _ = null_fn.call_raw(&raw mut ctx, &[obj_addr as u64]);
    }
    assert_eq!(obj_buf.0[2], 0);
    assert_eq!(SATB_COUNT.load(Ordering::SeqCst), 1);
    assert_eq!(SATB_LAST_OLD.load(Ordering::SeqCst), 0xDEAD);
    assert_eq!(cards[0], 1, "known-null store must skip card mark");

    // Non-null store on old object: SATB fires for `0xBEEF` and card becomes DIRTY (`0`).
    obj_buf.0[2] = 0xBEEF;
    SATB_COUNT.store(0, Ordering::SeqCst);
    SATB_LAST_OLD.store(0, Ordering::SeqCst);
    // SAFETY: `obj_addr` points to 64-byte aligned buffer matching offset +16.
    unsafe {
        let _ = store_fn.call_raw(&raw mut ctx, &[obj_addr as u64, 0xCAFE]);
    }
    assert_eq!(obj_buf.0[2], 0xCAFE);
    assert_eq!(SATB_COUNT.load(Ordering::SeqCst), 1);
    assert_eq!(SATB_LAST_OLD.load(Ordering::SeqCst), 0xBEEF);
    assert_eq!(cards[0], 0, "non-fresh reference store must dirty card");
    Ok(())
}

static EXC_MATCH_ERROR_TAKEN: AtomicUsize = AtomicUsize::new(0);

extern "C" fn mock_athrow_installs_orig(ctx: *mut FastJitContext, _bci: i32, _exc: i64) {
    // SAFETY: `ctx` is our stack-allocated `FastJitContext` in the test below.
    unsafe {
        (*ctx).pending_exception = 0x1111;
    }
}

extern "C" fn mock_exception_matches_returns_error(
    ctx: *mut FastJitContext,
    _class_ptr: *const u8,
    _catch_idx: i32,
) -> i32 {
    // Replace pending exception with a linkage-error throwable (`0x2222`) and signal `-1`.
    // SAFETY: `ctx` is our stack-allocated `FastJitContext` in the test below.
    unsafe {
        (*ctx).pending_exception = 0x2222;
    }
    -1
}

extern "C" fn mock_take_exception_records(ctx: *mut FastJitContext) -> i64 {
    EXC_MATCH_ERROR_TAKEN.fetch_add(1, Ordering::SeqCst);
    // SAFETY: `ctx` is our stack-allocated `FastJitContext` in the test below.
    unsafe {
        let exc = (*ctx).pending_exception.cast_signed();
        (*ctx).pending_exception = 0;
        exc
    }
}

#[test]
fn exception_matches_negative_error_unwinds_past_catch_all_handler() -> Result<()> {
    use ristretto_classfile::attributes::ExceptionTableEntry;

    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("ExcMatchErrorTest")?;
    let missing_catch = pool.add_class("MissingCatchClass")?;
    let code_idx = pool.add_utf8("Code")?;
    let name_idx = pool.add_utf8("run")?;
    let desc_idx = pool.add_utf8("()I")?;
    // bci 0: aconst_null
    // bci 1: athrow           (covered by both entry 0 [missing_catch] and entry 1 [catch-all])
    // bci 2: pop              (handler for missing_catch -> returns 10)
    // bci 3: bipush 10
    // bci 5: ireturn
    // bci 6: pop              (catch-all finally handler -> returns 20; MUST NOT RUN!)
    // bci 7: bipush 20
    // bci 9: ireturn
    let code = vec![
        Instruction::Aconst_null,
        Instruction::Athrow,
        Instruction::Pop,
        Instruction::Bipush(10),
        Instruction::Ireturn,
        Instruction::Pop,
        Instruction::Bipush(20),
        Instruction::Ireturn,
    ];
    let method = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: name_idx,
        descriptor_index: desc_idx,
        attributes: vec![Attribute::Code {
            name_index: code_idx,
            max_stack: 2,
            max_locals: 0,
            code,
            exception_table: vec![
                ExceptionTableEntry {
                    range_pc: 0..2,
                    handler_pc: 2,
                    catch_type: missing_catch,
                },
                ExceptionTableEntry {
                    range_pc: 0..2,
                    handler_pc: 6,
                    catch_type: 0,
                },
            ],
            attributes: vec![],
        }],
    };
    let cf = ClassFile {
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: pool,
        this_class,
        methods: vec![method],
        ..Default::default()
    };

    let mut syms = stub_symbols();
    for (name, ptr) in &mut syms {
        match *name {
            symbols::ATHROW => *ptr = mock_athrow_installs_orig as *const u8,
            symbols::EXCEPTION_MATCHES => *ptr = mock_exception_matches_returns_error as *const u8,
            symbols::TAKE_EXCEPTION => *ptr = mock_take_exception_records as *const u8,
            _ => {}
        }
    }

    let compiler = FastCompiler::new()?;
    let func = compiler.compile(&cf, &cf.methods[0], 0x1000, 0x2000, TEST_HEAP_ABI, &syms)?;
    let zero_flag = 0u8;
    let mut ctx = test_jit_context(&zero_flag);
    EXC_MATCH_ERROR_TAKEN.store(0, Ordering::SeqCst);

    // SAFETY: `ctx` is initialized for this synthetic exception-dispatch test.
    let raw = unsafe { func.call_raw(&raw mut ctx, &[]) };
    assert_eq!(raw, 0, "unwinding on catch resolution error must return 0");
    assert_eq!(
        ctx.pending_exception, 0x2222,
        "new error installed by exception_matches must propagate"
    );
    assert_eq!(
        EXC_MATCH_ERROR_TAKEN.load(Ordering::SeqCst),
        0,
        "catch-all handler must not execute when catch-type resolution fails"
    );
    Ok(())
}

#[test]
fn sync_intrinsic_trampoline_dispatches_zero_reg_and_wide_arities() -> Result<()> {
    #[repr(C)]
    struct TestDesc {
        arity: usize,
        bias: i64,
    }

    extern "C" fn test_sync_dispatch(
        _ctx: *mut FastJitContext,
        desc_ptr: *const TestDesc,
        args_ptr: *const u64,
    ) -> i64 {
        // SAFETY: `desc_ptr` is retained by the trampoline's `FastIcTable` for the test lifetime.
        let desc = unsafe { &*desc_ptr };
        if desc.arity == 0 {
            assert!(args_ptr.is_null());
            return desc.bias;
        }
        // SAFETY: trampoline passes a pointer to `desc.arity` contiguous 64-bit argument cells.
        let slice = unsafe { std::slice::from_raw_parts(args_ptr, desc.arity) };
        let sum: i64 = slice.iter().map(|&v| v.cast_signed()).sum();
        sum + desc.bias
    }

    let compiler = FastCompiler::new()?;
    let mut syms = stub_symbols();
    for (name, ptr) in &mut syms {
        if *name == symbols::CALL_SYNC_INTRINSIC {
            *ptr = test_sync_dispatch as *const u8;
        }
    }

    let flag = 0u8;
    let mut ctx = test_jit_context(&flag);

    // 0-arg trampoline (e.g. `System.nanoTime()J`).
    let desc0 = Arc::new(TestDesc { arity: 0, bias: 77 });
    let fn0 = compiler.compile_sync_intrinsic_trampoline(
        Vec::new(),
        FastValueKind::Long,
        Arc::as_ptr(&desc0) as usize,
        Arc::clone(&desc0) as Arc<dyn std::any::Any + Send + Sync>,
        &syms,
    )?;
    // SAFETY: `ctx` and 0-arg slice match `fn0`.
    assert_eq!(unsafe { fn0.call_raw(&raw mut ctx, &[]) }, 77);

    // 2-arg register-ABI trampoline.
    let desc2 = Arc::new(TestDesc { arity: 2, bias: 10 });
    let fn2 = compiler.compile_sync_intrinsic_trampoline(
        vec![FastValueKind::Int, FastValueKind::Int],
        FastValueKind::Int,
        Arc::as_ptr(&desc2) as usize,
        Arc::clone(&desc2) as Arc<dyn std::any::Any + Send + Sync>,
        &syms,
    )?;
    // SAFETY: `ctx` and 2-arg slice match `fn2`.
    assert_eq!(unsafe { fn2.call_raw(&raw mut ctx, &[15, 25]) }, 50);

    // 5-arg wide-ABI trampoline (same arity as `System.arraycopy`).
    let desc5 = Arc::new(TestDesc {
        arity: 5,
        bias: 100,
    });
    let fn5 = compiler.compile_sync_intrinsic_trampoline(
        vec![
            FastValueKind::Object,
            FastValueKind::Int,
            FastValueKind::Object,
            FastValueKind::Int,
            FastValueKind::Int,
        ],
        FastValueKind::Void,
        Arc::as_ptr(&desc5) as usize,
        Arc::clone(&desc5) as Arc<dyn std::any::Any + Send + Sync>,
        &syms,
    )?;
    // SAFETY: `ctx` and 5-arg slice match `fn5`.
    assert_eq!(unsafe { fn5.call_raw(&raw mut ctx, &[1, 2, 3, 4, 5]) }, 115);
    Ok(())
}

#[test]
fn leaf_frame_elides_shadow_on_hot_path_and_links_exact_frame_on_throw() -> Result<()> {
    static SAW_CLASS_PTR: AtomicUsize = AtomicUsize::new(0);
    static SAW_METHOD_PTR: AtomicUsize = AtomicUsize::new(0);
    static SAW_BCI: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
    static SAW_PREV_PTR: AtomicUsize = AtomicUsize::new(0);

    extern "C" fn capture_arith(ctx: *mut FastJitContext, bci: i32) {
        // SAFETY: `ctx` is live on stack and leaf throw path must have lazily linked its
        // 8-byte-aligned `FastShadowFrame`.
        let (jit_ctx, sf) = unsafe {
            let jit_ctx = &mut *ctx;
            #[expect(clippy::cast_ptr_alignment)]
            let sf = &*jit_ctx
                .shadow_frame_top
                .cast::<ristretto_jit::fast::FastShadowFrame>();
            (jit_ctx, sf)
        };
        SAW_CLASS_PTR.store(sf.class_ptr, Ordering::SeqCst);
        SAW_METHOD_PTR.store(sf.method_ptr, Ordering::SeqCst);
        SAW_BCI.store(sf.current_bci.cast_signed(), Ordering::SeqCst);
        SAW_PREV_PTR.store(sf.prev as usize, Ordering::SeqCst);
        assert_eq!(sf.current_bci.cast_signed(), bci);
        jit_ctx.pending_exception = 0xCAFE_BABE;
    }

    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("LeafDiv")?;
    let name_index = pool.add_utf8("div")?;
    let descriptor_index = pool.add_utf8("(II)I")?;
    let code_index = pool.add_utf8("Code")?;
    let method = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index,
        descriptor_index,
        attributes: vec![Attribute::Code {
            name_index: code_index,
            max_stack: 2,
            max_locals: 2,
            code: vec![
                Instruction::Iload_0,
                Instruction::Iload_1,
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
        methods: vec![method],
        ..Default::default()
    };

    let mut syms = stub_symbols();
    for (name, ptr) in &mut syms {
        if *name == symbols::THROW_ARITH {
            *ptr = capture_arith as *const u8;
        }
    }

    let compiler = FastCompiler::new()?;
    let func = compiler.compile(&cf, &cf.methods[0], 0x1111, 0x2222, TEST_HEAP_ABI, &syms)?;

    let flag = 0u8;
    let mut ctx = test_jit_context(&flag);
    let sentinel_prev = 0x4444_0000usize as *const u8;
    ctx.shadow_frame_top = sentinel_prev;
    ctx.call_depth = 7;

    // Hot path: returns 21, never touches shadow_frame_top or call_depth.
    // SAFETY: `ctx` and `(42, 2)` match `(int, int) -> int`.
    let ok = unsafe { func.call_raw(&raw mut ctx, &[42, 2]) };
    assert_eq!(ok as i32, 21);
    assert_eq!(ctx.shadow_frame_top, sentinel_prev);
    assert_eq!(ctx.call_depth, 7);

    // Cold throw path: links exact `(class_ptr, method_ptr, bci=2, prev)` during throw_arith
    // and cleanly restores `shadow_frame_top == sentinel_prev` on return!
    SAW_CLASS_PTR.store(0, Ordering::SeqCst);
    SAW_METHOD_PTR.store(0, Ordering::SeqCst);
    SAW_BCI.store(-1, Ordering::SeqCst);
    SAW_PREV_PTR.store(0, Ordering::SeqCst);
    // SAFETY: division by zero exercises cold leaf shadow-frame link/unlink.
    let _ = unsafe { func.call_raw(&raw mut ctx, &[42, 0]) };
    assert_eq!(ctx.pending_exception, 0xCAFE_BABE);
    assert_eq!(SAW_CLASS_PTR.load(Ordering::SeqCst), 0x1111);
    assert_eq!(SAW_METHOD_PTR.load(Ordering::SeqCst), 0x2222);
    assert_eq!(SAW_BCI.load(Ordering::SeqCst), 2);
    assert_eq!(SAW_PREV_PTR.load(Ordering::SeqCst), sentinel_prev as usize);
    assert_eq!(ctx.shadow_frame_top, sentinel_prev);
    Ok(())
}

#[test]
#[expect(clippy::too_many_lines)]
fn counted_loop_rce_versioning_runs_unchecked_fast_path_and_preserves_exact_oob_npe() -> Result<()>
{
    #[repr(C, align(16))]
    struct FakeIntArray {
        mark_word: u64,
        type_id: u32,
        aux: u32,
        data: [i32; 6],
    }

    static RCE_OOB_CALLS: AtomicUsize = AtomicUsize::new(0);
    static RCE_NPE_CALLS: AtomicUsize = AtomicUsize::new(0);

    extern "C" fn record_oob(ctx: *mut FastJitContext, _bci: i32, _idx: i32, _len: i32) {
        RCE_OOB_CALLS.fetch_add(1, Ordering::SeqCst);
        // SAFETY: `ctx` is live on stack.
        unsafe {
            (*ctx).pending_exception = 0x1111_2222;
        }
    }
    extern "C" fn record_npe(ctx: *mut FastJitContext, _bci: i32) {
        RCE_NPE_CALLS.fetch_add(1, Ordering::SeqCst);
        // SAFETY: `ctx` is live on stack.
        unsafe {
            (*ctx).pending_exception = 0x3333_4444;
        }
    }

    // Java:
    // static int sumWindow(int[] a, int start, int end) {
    //   int s = 0;
    //   for (int i = start; i < end; i++) {
    //     s += a[i - 1] + a[i] + a[i + 1];
    //   }
    //   return s;
    // }
    // Locals: 0=a, 1=start, 2=end, 3=s, 4=i
    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("RceHarness")?;
    let name_index = pool.add_utf8("sumWindow")?;
    let descriptor_index = pool.add_utf8("([III)I")?;
    let code_index = pool.add_utf8("Code")?;
    let code = vec![
        Instruction::Iconst_0,  // 0: s = 0
        Instruction::Istore_3,  // 1
        Instruction::Iload_1,   // 2: i = start
        Instruction::Istore(4), // 3
        // Loop header at bci 5:
        Instruction::Iload(4),      // 5: iload i
        Instruction::Iload_2,       // 7: iload end
        Instruction::If_icmpge(29), // 8 -> 37 (exit)
        Instruction::Iload_3,       // 11: s
        Instruction::Aload_0,       // 12: a
        Instruction::Iload(4),      // 13: i
        Instruction::Iconst_1,      // 15: 1
        Instruction::Isub,          // 16: i - 1
        Instruction::Iaload,        // 17: a[i - 1]
        Instruction::Aload_0,       // 18: a
        Instruction::Iload(4),      // 19: i
        Instruction::Iaload,        // 21: a[i]
        Instruction::Iadd,          // 22
        Instruction::Aload_0,       // 23: a
        Instruction::Iload(4),      // 24: i
        Instruction::Iconst_1,      // 26: 1
        Instruction::Iadd,          // 27: i + 1
        Instruction::Iaload,        // 28: a[i + 1]
        Instruction::Iadd,          // 29
        Instruction::Iadd,          // 30
        Instruction::Istore_3,      // 31: s = ...
        Instruction::Iinc(4, 1),    // 32: i++
        Instruction::Goto(-30),     // 35 -> 5
        // Exit at bci 38? Let's compute exact offsets:
        // 32: Iinc(4,1) = 3 bytes -> 35: Goto(-30) = 3 bytes -> 38!
        Instruction::Iload_3, // 38
        Instruction::Ireturn, // 39
    ];
    // Verify `If_icmpge` target = 8 + 30 = 38!
    let mut fixed_code = code;
    fixed_code[6] = Instruction::If_icmpge(30);

    let method = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index,
        descriptor_index,
        attributes: vec![Attribute::Code {
            name_index: code_index,
            max_stack: 6,
            max_locals: 5,
            code: fixed_code,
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

    let mut syms = stub_symbols();
    for (name, ptr) in &mut syms {
        if *name == symbols::THROW_AIOOBE {
            *ptr = record_oob as *const u8;
        } else if *name == symbols::THROW_NPE {
            *ptr = record_npe as *const u8;
        }
    }

    let compiler = FastCompiler::new()?;
    let func = compiler.compile(&cf, &cf.methods[0], 0x1000, 0x2000, TEST_HEAP_ABI, &syms)?;

    let arr = FakeIntArray {
        mark_word: 0,
        type_id: TEST_HEAP_ABI.type_id_int_array,
        aux: 6,
        data: [1, 2, 3, 4, 5, 6],
    };
    let arr_ptr = std::ptr::from_ref(&arr) as usize as u64;
    let flag = 0u8;
    let mut ctx = test_jit_context(&flag);

    RCE_OOB_CALLS.store(0, Ordering::SeqCst);
    RCE_NPE_CALLS.store(0, Ordering::SeqCst);

    // Valid range `[1, 5)`: fast unchecked loop runs (`a[0..=5]`).
    // i=1: 1+2+3=6, i=2: 2+3+4=9, i=3: 3+4+5=12, i=4: 4+5+6=15 => sum=42.
    // SAFETY: `arr_ptr` points to a valid 16-byte aligned flat int array of length 6.
    let sum = unsafe { func.call_raw(&raw mut ctx, &[arr_ptr, 1, 5]) };
    assert_eq!(sum as i32, 42);
    assert_eq!(ctx.pending_exception, 0);
    assert_eq!(RCE_OOB_CALLS.load(Ordering::SeqCst), 0);

    // Out-of-bounds range `[1, 6)` (`a[i + 1]` accesses index 6 at i=5): guard sends to checked
    // loop, throwing exact AIOOBE!
    // SAFETY: valid array, out-of-bounds end exercises checked fallback.
    let _ = unsafe { func.call_raw(&raw mut ctx, &[arr_ptr, 1, 6]) };
    assert_eq!(ctx.pending_exception, 0x1111_2222);
    assert_eq!(RCE_OOB_CALLS.load(Ordering::SeqCst), 1);

    // Null array with non-empty range: guard sends to checked loop, throwing exact NPE!
    ctx.pending_exception = 0;
    // SAFETY: null array tests checked fallback NPE.
    let _ = unsafe { func.call_raw(&raw mut ctx, &[0, 1, 3]) };
    assert_eq!(ctx.pending_exception, 0x3333_4444);
    assert_eq!(RCE_NPE_CALLS.load(Ordering::SeqCst), 1);

    // Null array with EMPTY range `[3, 1)`: 0 iterations, must NOT throw NPE!
    ctx.pending_exception = 0;
    // SAFETY: empty loop executes 0 iterations and returns 0 without dereferencing array.
    let empty_sum = unsafe { func.call_raw(&raw mut ctx, &[0, 3, 1]) };
    assert_eq!(empty_sum as i32, 0);
    assert_eq!(ctx.pending_exception, 0);
    assert_eq!(RCE_NPE_CALLS.load(Ordering::SeqCst), 1);
    Ok(())
}

#[test]
fn static_final_constant_branch_prunes_dead_code() -> Result<()> {
    use ristretto_jit::fast::ResolvedStaticField;

    struct ConstStaticInliner {
        flag_cp: u16,
    }
    impl InlineProvider for ConstStaticInliner {
        fn with_inline_callee(
            &self,
            _caller_class_ptr: usize,
            _invoke_kind: u32,
            _cp_index: u16,
            _f: &mut InlineCalleeCallback<'_>,
        ) -> bool {
            false
        }

        fn resolve_static_field(
            &self,
            caller_class_ptr: usize,
            cp_index: u16,
        ) -> Option<ResolvedStaticField> {
            (cp_index == self.flag_cp).then_some(ResolvedStaticField {
                cell_ptr: 0xDEAD,
                is_volatile: false,
                is_final: true,
                constant_bits: Some(0), // static final boolean DEBUG = false;
                declaring_class_ptr: caller_class_ptr,
                owner: None,
            })
        }
    }

    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("ConstPrune")?;
    let flag_ref = pool.add_field_ref(this_class, "DEBUG", "Z")?;
    let dead_call_ref = pool.add_method_ref(this_class, "neverCalled", "()V")?;
    let name_index = pool.add_utf8("run")?;
    let descriptor_index = pool.add_utf8("()I")?;
    let code_index = pool.add_utf8("Code")?;
    // 0: getstatic DEBUG (3B)
    // 3: ifeq +6 -> 9 (3B)
    // 6: invokestatic neverCalled (3B) -- dead branch!
    // 9: bipush 42 (2B)
    // 11: ireturn (1B)
    let code = vec![
        Instruction::Getstatic(flag_ref),
        Instruction::Ifeq(6),
        Instruction::Invokestatic(dead_call_ref),
        Instruction::Bipush(42),
        Instruction::Ireturn,
    ];
    let cf = ClassFile {
        constant_pool: pool,
        access_flags: ClassAccessFlags::PUBLIC,
        this_class,
        methods: vec![Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index,
            descriptor_index,
            attributes: vec![Attribute::Code {
                name_index: code_index,
                max_stack: 2,
                max_locals: 0,
                code,
                exception_table: Vec::new(),
                attributes: Vec::new(),
            }],
        }],
        ..Default::default()
    };

    let compiler = FastCompiler::new()?;
    let syms = stub_symbols();
    let inliner = ConstStaticInliner { flag_cp: flag_ref };
    let func = compiler.compile_with_inliner(
        &cf,
        &cf.methods[0],
        0x1000,
        0x2000,
        TEST_HEAP_ABI,
        &syms,
        &inliner,
    )?;
    // Dead `invokestatic` must have been completely pruned (zero CallIc slots allocated).
    assert_eq!(func.ic_table().calls.len(), 0);

    let flag = 0u8;
    let mut ctx = test_jit_context(&flag);
    // SAFETY: valid test JIT context; compiled method takes 0 args and returns 42.
    let res = unsafe { func.call_raw(&raw mut ctx, &[]) };
    assert_eq!(res as i32, 42);
    assert_eq!(ctx.pending_exception, 0);
    Ok(())
}

static GROUPED_FALLBACK_CALLS: AtomicUsize = AtomicUsize::new(0);

extern "C" fn grouped_fallback_invoke_slow(
    _ctx: *mut FastJitContext,
    _bci: i32,
    _class_ptr: *const u8,
    _kind: i32,
    _cp_idx: i32,
    _ic_ptr: *const CallIc,
    _ic_table_ptr: *const FastIcTable,
    _args_ptr: *const u64,
    _nargs: i32,
) -> i64 {
    GROUPED_FALLBACK_CALLS.fetch_add(1, Ordering::SeqCst);
    999
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end grouped guarded inlining integration test"
)]
fn grouped_guarded_inlining_shares_body_across_subclasses() -> Result<()> {
    #[repr(C)]
    struct FakeObj {
        mark_word: u64,
        type_id: u32,
        aux: u32,
    }

    struct GroupedSpecInliner<'a> {
        callee_cf: &'a ClassFile<'a>,
        callee_method: &'a Method,
        target_cp: u16,
    }
    impl InlineProvider for GroupedSpecInliner<'_> {
        fn is_tier2(&self) -> bool {
            true
        }

        fn with_inline_callee(
            &self,
            _caller_class_ptr: usize,
            _invoke_kind: u32,
            _cp_index: u16,
            _f: &mut InlineCalleeCallback<'_>,
        ) -> bool {
            false
        }

        fn with_speculative_callees(
            &self,
            _caller_class_ptr: usize,
            _caller_scope_id: usize,
            _bci: usize,
            _invoke_kind: u32,
            cp_index: u16,
            f: &mut ristretto_jit::fast::SpeculativeCalleeCallback<'_>,
        ) -> usize {
            if cp_index != self.target_cp {
                return 0;
            }
            // Three distinct subclass type_ids all inheriting the exact same base method!
            for tid in [101u32, 102u32, 103u32] {
                f(
                    tid,
                    self.callee_cf,
                    self.callee_method,
                    0x3000,
                    0x4000,
                    None,
                );
            }
            3
        }
    }

    let mut pool = ConstantPool::default();
    let base_class = pool.add_class("Base")?;
    let call_ref = pool.add_method_ref(base_class, "compute", "(I)I")?;
    let code_index = pool.add_utf8("Code")?;
    let outer_name = pool.add_utf8("caller")?;
    let outer_desc = pool.add_utf8("(LBase;I)I")?;
    let target_name = pool.add_utf8("compute")?;
    let target_desc = pool.add_utf8("(I)I")?;

    let outer_method = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: outer_name,
        descriptor_index: outer_desc,
        attributes: vec![Attribute::Code {
            name_index: code_index,
            max_stack: 2,
            max_locals: 2,
            code: vec![
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Invokevirtual(call_ref),
                Instruction::Ireturn,
            ],
            exception_table: Vec::new(),
            attributes: Vec::new(),
        }],
    };
    let target_method = Method {
        access_flags: MethodAccessFlags::PUBLIC,
        name_index: target_name,
        descriptor_index: target_desc,
        attributes: vec![Attribute::Code {
            name_index: code_index,
            max_stack: 2,
            max_locals: 2,
            code: vec![
                Instruction::Iload_1,
                Instruction::Bipush(7),
                Instruction::Iadd,
                Instruction::Ireturn,
            ],
            exception_table: Vec::new(),
            attributes: Vec::new(),
        }],
    };
    let cf = ClassFile {
        constant_pool: pool,
        access_flags: ClassAccessFlags::PUBLIC,
        this_class: base_class,
        methods: vec![outer_method, target_method],
        ..Default::default()
    };

    let mut syms = stub_symbols();
    for (name, ptr) in &mut syms {
        if *name == symbols::INVOKE_SLOW {
            *ptr = grouped_fallback_invoke_slow as *const u8;
        }
    }

    let compiler = FastCompiler::new()?;
    let inliner = GroupedSpecInliner {
        callee_cf: &cf,
        callee_method: &cf.methods[1],
        target_cp: call_ref,
    };
    let func = compiler.compile_with_inliner(
        &cf,
        &cf.methods[0],
        0x1000,
        0x2000,
        TEST_HEAP_ABI,
        &syms,
        &inliner,
    )?;
    // Grouping 3 subclasses sharing 1 method must produce exactly 1 inline frame, not 3!
    assert_eq!(func.ic_table().inline_frames.len(), 1);

    let flag = 0u8;
    let mut ctx = test_jit_context(&flag);
    GROUPED_FALLBACK_CALLS.store(0, Ordering::SeqCst);

    for tid in [101u32, 102u32, 103u32] {
        let obj = FakeObj {
            mark_word: 0,
            type_id: tid,
            aux: 0,
        };
        let ptr = std::ptr::from_ref(&obj) as usize as u64;
        // SAFETY: valid object header with matching grouped `type_id`.
        let r = unsafe { func.call_raw(&raw mut ctx, &[ptr, 35]) };
        assert_eq!(r as i32, 42);
        assert_eq!(ctx.pending_exception, 0);
    }
    assert_eq!(GROUPED_FALLBACK_CALLS.load(Ordering::SeqCst), 0);

    // Unseen 4th subclass misses guarded check and falls back cleanly through CallIc.
    let other = FakeObj {
        mark_word: 0,
        type_id: 204,
        aux: 0,
    };
    let ptr = std::ptr::from_ref(&other) as usize as u64;
    // SAFETY: valid object header with unseen `type_id`.
    let fallback_r = unsafe { func.call_raw(&raw mut ctx, &[ptr, 35]) };
    assert_eq!(fallback_r as i32, 999);
    assert_eq!(GROUPED_FALLBACK_CALLS.load(Ordering::SeqCst), 1);
    Ok(())
}

static COLD_THROW_CALLS: AtomicUsize = AtomicUsize::new(0);
static COLD_THROW_SAW_NULL_IC: AtomicUsize = AtomicUsize::new(0);
static COLD_THROW_SAW_LINKED_FRAME: AtomicUsize = AtomicUsize::new(0);

extern "C" fn cold_throw_invoke_slow(
    ctx: *mut FastJitContext,
    _bci: i32,
    _class_ptr: *const u8,
    _kind: i32,
    _cp_idx: i32,
    ic_ptr: *const CallIc,
    _ic_table_ptr: *const FastIcTable,
    _args_ptr: *const u64,
    _nargs: i32,
) -> i64 {
    COLD_THROW_CALLS.fetch_add(1, Ordering::SeqCst);
    if ic_ptr.is_null() {
        COLD_THROW_SAW_NULL_IC.fetch_add(1, Ordering::SeqCst);
    }
    // SAFETY: `ctx` is live on stack during the JIT call.
    if unsafe { !(*ctx).shadow_frame_top.is_null() } {
        COLD_THROW_SAW_LINKED_FRAME.fetch_add(1, Ordering::SeqCst);
    }
    0xCAFE_BABEi64
}

extern "C" fn record_athrow_exc(ctx: *mut FastJitContext, _bci: i32, exc: i64) {
    // SAFETY: `ctx` is live on stack during the JIT call.
    unsafe {
        (*ctx).pending_exception = exc.cast_unsigned();
    }
}

extern "C" fn match_all_exc(_ctx: *mut FastJitContext, _cls: *const u8, _cp_idx: i32) -> i32 {
    1
}

extern "C" fn take_pending_exc(ctx: *mut FastJitContext) -> i64 {
    // SAFETY: `ctx` is live on stack during the JIT call.
    unsafe {
        let exc = (*ctx).pending_exception;
        (*ctx).pending_exception = 0;
        exc.cast_signed()
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end inlined try/catch and lazy-leaf cold throw tail integration test"
)]
fn inlined_callee_try_catch_and_cold_throw_tail_leaf_frame() -> Result<()> {
    struct DirectCalleeInliner<'a> {
        cf: &'a ClassFile<'a>,
        callee: &'a Method,
        callee_cp: u16,
    }
    impl InlineProvider for DirectCalleeInliner<'_> {
        fn with_inline_callee(
            &self,
            _caller_class_ptr: usize,
            _invoke_kind: u32,
            cp_index: u16,
            f: &mut InlineCalleeCallback<'_>,
        ) -> bool {
            if cp_index == self.callee_cp {
                f(
                    self.cf,
                    self.callee,
                    0x1000,
                    0x2001,
                    ristretto_jit::fast::InlineCalleeKind::Direct,
                    None,
                );
                true
            } else {
                false
            }
        }
    }

    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("InlineTryCatch")?;
    let exc_class = pool.add_class("java/lang/RuntimeException")?;
    let callee_ref = pool.add_method_ref(this_class, "guarded", "(I)I")?;
    let make_exc_ref =
        pool.add_method_ref(this_class, "makeExc", "()Ljava/lang/RuntimeException;")?;
    let code_index = pool.add_utf8("Code")?;
    let outer_name = pool.add_utf8("caller")?;
    let outer_desc = pool.add_utf8("(I)I")?;
    let inner_name = pool.add_utf8("guarded")?;
    let inner_desc = pool.add_utf8("(I)I")?;

    // Callee `guarded(int x)`:
    // 0: iload_0 (1B)
    // 1: ifge +8 -> 9 (3B)
    // 4: invokestatic makeExc() (3B) -- inside `try` covered by catch, returns exception
    // 7: athrow (1B) -- caught at 12!
    // 8: nop (1B)
    // 9: iload_0 (1B)
    // 10: ireturn (1B)
    // 11: nop (1B)
    // 12: pop (1B) -- handler for [0..8): catches exception and returns -1!
    // 13: iconst_m1 (1B)
    // 14: ireturn (1B)
    let inner_code = vec![
        Instruction::Iload_0,
        Instruction::Ifge(8),
        Instruction::Invokestatic(make_exc_ref),
        Instruction::Athrow,
        Instruction::Nop,
        Instruction::Iload_0,
        Instruction::Ireturn,
        Instruction::Nop,
        Instruction::Pop,
        Instruction::Iconst_m1,
        Instruction::Ireturn,
    ];
    let inner_exc_table = vec![ristretto_classfile::attributes::ExceptionTableEntry {
        range_pc: 0..8,
        handler_pc: 12,
        catch_type: exc_class,
    }];

    // Caller `caller(int x)`:
    // 0: iload_0 (1B)
    // 1: bipush -100 (2B)
    // 3: if_icmpge +7 -> 10 (3B)
    // 6: invokestatic makeExc() (3B) -- uncaught `athrow`-only cold tail (`!reaches_return`)!
    // 9: athrow (1B)
    // 10: iload_0 (1B)
    // 11: invokestatic guarded(int) (3B) -- Direct-inlined callee with its own `try/catch`!
    // 14: ireturn (1B)
    let outer_code = vec![
        Instruction::Iload_0,
        Instruction::Bipush(-100),
        Instruction::If_icmpge(7),
        Instruction::Invokestatic(make_exc_ref),
        Instruction::Athrow,
        Instruction::Iload_0,
        Instruction::Invokestatic(callee_ref),
        Instruction::Ireturn,
    ];

    let cf = ClassFile {
        constant_pool: pool,
        access_flags: ClassAccessFlags::PUBLIC,
        this_class,
        methods: vec![
            Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: outer_name,
                descriptor_index: outer_desc,
                attributes: vec![Attribute::Code {
                    name_index: code_index,
                    max_stack: 3,
                    max_locals: 1,
                    code: outer_code,
                    exception_table: Vec::new(),
                    attributes: Vec::new(),
                }],
            },
            Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: inner_name,
                descriptor_index: inner_desc,
                attributes: vec![Attribute::Code {
                    name_index: code_index,
                    max_stack: 3,
                    max_locals: 1,
                    code: inner_code,
                    exception_table: inner_exc_table,
                    attributes: Vec::new(),
                }],
            },
        ],
        ..Default::default()
    };

    let mut syms = stub_symbols();
    for (name, ptr) in &mut syms {
        if *name == symbols::INVOKE_SLOW {
            *ptr = cold_throw_invoke_slow as *const u8;
        } else if *name == symbols::ATHROW {
            *ptr = record_athrow_exc as *const u8;
        } else if *name == symbols::EXCEPTION_MATCHES {
            *ptr = match_all_exc as *const u8;
        } else if *name == symbols::TAKE_EXCEPTION {
            *ptr = take_pending_exc as *const u8;
        }
    }

    let compiler = FastCompiler::new()?;
    let inliner = DirectCalleeInliner {
        cf: &cf,
        callee: &cf.methods[1],
        callee_cp: callee_ref,
    };
    let func = compiler.compile_with_inliner(
        &cf,
        &cf.methods[0],
        0x1000,
        0x2000,
        TEST_HEAP_ABI,
        &syms,
        &inliner,
    )?;
    // `guarded` (which has an exception_table) must be inlined!
    assert_eq!(func.ic_table().inline_frames.len(), 1);

    let flag = 0u8;
    let mut ctx = test_jit_context(&flag);
    COLD_THROW_CALLS.store(0, Ordering::SeqCst);
    COLD_THROW_SAW_NULL_IC.store(0, Ordering::SeqCst);
    COLD_THROW_SAW_LINKED_FRAME.store(0, Ordering::SeqCst);

    // 1. Hot normal path (`x = 12`): returns 12 with zero shadow frame overhead.
    // SAFETY: valid test context.
    let ok_r = unsafe { func.call_raw(&raw mut ctx, &[12]) };
    assert_eq!(ok_r as i32, 12);
    assert_eq!(ctx.pending_exception, 0);
    assert!(ctx.shadow_frame_top.is_null());

    // 2. Caught exception inside inlined callee (`x = -5`): callee's `try/catch` recovers `-1`.
    // SAFETY: valid test context.
    let caught_r = unsafe { func.call_raw(&raw mut ctx, &[u64::from((-5i32).cast_unsigned())]) };
    assert_eq!(caught_r as i32, -1);
    assert_eq!(ctx.pending_exception, 0);
    assert!(ctx.shadow_frame_top.is_null());

    // 3. Uncaught cold `athrow`-only tail (`x = -120`): calls `makeExc` with null `CallIc` AND
    //    lazily linked `FastShadowFrame`, then unlinks cleanly after `athrow`!
    let prev_null_ics = COLD_THROW_SAW_NULL_IC.load(Ordering::SeqCst);
    // SAFETY: valid test context.
    let _ = unsafe { func.call_raw(&raw mut ctx, &[u64::from((-120i32).cast_unsigned())]) };
    assert_eq!(ctx.pending_exception, 0xCAFE_BABE);
    assert!(ctx.shadow_frame_top.is_null());
    assert_eq!(
        COLD_THROW_SAW_NULL_IC.load(Ordering::SeqCst),
        prev_null_ics + 1
    );
    assert!(COLD_THROW_SAW_LINKED_FRAME.load(Ordering::SeqCst) >= 2);
    Ok(())
}
