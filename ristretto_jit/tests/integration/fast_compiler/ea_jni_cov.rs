#![expect(
    clippy::items_after_statements,
    clippy::similar_names,
    reason = "unit tests define local InlineProvider helpers and short bytecode fixture bindings"
)]

use super::TEST_HEAP_ABI as TEST_HEAP;
use ristretto_jit::Result;
use ristretto_jit::fast::{
    FastCompiler, FastFieldKind, FastValueKind, InlineCalleeCallback, InlineCalleeKind,
    InlineProvider, JniDirectEnvLayout, JniPrimitiveKind, ResolvedAllocInfo, ResolvedFieldLayout,
    ResolvedInstanceField, symbols,
};
struct NoInline;
impl InlineProvider for NoInline {
    fn with_inline_callee(
        &self,
        _caller_class_ptr: usize,
        _invoke_kind: u32,
        _cp_index: u16,
        _f: &mut InlineCalleeCallback<'_>,
    ) -> bool {
        false
    }
}

use ristretto_classfile::attributes::{
    Attribute, ExceptionTableEntry, Instruction, MaxLocals, MaxStack,
};
use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, Method, MethodAccessFlags};
use std::sync::Arc;

fn wasm_helper_slots() -> Vec<(&'static str, u32)> {
    vec![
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
    ]
}

extern "C" fn stub_void() {}
extern "C" fn stub_i64() -> i64 {
    0
}
extern "C" fn stub_i32() -> i32 {
    0
}

