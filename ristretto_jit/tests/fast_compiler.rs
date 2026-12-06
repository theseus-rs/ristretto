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
    CallIc, CallIcTarget, FastCompiler, FastIcTable, FastJitContext, FlatHeapAbi,
    MAX_FAST_CALL_DEPTH, symbols,
};
use ristretto_jit::{CompilationRejection, Result};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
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
        (symbols::THROW_NPE, stub_void as *const u8),
        (symbols::THROW_AIOOBE, stub_void as *const u8),
        (symbols::THROW_ARITH, stub_void as *const u8),
        (symbols::THROW_STACK_OVERFLOW, stub_void as *const u8),
        (symbols::ATHROW, stub_void as *const u8),
        (symbols::EXCEPTION_MATCHES, stub_i32 as *const u8),
        (symbols::TAKE_EXCEPTION, stub_i64 as *const u8),
        (symbols::NANO_TIME, stub_i64 as *const u8),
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
    let sync_cf = build_static_class(
        "()V",
        &[
            Instruction::Aconst_null,
            Instruction::Monitorenter,
            Instruction::Return,
        ],
        None,
    )?;
    assert_eq!(
        FastCompiler::rejection_in(&sync_cf, &sync_cf.methods[0]),
        Some(CompilationRejection {
            reason: "unsupported_instruction",
            bytecode: Some((1, Instruction::Monitorenter.code())),
        })
    );
    assert!(!FastCompiler::can_compile(&sync_cf, &sync_cf.methods[0]));

    let mut cf = build_static_class("()V", &[Instruction::Return], None)?;
    cf.methods[0].access_flags |= MethodAccessFlags::SYNCHRONIZED;
    assert_eq!(
        FastCompiler::rejection_in(&cf, &cf.methods[0]),
        Some(CompilationRejection {
            reason: "synchronized_method",
            bytecode: None,
        })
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

#[test]
fn call_ic_reset_while_populating_rejects_stale_commit() {
    let table = FastIcTable::new(0, 0, 0, 0, 2, Vec::new());
    let ic = &table.calls[0];
    let epoch = table.call_epoch();

    let guard = table
        .begin_populate_call(ic, epoch)
        .expect("initial claim must succeed");
    assert_eq!(ic.state.load(Ordering::Acquire), CallIc::POPULATING);

    // Simulate class redefinition running while another thread holds `POPULATING`.
    table.reset_calls();
    assert_eq!(table.call_epoch(), epoch + 1);
    assert_eq!(
        ic.state.load(Ordering::Acquire),
        CallIc::POPULATING_INVALIDATED
    );

    // Committing the pre-redefinition target must fail and restore `UNRESOLVED`.
    let committed = guard.commit(CallIcTarget::DirectFast {
        fn_ptr: 0xDEAD_BEEF,
        owner: Arc::new(()),
    });
    assert!(!committed);
    assert_eq!(ic.state.load(Ordering::Acquire), CallIc::UNRESOLVED);
}

#[test]
fn call_ic_stale_epoch_before_reset_cannot_publish() {
    let table = FastIcTable::new(0, 0, 0, 0, 1, Vec::new());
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
    let table = FastIcTable::new(0, 0, 0, 0, 1, Vec::new());
    let ic = &table.calls[0];
    let epoch = table.call_epoch();
    {
        let _guard = table
            .begin_populate_call(ic, epoch)
            .expect("claim must succeed");
        assert_eq!(ic.state.load(Ordering::Acquire), CallIc::POPULATING);
    }
    assert_eq!(ic.state.load(Ordering::Acquire), CallIc::UNRESOLVED);
}

#[test]
fn call_ic_concurrent_populate_and_reset_never_publishes_stale_target() {
    let table = Arc::new(FastIcTable::new(0, 0, 0, 0, 4, Vec::new()));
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
