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
    IndyIc, InlineCalleeCallback, InlineProvider, MAX_FAST_CALL_DEPTH, PIC_ENTRIES,
    ResolvedInstanceField, symbols,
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
        thin_lock_pad: 0,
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
    _ic_table_ptr: *const FastIcTable,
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
    // SAFETY: `ic_ptr` points to the compiled function's pinned `CallIc`.
    let ic = unsafe { &*ic_ptr };
    let state = ic.state.load(Ordering::Acquire);
    if matches!(state, CallIc::UNRESOLVED | CallIc::POLYMORPHIC_FAST) {
        let count = ic.pic_count.load(Ordering::Acquire) as usize;
        if count < PIC_ENTRIES {
            ic.pic_fn_ptrs[count].store(fn_addr, Ordering::Release);
            ic.pic_type_ids[count].store(tid, Ordering::Release);
            ic.pic_count.store((count + 1) as u32, Ordering::Release);
            ic.state.store(CallIc::POLYMORPHIC_FAST, Ordering::Release);
        } else {
            ic.state.store(CallIc::MEGAMORPHIC, Ordering::Release);
        }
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

    // 5th distinct receiver type transitions CallIc to MEGAMORPHIC.
    let ptr5 = std::ptr::from_ref(&h5) as usize as u64;
    // SAFETY: valid 5th receiver header.
    let res5 = unsafe { virt_fn.call_raw(&raw mut ctx, &[ptr5, 5]) };
    assert_eq!(res5 as i32, 55);
    assert_eq!(
        virt_fn.ic_table().calls[0].state_value(),
        CallIc::MEGAMORPHIC
    );
    assert_eq!(PIC_SLOW_CALLS.load(Ordering::SeqCst), 5);
    // Megamorphic site routes all calls (even previously cached h1) to invoke_slow.
    let ptr1 = std::ptr::from_ref(&h1) as usize as u64;
    // SAFETY: valid receiver header.
    let res1 = unsafe { virt_fn.call_raw(&raw mut ctx, &[ptr1, 5]) };
    assert_eq!(res1 as i32, 15);
    assert_eq!(PIC_SLOW_CALLS.load(Ordering::SeqCst), 6);

    // reset_calls() clears all PIC slots back to UNRESOLVED and bumps epoch cleanly.
    let prev_epoch = virt_fn.ic_table().calls[0].epoch.load(Ordering::Acquire);
    virt_fn.ic_table().reset_calls();
    assert_eq!(
        virt_fn.ic_table().calls[0].state_value(),
        CallIc::UNRESOLVED
    );
    assert_eq!(virt_fn.ic_table().calls[0].pic_len(), 0);
    assert_eq!(
        virt_fn.ic_table().calls[0].epoch.load(Ordering::Acquire),
        prev_epoch + 2
    );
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
    // so max_allowed_depth = 512 - 9 = 503.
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
    assert_eq!(ic.pic_fn_ptrs[0].load(Ordering::Acquire), 0x2222);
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