fn native_stub_symbols() -> Vec<(&'static str, *const u8)> {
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

fn make_method(
    pool: &mut ConstantPool<'static>,
    name: &str,
    descriptor: &str,
    access_flags: MethodAccessFlags,
    code: Vec<Instruction>,
    exception_table: Vec<ExceptionTableEntry>,
) -> Result<Method> {
    let code_idx = pool.add_utf8("Code")?;
    let name_idx = pool.add_utf8(name)?;
    let desc_idx = pool.add_utf8(descriptor)?;
    let max_stack = code.max_stack(pool)?;
    let mut method = Method {
        access_flags,
        name_index: name_idx,
        descriptor_index: desc_idx,
        attributes: Vec::new(),
    };
    let max_locals = code.max_locals(pool, &method)?;
    method.attributes.push(Attribute::Code {
        name_index: code_idx,
        max_stack,
        max_locals,
        code,
        exception_table,
        attributes: Vec::new(),
    });
    Ok(method)
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "covers EA scalar int-field upper-bound/non-negative invariants (GuardedDec, GuardedIncLt, GuardedIncNe, Const) and aliased scalar allocs"
)]
fn ea_invariants_guarded_inc_dec_constants_and_aliased_scalar_allocs() -> Result<()> {
    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("EaCounter")?;
    let f_pos = pool.add_field_ref(this_class, "pos", "I")?;
    let f_c2 = pool.add_field_ref(this_class, "c2", "I")?;
    let m_init = pool.add_method_ref(this_class, "<init>", "()V")?;
    let c_big = pool.add_integer(1000)?;
    let c_big2 = pool.add_integer(2000)?;

    let m_init_def = make_method(
        &mut pool,
        "<init>",
        "()V",
        MethodAccessFlags::PUBLIC,
        vec![Instruction::Return],
        Vec::new(),
    )?;

    // Method 0: scalar-replaced `new EaCounter()` exercising ALL classify_int_putfield patterns:
    //   - Const(0), Iconst_3, Iconst_4, Iconst_5, Sipush(200), Ldc(Int), Ldc_w(Int), bitmask `Iand`
    //   - GuardedDec: `if (c.pos > 0) c.pos = c.pos - 1;` (both Ifle fallthrough & Ifgt taken!)
    //   - GuardedIncLt: `if (c.pos < 10) c.pos = c.pos + 1;` (both If_icmpge fallthrough & If_icmplt taken!)
    //   - GuardedIncNe: `if (c.pos != 10) c.pos = c.pos + 1;` (both If_icmpeq fallthrough & If_icmpne taken!)
    //   - Also an aliased scalar alloc (`if (cond) x = new EaCounter(); else x = new EaCounter();`) -> `scalar_alloc_aliases`!
    let mut insns = vec![
        Instruction::New(this_class),
        Instruction::Dup,
        Instruction::Invokespecial(m_init),
        Instruction::Astore_1,
        // Initialize pos = 0; c2 = 3, 4, 5, sipush 200, ldc, ldc_w
        Instruction::Aload_1,
        Instruction::Iconst_0,
        Instruction::Putfield(f_pos),
        Instruction::Aload_1,
        Instruction::Iconst_3,
        Instruction::Putfield(f_c2),
        Instruction::Aload_1,
        Instruction::Iconst_4,
        Instruction::Putfield(f_c2),
        Instruction::Aload_1,
        Instruction::Iconst_5,
        Instruction::Putfield(f_c2),
        Instruction::Aload_1,
        Instruction::Sipush(200),
        Instruction::Putfield(f_c2),
        Instruction::Aload_1,
        Instruction::Ldc(u8::try_from(c_big)?),
        Instruction::Putfield(f_c2),
        Instruction::Aload_1,
        Instruction::Ldc_w(c_big2),
        Instruction::Putfield(f_c2),
    ];

    // Helper to append a guarded inc/dec snippet with exact relative jump offsets.
    // GuardedDec fallthrough (`Ifle` skips dec)
    {
        // aload_1(1), getfield(3), ifle +11 (3) -> skip; aload_1(1), dup(1), getfield(3), iconst_1(1), isub(1), putfield(3) [10 bytes => 3+10=13]
        insns.extend([
            Instruction::Aload_1,
            Instruction::Getfield(f_pos),
            Instruction::Ifle(13),
            Instruction::Aload_1,
            Instruction::Dup,
            Instruction::Getfield(f_pos),
            Instruction::Iconst_1,
            Instruction::Isub,
            Instruction::Putfield(f_pos),
        ]);
    }
    // GuardedDec taken (`Ifgt` jumps to dec block; else skips over it)
    {
        // aload_1(1), getfield(3), ifgt +6(3), goto +13(3) [dec at +6]: aload_1(1), dup(1), getfield(3), iconst_1(1), isub(1), putfield(3)
        insns.extend([
            Instruction::Aload_1,
            Instruction::Getfield(f_pos),
            Instruction::Ifgt(6),
            Instruction::Goto(13),
            Instruction::Aload_1,
            Instruction::Dup,
            Instruction::Getfield(f_pos),
            Instruction::Iconst_1,
            Instruction::Isub,
            Instruction::Putfield(f_pos),
        ]);
    }
    // GuardedIncLt fallthrough (`If_icmpge` skips inc)
    {
        // aload_1(1), getfield(3), bipush 10(2), if_icmpge +13(3), aload_1(1), dup(1), getfield(3), iconst_1(1), iadd(1), putfield(3)
        insns.extend([
            Instruction::Aload_1,
            Instruction::Getfield(f_pos),
            Instruction::Bipush(10),
            Instruction::If_icmpge(13),
            Instruction::Aload_1,
            Instruction::Dup,
            Instruction::Getfield(f_pos),
            Instruction::Iconst_1,
            Instruction::Iadd,
            Instruction::Putfield(f_pos),
        ]);
    }
    // GuardedIncLt taken (`If_icmplt` jumps to inc block)
    {
        insns.extend([
            Instruction::Aload_1,
            Instruction::Getfield(f_pos),
            Instruction::Bipush(10),
            Instruction::If_icmplt(6),
            Instruction::Goto(13),
            Instruction::Aload_1,
            Instruction::Dup,
            Instruction::Getfield(f_pos),
            Instruction::Iconst_1,
            Instruction::Iadd,
            Instruction::Putfield(f_pos),
        ]);
    }
    // GuardedIncNe fallthrough (`If_icmpeq` skips inc)
    {
        insns.extend([
            Instruction::Aload_1,
            Instruction::Getfield(f_pos),
            Instruction::Bipush(10),
            Instruction::If_icmpeq(13),
            Instruction::Aload_1,
            Instruction::Dup,
            Instruction::Getfield(f_pos),
            Instruction::Iconst_1,
            Instruction::Iadd,
            Instruction::Putfield(f_pos),
        ]);
    }
    // GuardedIncNe taken (`If_icmpne` jumps to inc block)
    {
        insns.extend([
            Instruction::Aload_1,
            Instruction::Getfield(f_pos),
            Instruction::Bipush(10),
            Instruction::If_icmpne(6),
            Instruction::Goto(13),
            Instruction::Aload_1,
            Instruction::Dup,
            Instruction::Getfield(f_pos),
            Instruction::Iconst_1,
            Instruction::Iadd,
            Instruction::Putfield(f_pos),
        ]);
    }
    // Aliased scalar allocs merged into local 2 (`scalar_alloc_aliases` in ir_builder.rs!)
    // ifeq +14(3): new(3), dup(1), invokespecial(3), astore_2(1), goto +11(3) [=11 bytes -> else at +14];
    // else: new(3), dup(1), invokespecial(3), astore_2(1) [=8 bytes]
    insns.extend([
        Instruction::Iload_0,
        Instruction::Ifeq(14),
        Instruction::New(this_class),
        Instruction::Dup,
        Instruction::Invokespecial(m_init),
        Instruction::Astore_2,
        Instruction::Goto(11),
        Instruction::New(this_class),
        Instruction::Dup,
        Instruction::Invokespecial(m_init),
        Instruction::Astore_2,
        Instruction::Aload_2,
        Instruction::Iload_0,
        Instruction::Putfield(f_pos),
        Instruction::Aload_1,
        Instruction::Getfield(f_pos),
        Instruction::Aload_2,
        Instruction::Getfield(f_pos),
        Instruction::Iadd,
        Instruction::Aload_1,
        Instruction::Getfield(f_c2),
        Instruction::Iadd,
        Instruction::Ireturn,
    ]);

    let m_main = make_method(
        &mut pool,
        "counterTest",
        "(I)I",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        insns,
        Vec::new(),
    )?;
    let cf = ClassFile {
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: pool,
        this_class,
        methods: vec![m_main, m_init_def],
        ..Default::default()
    };

    struct CounterInliner<'a> {
        cf: &'a ClassFile<'static>,
        f_pos: u16,
        f_c2: u16,
        m_init: u16,
    }
    impl InlineProvider for CounterInliner<'_> {
        fn is_tier2(&self) -> bool {
            true
        }
        fn resolve_alloc_info(&self, _: usize, _: u16) -> Option<ResolvedAllocInfo> {
            Some(ResolvedAllocInfo {
                type_id: 66,
                alloc_size: 32,
                is_initialized: true,
                is_finalizable: false,
                is_reference_subclass: false,
                fields: vec![
                    ResolvedFieldLayout {
                        byte_offset: 16,
                        kind: FastFieldKind::Int,
                        is_volatile: false,
                    },
                    ResolvedFieldLayout {
                        byte_offset: 20,
                        kind: FastFieldKind::Int,
                        is_volatile: false,
                    },
                ],
                owner: None,
            })
        }
        fn resolve_instance_field(&self, _: usize, cp: u16) -> Option<ResolvedInstanceField> {
            let off = if cp == self.f_pos {
                16
            } else if cp == self.f_c2 {
                20
            } else {
                return None;
            };
            Some(ResolvedInstanceField {
                byte_offset: off,
                field_kind: FastFieldKind::Int,
                is_volatile: false,
                is_final: false,
                trust_final: false,
                in_arena: true,
                declaring_class_ptr: 0x1000,
                owner: None,
            })
        }
        fn with_inline_callee(
            &self,
            _: usize,
            _: u32,
            cp_index: u16,
            f: &mut InlineCalleeCallback<'_>,
        ) -> bool {
            if cp_index != self.m_init {
                return false;
            }
            f(
                self.cf,
                &self.cf.methods[1],
                0x1000,
                0x2001,
                InlineCalleeKind::Direct,
                None,
            );
            true
        }
    }

    let inliner = CounterInliner {
        cf: &cf,
        f_pos,
        f_c2,
        m_init,
    };
    let compiler = FastCompiler::new()?;
    let syms = native_stub_symbols();
    let compiled = compiler.compile_with_inliner(
        &cf,
        &cf.methods[0],
        0x1000,
        0x2000,
        TEST_HEAP,
        &syms,
        &inliner,
    )?;
    assert!(compiled.code_bytes() > 0);
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "covers direct JNI trampolines across all primitive kinds & wide arity, OSR errors & FP locals, Wasm T1 promotion, zero-root shadow frames, and lazy builtin throws"
)]
fn jni_trampolines_osr_wasm_t1_zero_root_shadow_and_lazy_throws() -> Result<()> {
    let compiler = FastCompiler::new()?;
    let syms = native_stub_symbols();
    let layout = JniDirectEnvLayout {
        native_call_depth_offset: 0,
        active_native_class_offset: 8,
        active_native_method_offset: 16,
        has_pending_exception_offset: 24,
        has_local_refs_offset: 28,
    };

    // 1. Direct JNI trampolines for every JniPrimitiveKind return + wide arity (> MAX_REG_ARGS).
    let all_params = [
        JniPrimitiveKind::Boolean,
        JniPrimitiveKind::Byte,
        JniPrimitiveKind::Char,
        JniPrimitiveKind::Short,
        JniPrimitiveKind::Int,
        JniPrimitiveKind::Long,
        JniPrimitiveKind::Float,
        JniPrimitiveKind::Double,
    ];
    for ret in [
        None,
        Some(JniPrimitiveKind::Boolean),
        Some(JniPrimitiveKind::Byte),
        Some(JniPrimitiveKind::Char),
        Some(JniPrimitiveKind::Short),
        Some(JniPrimitiveKind::Int),
        Some(JniPrimitiveKind::Long),
        Some(JniPrimitiveKind::Float),
        Some(JniPrimitiveKind::Double),
    ] {
        let params: &[JniPrimitiveKind] = if ret.is_none() {
            &all_params
        } else {
            &all_params[..2]
        };
        let stub = compiler.compile_jni_direct_trampoline(
            params,
            ret,
            stub_i64 as *const () as usize,
            0x1000,
            0x2000,
            0x3000,
            0x4000,
            layout,
            stub_i64 as *const () as usize,
            stub_void as *const () as usize,
            stub_void as *const () as usize,
            Arc::new(()),
            &syms,
        )?;
        assert!(stub.code_bytes() > 0);
    }

    // 2. ir_builder.rs error paths & OSR with Float/Double locals + zero-root shadow frame (shadow.rs)
    //    + Wasm Tier-1 promotion counters (looping, short non-loop, long >48 non-loop)
    //    + Wasm try/catch lazy throws (NPE, AIOOBE, Arith -> pipeline.rs emit_pending_dispatches!).
    {
        // (a) Abstract method -> can_compile false -> UnsupportedMethod
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("IrBuilderCov")?;
        let name_idx = pool.add_utf8("abs")?;
        let desc_idx = pool.add_utf8("()V")?;
        let abs_m = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::ABSTRACT,
            name_index: name_idx,
            descriptor_index: desc_idx,
            attributes: Vec::new(),
        };
        let sync_m = make_method(
            &mut pool,
            "syncOsr",
            "()V",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::SYNCHRONIZED,
            vec![Instruction::Return],
            Vec::new(),
        )?;
        let fp_osr_m = make_method(
            &mut pool,
            "fpOsr",
            "(FD)D",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            vec![
                Instruction::Fload_0,
                Instruction::F2d,
                Instruction::Dload_1,
                Instruction::Dadd,
                Instruction::Dreturn,
            ],
            Vec::new(),
        )?;
        // Pure primitive method with zero reference locals/stack calling static method & throwing idiv (shadow.capacity == 0!)
        let m_ext = pool.add_method_ref(this_class, "extPrim", "(I)I")?;
        let zero_root_m = make_method(
            &mut pool,
            "zeroRoots",
            "(II)I",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            vec![
                Instruction::Iload_0,
                Instruction::Iload_1,
                Instruction::Idiv,
                Instruction::Invokestatic(m_ext),
                Instruction::Ireturn,
            ],
            Vec::new(),
        )?;
        // Long (>48 insns) non-looping method for Wasm32 Tier-1 promotion threshold
        let mut long_t1_code = vec![Instruction::Iload_0];
        for _ in 0..52 {
            long_t1_code.push(Instruction::Iconst_1);
            long_t1_code.push(Instruction::Iadd);
        }
        long_t1_code.push(Instruction::Ireturn);
        let long_t1_m = make_method(
            &mut pool,
            "longT1",
            "(I)I",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            long_t1_code,
            Vec::new(),
        )?;
        // Looping method for Wasm32 Tier-1 loop promotion threshold
        let loop_t1_m = make_method(
            &mut pool,
            "loopT1",
            "(I)I",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            vec![
                Instruction::Iload_0,
                Instruction::Ifle(9),
                Instruction::Iinc(0, -1),
                Instruction::Goto(-7),
                Instruction::Iload_0,
                Instruction::Ireturn,
            ],
            Vec::new(),
        )?;

        // Wasm32 try/catch calling an inlined callee that can throw NPE, AIOOBE, and Arith ->
        // hits emit_pending_dispatches lazy_npe, lazy_aioobe, lazy_arith in pipeline.rs & emit_ctx.rs!
        let m_throwy = pool.add_method_ref(this_class, "throwy", "([II)I")?;
        let exc_class = pool.add_class("java/lang/Exception")?;
        let throwy_m = make_method(
            &mut pool,
            "throwy",
            "([II)I",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            vec![
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Iaload, // can throw NPE & AIOOBE
                Instruction::Iload_1,
                Instruction::Idiv, // can throw ArithmeticException
                Instruction::Ireturn,
            ],
            Vec::new(),
        )?;
        let try_caller_code = vec![
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Invokestatic(m_throwy),
            Instruction::Ireturn,
            // handler at pc 6
            Instruction::Pop,
            Instruction::Iconst_m1,
            Instruction::Ireturn,
        ];
        let try_caller_m = make_method(
            &mut pool,
            "tryCaller",
            "([II)I",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            try_caller_code,
            vec![ExceptionTableEntry {
                range_pc: 0..6,
                handler_pc: 6,
                catch_type: exc_class,
            }],
        )?;

        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![
                abs_m,        // 0
                sync_m,       // 1
                fp_osr_m,     // 2
                zero_root_m,  // 3
                long_t1_m,    // 4
                loop_t1_m,    // 5
                throwy_m,     // 6
                try_caller_m, // 7
            ],
            ..Default::default()
        };

        // Abstract method rejected
        assert!(
            compiler
                .compile_with_inliner(
                    &cf,
                    &cf.methods[0],
                    0x1000,
                    0x2000,
                    TEST_HEAP,
                    &syms,
                    &NoInline,
                )
                .is_err()
        );
        // OSR on synchronized method rejected
        assert!(
            compiler
                .compile_osr(
                    &cf,
                    &cf.methods[1],
                    0x1000,
                    0x2001,
                    0,
                    &[FastValueKind::Object],
                    TEST_HEAP,
                    &syms,
                    &NoInline,
                )
                .is_err()
        );
        // OSR with invalid osr_bci rejected
        assert!(
            compiler
                .compile_osr(
                    &cf,
                    &cf.methods[2],
                    0x1000,
                    0x2002,
                    999,
                    &[FastValueKind::Float, FastValueKind::Double],
                    TEST_HEAP,
                    &syms,
                    &NoInline,
                )
                .is_err()
        );
        // OSR with Float & Double locals succeeds!
        let osr_ok = compiler.compile_osr(
            &cf,
            &cf.methods[2],
            0x1000,
            0x2002,
            0,
            &[FastValueKind::Float, FastValueKind::Double],
            TEST_HEAP,
            &syms,
            &NoInline,
        )?;
        assert!(osr_ok.code_bytes() > 0);

        // Zero-root shadow frame on native + Wasm32 (also exercises Wasm32 stack_overflow shared block!)
        let zr_nat = compiler.compile_with_inliner(
            &cf,
            &cf.methods[3],
            0x1000,
            0x2003,
            TEST_HEAP,
            &syms,
            &NoInline,
        )?;
        assert!(zr_nat.code_bytes() > 0);
        let zr_wasm = FastCompiler::compile_wasm_bytes_with_inliner(
            &cf,
            &cf.methods[3],
            0x1000,
            0x2003,
            TEST_HEAP,
            &wasm_helper_slots(),
            &NoInline,
            false,
        )?;
        assert_ne!(zr_wasm.wasm_bytes, [] as [u8; 0]);

        // Wasm32 Tier-1 (NoInline has is_tier2() == false!) short, long (>48), and looping methods!
        for idx in [3usize, 4, 5] {
            let w = FastCompiler::compile_wasm_bytes_with_inliner(
                &cf,
                &cf.methods[idx],
                0x1000,
                0x2000 + idx,
                TEST_HEAP,
                &wasm_helper_slots(),
                &NoInline,
                false,
            )?;
            assert_ne!(w.wasm_bytes, [] as [u8; 0]);
        }

        // Wasm32 try/catch with inlined throwing callee -> lazy_npe, lazy_aioobe, lazy_arith!
        struct ThrowyInliner<'a> {
            cf: &'a ClassFile<'static>,
            m_throwy: u16,
        }
        impl InlineProvider for ThrowyInliner<'_> {
            fn is_tier2(&self) -> bool {
                true
            }
            fn with_inline_callee(
                &self,
                _: usize,
                _: u32,
                cp_index: u16,
                f: &mut InlineCalleeCallback<'_>,
            ) -> bool {
                if cp_index != self.m_throwy {
                    return false;
                }
                f(
                    self.cf,
                    &self.cf.methods[6],
                    0x1000,
                    0x2006,
                    InlineCalleeKind::Direct,
                    None,
                );
                true
            }
        }
        let w_lazy = FastCompiler::compile_wasm_bytes_with_inliner(
            &cf,
            &cf.methods[7],
            0x1000,
            0x2007,
            TEST_HEAP,
            &wasm_helper_slots(),
            &ThrowyInliner { cf: &cf, m_throwy },
            false,
        )?;
        assert_ne!(w_lazy.wasm_bytes, [] as [u8; 0]);
    }

    // 3. Wasm32 loop carrying non-empty operand stack (Object, Long, Float, Double, Int) across
    //    backedge (hits dispatch.rs 628-631 & 1115-1131) + synchronized method with dead `this`
    //    (hits emit_ctx.rs 437-448, 504-508) + EA ops (Aload_w, Astore_w, Swap, Multianewarray, Goto_w).
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("WasmLoopStackCov")?;
        let arr2d = pool.add_class("[[I")?;
        let m_ext = pool.add_method_ref(this_class, "ext", "()V")?;

        // Carry (Object, Long, Float, Double, Int) across a loop backedge!
        // pc 0: aload_0(1), lconst_1(1), fconst_1(1), dconst_1(1), iload_1(1)
        // loop hdr at pc 5: dup(1), ifle +8(3) [-> exit at 14], iconst_1(1), isub(1), goto -7(3) [11-7? wait: pc 5+1=6 (ifle), 6+3=9 (iconst_1), 10 (isub), 11 (goto -> 5 => -6)]
        // exit at pc 14: pop(1), pop2(1), pop(1), pop2(1), areturn(1)
        let stack_loop_m = make_method(
            &mut pool,
            "stackLoop",
            "(Ljava/lang/Object;I)Ljava/lang/Object;",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            vec![
                Instruction::Aload_0,  // 0
                Instruction::Lconst_1, // 1
                Instruction::Fconst_1, // 2
                Instruction::Dconst_1, // 3
                Instruction::Iload_1,  // 4
                Instruction::Dup,      // 5 (header)
                Instruction::Iflt(8),  // 6 -> 14
                Instruction::Iconst_1, // 9
                Instruction::Isub,     // 10
                Instruction::Goto(-6), // 11 -> 5
                Instruction::Pop,      // 14
                Instruction::Pop2,     // 15
                Instruction::Pop,      // 16
                Instruction::Pop2,     // 17
                Instruction::Areturn,  // 18
            ],
            Vec::new(),
        )?;

        // Synchronized instance method where slot 0 (`this`) is overwritten/dead across a call + loop!
        let sync_dead_m = make_method(
            &mut pool,
            "syncDeadThis",
            "(I)I",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::SYNCHRONIZED,
            vec![
                Instruction::Aconst_null,         // 0
                Instruction::Astore_0,            // 1 (clobbers `this` in slot 0!)
                Instruction::Invokestatic(m_ext), // 2 (coop call with sync_monitor_obj!)
                Instruction::Iload_1,             // 5 (loop hdr)
                Instruction::Ifle(9),             // 6 -> 15
                Instruction::Iinc(1, -1),         // 9
                Instruction::Goto(-7),            // 12 -> 5
                Instruction::Iload_1,             // 15
                Instruction::Ireturn,             // 16
            ],
            Vec::new(),
        )?;

        // EA ops: Aload_w, Astore_w, Swap, Multianewarray, Goto_w.
        let ea_ops_m = make_method(
            &mut pool,
            "eaOps",
            "(Ljava/lang/Object;)Ljava/lang/Object;",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            vec![
                Instruction::Aload_0,
                Instruction::Astore_w(260),
                Instruction::Aload_w(260),
                Instruction::Aload_0,
                Instruction::Swap,
                Instruction::Pop,
                Instruction::Iconst_2,
                Instruction::Iconst_2,
                Instruction::Multianewarray(arr2d, 2),
                Instruction::Pop,
                Instruction::Goto_w(5), // jump to next insn (Areturn)
                Instruction::Areturn,
            ],
            Vec::new(),
        )?;

        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![stack_loop_m, sync_dead_m, ea_ops_m],
            ..Default::default()
        };
        struct Tier2Only;
        impl InlineProvider for Tier2Only {
            fn is_tier2(&self) -> bool {
                true
            }
            fn with_inline_callee(
                &self,
                _: usize,
                _: u32,
                _: u16,
                _: &mut InlineCalleeCallback<'_>,
            ) -> bool {
                false
            }
        }
        for idx in 0..3 {
            let wasm = FastCompiler::compile_wasm_bytes_with_inliner(
                &cf,
                &cf.methods[idx],
                0x1000,
                0x2000 + idx,
                TEST_HEAP,
                &wasm_helper_slots(),
                &Tier2Only,
                false,
            )?;
            assert_ne!(wasm.wasm_bytes, [] as [u8; 0]);
        }
    }

    Ok(())
}
