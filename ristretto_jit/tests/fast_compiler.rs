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
use ristretto_jit::fast::{FastCompiler, FastJitContext, FlatHeapAbi, symbols};
use ristretto_jit::{CompilationRejection, Result};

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
