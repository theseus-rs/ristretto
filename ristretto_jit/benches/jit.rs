//! Criterion benchmarks for `ristretto_jit` (Tier-1 vs Tier-2 native Cranelift compilation
//! throughput, counted-loop RCE/EA compilation, and WebAssembly JIT module emission).
#![expect(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::too_many_lines,
    reason = "benchmarks construct static fixtures and must fail fast rather than timing errors"
)]

use criterion::{Criterion, criterion_group, criterion_main};
use std::hint::black_box;
use std::time::Duration;

#[cfg(any(
    target_family = "wasm",
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
))]
fn bench_jit(criterion: &mut Criterion) {
    use ristretto_classfile::attributes::{Attribute, Instruction, MaxLocals, MaxStack};
    use ristretto_classfile::{
        ClassAccessFlags, ClassFile, ConstantPool, Method, MethodAccessFlags,
    };
    use ristretto_jit::fast::{FastCompiler, FlatHeapAbi, InlineProvider, symbols};

    const HEAP_ABI: FlatHeapAbi = FlatHeapAbi {
        header_size: 16,
        mark_word_offset: 0,
        type_id_offset: 8,
        aux_offset: 12,
        block_mask: 0x7FFF,
        mark_bitmap_offset: 0,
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

    #[cfg(not(target_family = "wasm"))]
    extern "C" fn stub_void() {}
    #[cfg(not(target_family = "wasm"))]
    extern "C" fn stub_i64() -> i64 {
        0
    }
    #[cfg(not(target_family = "wasm"))]
    extern "C" fn stub_i32() -> i32 {
        0
    }

    struct TierProvider(bool);

    impl InlineProvider for TierProvider {
        fn with_inline_callee(
            &self,
            _caller_class_ptr: usize,
            _call_bci: u32,
            _cp_idx: u16,
            _cb: &mut ristretto_jit::fast::InlineCalleeCallback<'_>,
        ) -> bool {
            false
        }

        fn is_tier2(&self) -> bool {
            self.0
        }
    }

    let build_class = |descriptor: &str, instructions: Vec<Instruction>| -> ClassFile<'static> {
        let mut cp = ConstantPool::default();
        let this_class = cp.add_class("BenchKernel").expect("class");
        let code_idx = cp.add_utf8("Code").expect("code");
        let name_idx = cp.add_utf8("run").expect("name");
        let desc_idx = cp.add_utf8(descriptor).expect("desc");
        let max_stack = instructions.max_stack(&cp).expect("max_stack");
        let mut method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: name_idx,
            descriptor_index: desc_idx,
            attributes: Vec::new(),
        };
        let max_locals = instructions.max_locals(&cp, &method).expect("max_locals");
        method.attributes.push(Attribute::Code {
            name_index: code_idx,
            max_stack,
            max_locals: max_locals.max(4),
            code: instructions,
            exception_table: Vec::new(),
            attributes: Vec::new(),
        });
        ClassFile {
            constant_pool: cp,
            access_flags: ClassAccessFlags::PUBLIC,
            this_class,
            methods: vec![method],
            ..Default::default()
        }
    };

    // Simple arithmetic leaf method
    let leaf_cf = build_class(
        "(II)I",
        vec![
            Instruction::Iload_0,
            Instruction::Iload_1,
            Instruction::Imul,
            Instruction::Iload_0,
            Instruction::Iadd,
            Instruction::Iconst_3,
            Instruction::Ixor,
            Instruction::Ireturn,
        ],
    );

    // Counted loop summing array elements (exercises CFG, safepoint poll, RCE, loop opts)
    let loop_cf = build_class(
        "([I)I",
        vec![
            Instruction::Iconst_0,      // 0
            Instruction::Istore_1,      // 1
            Instruction::Iconst_0,      // 2
            Instruction::Istore_2,      // 3
            Instruction::Iload_2,       // bci 4
            Instruction::Aload_0,       // bci 5
            Instruction::Arraylength,   // bci 6
            Instruction::If_icmpge(15), // bci 7 (+15 -> bci 22 Iload_1)
            Instruction::Iload_1,       // bci 10
            Instruction::Aload_0,       // bci 11
            Instruction::Iload_2,       // bci 12
            Instruction::Iaload,        // bci 13
            Instruction::Iadd,          // bci 14
            Instruction::Istore_1,      // bci 15
            Instruction::Iinc(2, 1),    // bci 16
            Instruction::Goto(-15),     // bci 19 (-15 -> bci 4 Iload_2)
            Instruction::Iload_1,       // bci 22
            Instruction::Ireturn,       // bci 23
        ],
    );

    #[cfg(not(target_family = "wasm"))]
    {
        let helper_symbols: Vec<(&'static str, *const u8)> = vec![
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
        ];

        let mut group = criterion.benchmark_group("ristretto_jit/native");
        group.bench_function("tier1_leaf_compile", |b| {
            let compiler = FastCompiler::new().expect("compiler");
            let provider = TierProvider(false);
            b.iter(|| {
                let func = compiler
                    .compile_with_inliner(
                        black_box(&leaf_cf),
                        &leaf_cf.methods[0],
                        0x1000,
                        0x2000,
                        HEAP_ABI,
                        &helper_symbols,
                        &provider,
                    )
                    .expect("compile leaf");
                black_box(func.code_bytes())
            });
        });

        group.bench_function("tier1_counted_loop_compile", |b| {
            let compiler = FastCompiler::new().expect("compiler");
            let provider = TierProvider(false);
            b.iter(|| {
                let func = compiler
                    .compile_with_inliner(
                        black_box(&loop_cf),
                        &loop_cf.methods[0],
                        0x1000,
                        0x2000,
                        HEAP_ABI,
                        &helper_symbols,
                        &provider,
                    )
                    .expect("compile loop t1");
                black_box(func.code_bytes())
            });
        });

        group.bench_function("tier2_counted_loop_compile", |b| {
            let compiler = FastCompiler::new().expect("compiler");
            let provider = TierProvider(true);
            b.iter(|| {
                let func = compiler
                    .compile_with_inliner(
                        black_box(&loop_cf),
                        &loop_cf.methods[0],
                        0x1000,
                        0x2000,
                        HEAP_ABI,
                        &helper_symbols,
                        &provider,
                    )
                    .expect("compile loop t2");
                black_box(func.code_bytes())
            });
        });
        group.finish();
    }

    let helper_slots: Vec<(&'static str, u32)> = vec![
        (symbols::SAFEPOINT_POLL, 1),
        (symbols::SATB_BARRIER, 2),
        (symbols::CARD_MARK_SLOW, 3),
        (symbols::ALLOC_OBJECT_SLOW, 4),
        (symbols::NEWARRAY_SLOW, 5),
        (symbols::ANEWARRAY_SLOW, 6),
        (symbols::MULTIANEWARRAY_SLOW, 7),
        (symbols::GETFIELD_SLOW, 8),
        (symbols::PUTFIELD_SLOW, 9),
        (symbols::GETSTATIC_SLOW, 10),
        (symbols::PUTSTATIC_SLOW, 11),
        (symbols::AASTORE_SLOW, 12),
        (symbols::CHECKCAST_SLOW, 13),
        (symbols::INSTANCEOF_SLOW, 14),
        (symbols::LDC_SLOW, 15),
        (symbols::INVOKE_SLOW, 16),
        (symbols::INVOKEDYNAMIC_SLOW, 17),
        (symbols::MONITORENTER, 18),
        (symbols::MONITORENTER_STATIC, 19),
        (symbols::MONITOREXIT, 20),
        (symbols::THROW_NPE, 21),
        (symbols::THROW_AIOOBE, 22),
        (symbols::THROW_ARITH, 23),
        (symbols::THROW_STACK_OVERFLOW, 24),
        (symbols::ATHROW, 25),
        (symbols::EXCEPTION_MATCHES, 26),
        (symbols::TAKE_EXCEPTION, 27),
        (symbols::CALL_SYNC_INTRINSIC, 28),
        (symbols::DEOPT_TRAP, 29),
    ];
    let mut wasm_group = criterion.benchmark_group("ristretto_jit/wasm_emit");
    wasm_group.bench_function("tier1_counted_loop_wasm_bytes", |b| {
        let provider = TierProvider(false);
        b.iter(|| {
            let module = FastCompiler::compile_wasm_bytes_with_inliner(
                black_box(&loop_cf),
                &loop_cf.methods[0],
                0x1000,
                0x2000,
                HEAP_ABI,
                &helper_slots,
                &provider,
                true,
            )
            .expect("compile wasm t1");
            black_box(module.wasm_bytes.len())
        });
    });
    wasm_group.bench_function("tier2_counted_loop_wasm_bytes", |b| {
        let provider = TierProvider(true);
        b.iter(|| {
            let module = FastCompiler::compile_wasm_bytes_with_inliner(
                black_box(&loop_cf),
                &loop_cf.methods[0],
                0x1000,
                0x2000,
                HEAP_ABI,
                &helper_slots,
                &provider,
                true,
            )
            .expect("compile wasm t2");
            black_box(module.wasm_bytes.len())
        });
    });
    wasm_group.finish();
}

#[cfg(not(any(
    target_family = "wasm",
    all(
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    )
)))]
fn bench_jit(_criterion: &mut Criterion) {}

criterion_group! {
    name = benches;
    config = Criterion::default()
        .sample_size(20)
        .warm_up_time(Duration::from_millis(300))
        .measurement_time(Duration::from_secs(2));
    targets = bench_jit
}
criterion_main!(benches);
