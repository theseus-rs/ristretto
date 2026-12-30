#![allow(unsafe_code)]
#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::indexing_slicing,
    clippy::panic_in_result_fn,
    reason = "focused FastCompiler integration tests use direct fixture indexing and raw ABI calls"
)]

#[path = "fast_compiler/barriers_and_inlining.rs"]
mod barriers_and_inlining;
#[path = "fast_compiler/calls_fields_cov.rs"]
mod calls_fields_cov;
#[path = "fast_compiler/ea_jni_cov.rs"]
mod ea_jni_cov;
#[path = "fast_compiler/ic_and_legacy_cov.rs"]
mod ic_and_legacy_cov;
#[path = "fast_compiler/ic_and_sync.rs"]
mod ic_and_sync;
#[path = "fast_compiler/loop_if_cov.rs"]
mod loop_if_cov;
#[path = "../data/narrow_return_cases.rs"]
mod narrow_cases;
#[path = "fast_compiler/polish_96pct.rs"]
mod polish_96pct;
#[path = "fast_compiler/polish_calls_fields.rs"]
mod polish_calls_fields;
#[path = "fast_compiler/polish_loops_if.rs"]
mod polish_loops_if;

use ristretto_classfile::attributes::{Attribute, Instruction, MaxLocals, MaxStack};
use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, Method, MethodAccessFlags};
use ristretto_jit::fast::{
    FastCompiler, FastJitContext, FlatHeapAbi, MAX_FAST_CALL_DEPTH, symbols,
};
use ristretto_jit::{CompilationRejection, Result};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

pub(crate) const TEST_HEAP_ABI: FlatHeapAbi = FlatHeapAbi {
    header_size: 16,
    mark_word_offset: 0,
    type_id_offset: 8,
    aux_offset: 12,
    block_mask: 0x7FFF,
    obj_start_bitmap_offset: 0,
    mark_bitmap_offset: 0,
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

pub(crate) fn stub_symbols() -> Vec<(&'static str, *const u8)> {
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
        (symbols::DEOPT_TRAP, stub_i64 as *const u8),
    ]
}

pub(crate) fn test_jit_context(flag: &u8) -> FastJitContext {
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
        bias_mark_pattern: 0,
        class_mirrors: std::ptr::null(),
        native_mem_occupancy: std::ptr::null(),
        cached_jni_env: std::ptr::null_mut(),
        gc_slot_state: std::ptr::null_mut(),
        gc_slot_shadow_frame_top: std::ptr::null_mut(),
        gc_slot_tlab_epoch: std::ptr::null(),
        instance_meta: std::ptr::null(),
        primary_displays: std::ptr::null(),
        native_mem_regions: std::ptr::null(),
        copy_memory_fast: std::ptr::null(),
        native_mem_last_slot: 0,
    }
}

pub(crate) fn build_static_class<'a>(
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
        "../fixtures/narrow_return/NarrowReturnWorkload.class"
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
pub(crate) struct FakeHeader {
    pub(crate) mark_word: u64,
    pub(crate) type_id: u32,
    pub(crate) aux: u32,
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
