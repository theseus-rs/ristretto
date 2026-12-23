use super::{
    ARGS_BUF_ADDR, CTX_ADDR, JIT_STACK_BASE, TEST_HEAP_ABI, TLAB_START, TierInliner, WasmHarness,
    make_single_method_class,
};
use ristretto_classfile::attributes::{
    Attribute, ExceptionTableEntry, Instruction, MaxLocals, MaxStack,
};
use ristretto_classfile::{
    ClassAccessFlags, ClassFile, ConstantPool, Method, MethodAccessFlags, Version,
};
use ristretto_jit::Result;
use ristretto_jit::fast::{
    AbiLayout, DeoptReason, FastCompiler, FastFieldKind, FastJitContext, FastValueKind,
    InlineCalleeCallback, InlineCalleeKind, InlineProvider, ResolvedAllocInfo, ResolvedFieldLayout,
    ResolvedInstanceField, symbols,
};
use std::sync::Arc;
use wasmtime::Ref;

struct EaInliner<'a> {
    callee_cf: &'a ClassFile<'a>,
    call_ref: u16,
    pair_cls: u16,
    fa: u16,
    fb: u16,
}

impl InlineProvider for EaInliner<'_> {
    fn with_inline_callee(
        &self,
        caller_class_ptr: usize,
        _invoke_kind: u32,
        cp_index: u16,
        f: &mut InlineCalleeCallback<'_>,
    ) -> bool {
        if caller_class_ptr == 0x1000 && cp_index == self.call_ref {
            f(
                self.callee_cf,
                &self.callee_cf.methods[0],
                0x3000,
                0x4000,
                InlineCalleeKind::Direct,
                None,
            );
            return true;
        }
        false
    }
    fn is_tier2(&self) -> bool {
        true
    }
    fn resolve_alloc_info(&self, cls: usize, cp_index: u16) -> Option<ResolvedAllocInfo> {
        (cls == 0x3000 && cp_index == self.pair_cls).then(|| ResolvedAllocInfo {
            type_id: 77,
            alloc_size: 24,
            is_initialized: true,
            is_finalizable: false,
            is_reference_subclass: false,
            owner: None,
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
        })
    }
    fn resolve_instance_field(&self, cls: usize, cp_index: u16) -> Option<ResolvedInstanceField> {
        if cls != 0x3000 {
            return None;
        }
        if cp_index == self.fa {
            Some(ResolvedInstanceField {
                byte_offset: 16,
                field_kind: FastFieldKind::Int,
                is_volatile: false,
                is_final: false,
                trust_final: false,
                in_arena: true,
                declaring_class_ptr: 0x3000,
                owner: None,
            })
        } else if cp_index == self.fb {
            Some(ResolvedInstanceField {
                byte_offset: 20,
                field_kind: FastFieldKind::Int,
                is_volatile: false,
                is_final: false,
                trust_final: false,
                in_arena: true,
                declaring_class_ptr: 0x3000,
                owner: None,
            })
        } else {
            None
        }
    }
}

#[test]
fn inlining_and_escape_analysis_scalar_replacement_tier2() -> Result<()> {
    // Callee: static int boxSum(int x, int y) { Pair p = new Pair(); p.a = x; p.b = y; return p.a + p.b; }
    let mut callee_pool = ConstantPool::default();
    let pair_cls = callee_pool.add_class("Pair")?;
    let obj_cls = callee_pool.add_class("java/lang/Object")?;
    let fa = callee_pool.add_field_ref(pair_cls, "a", "I")?;
    let fb = callee_pool.add_field_ref(pair_cls, "b", "I")?;
    let code_idx = callee_pool.add_utf8("Code")?;
    let cname = callee_pool.add_utf8("boxSum")?;
    let cdesc = callee_pool.add_utf8("(II)I")?;
    let ccode = vec![
        Instruction::New(pair_cls),
        Instruction::Astore_2,
        Instruction::Aload_2,
        Instruction::Iload_0,
        Instruction::Putfield(fa),
        Instruction::Aload_2,
        Instruction::Iload_1,
        Instruction::Putfield(fb),
        Instruction::Aload_2,
        Instruction::Getfield(fa),
        Instruction::Aload_2,
        Instruction::Getfield(fb),
        Instruction::Iadd,
        Instruction::Ireturn,
    ];
    let c_max_stack = ccode.max_stack(&callee_pool)?;
    let callee_cf = ClassFile {
        version: Version::Java17 { minor: 0 },
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: callee_pool,
        this_class: pair_cls,
        super_class: obj_cls,
        methods: vec![Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: cname,
            descriptor_index: cdesc,
            attributes: vec![Attribute::Code {
                name_index: code_idx,
                max_stack: c_max_stack,
                max_locals: 3,
                code: ccode,
                exception_table: vec![],
                attributes: vec![],
            }],
        }],
        ..Default::default()
    };

    // Caller invokes boxSum(x, y) * 2
    let mut caller_pool = ConstantPool::default();
    let caller_cls = caller_pool.add_class("Caller")?;
    let obj_cls2 = caller_pool.add_class("java/lang/Object")?;
    let pair_cls2 = caller_pool.add_class("Pair")?;
    let call_ref = caller_pool.add_method_ref(pair_cls2, "boxSum", "(II)I")?;
    let code_idx2 = caller_pool.add_utf8("Code")?;
    let name2 = caller_pool.add_utf8("run")?;
    let desc2 = caller_pool.add_utf8("(II)I")?;
    let caller_code = vec![
        Instruction::Iload_0,
        Instruction::Iload_1,
        Instruction::Invokestatic(call_ref),
        Instruction::Iconst_2,
        Instruction::Imul,
        Instruction::Ireturn,
    ];
    let caller_max_stack = caller_code.max_stack(&caller_pool)?;
    let caller_cf = ClassFile {
        version: Version::Java17 { minor: 0 },
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: caller_pool,
        this_class: caller_cls,
        super_class: obj_cls2,
        methods: vec![Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: name2,
            descriptor_index: desc2,
            attributes: vec![Attribute::Code {
                name_index: code_idx2,
                max_stack: caller_max_stack,
                max_locals: 2,
                code: caller_code,
                exception_table: vec![],
                attributes: vec![],
            }],
        }],
        ..Default::default()
    };

    let mut h = WasmHarness::new();
    let inliner = EaInliner {
        callee_cf: &callee_cf,
        call_ref,
        pair_cls,
        fa,
        fb,
    };
    let f = h.compile_and_install(&caller_cf, 0, &inliner);
    h.reset_ctx();
    let before = h.tlab_cursor();
    assert_eq!(h.call2(&f, 17, 25) as i32, 84);
    // Escape analysis scalar-replaced `new Pair()` completely -> ZERO TLAB allocation!
    assert_eq!(h.tlab_cursor(), before);
    Ok(())
}

#[test]
fn coop_budget_osr_and_sync_intrinsic_trampolines() -> Result<()> {
    let mut h = WasmHarness::new();

    // 1. coop_budget countdown on loop backedge calls safepoint_poll ~10 times in 100 iterations
    // Byte offsets:
    //  0: iconst_0 (1)   1: istore_1 (1)
    //  2: iload_0 (1)    3: ifle +13->16 (3)   [OSR entry BCI = 2!]
    //  6: iload_1 (1)    7: iload_0 (1)        8: iadd (1)      9: istore_1 (1)
    // 10: iinc 0 -1 (3) 13: goto -11->2 (3)
    // 16: iload_1 (1)   17: ireturn (1)
    let loop_code = vec![
        Instruction::Iconst_0,    // 0 (1)
        Instruction::Istore_1,    // 1 (1)
        Instruction::Iload_0,     // 2 (1): header (OSR entry BCI = 2!)
        Instruction::Ifle(13),    // 3 (3) -> 16
        Instruction::Iload_1,     // 6 (1)
        Instruction::Iload_0,     // 7 (1)
        Instruction::Iadd,        // 8 (1)
        Instruction::Istore_1,    // 9 (1)
        Instruction::Iinc(0, -1), // 10 (3)
        Instruction::Goto(-11),   // 13 (3) -> 2
        Instruction::Iload_1,     // 16 (1)
        Instruction::Ireturn,     // 17 (1)
    ];
    let cf_loop =
        make_single_method_class("CoopOsr", "sumDown", "(I)I", loop_code, vec![], |_| Ok(()))?;
    let f_loop = h.compile_and_install(&cf_loop, 0, &TierInliner(true));
    h.reset_ctx();
    h.write_u32(CTX_ADDR + AbiLayout::WASM32.ctx_coop_budget as u32, 10);
    h.store.data_mut().refill_coop_budget = 10;
    assert_eq!(h.call1(&f_loop, 100) as i32, 5050);
    assert_eq!(h.store.data().safepoint_polls, 10);

    // 2. OSR entry at instruction index 2 with pre-populated locals: n = 10, sum = 1000
    let osr_compiled = FastCompiler::compile_wasm_osr_bytes(
        &cf_loop,
        &cf_loop.methods[0],
        0x1000,
        0x2000,
        2,
        &[FastValueKind::Int, FastValueKind::Int],
        TEST_HEAP_ABI,
        &h.helper_slots,
        &TierInliner(true),
        true,
    )?;
    let (_inst, f_osr, _slot) = h.validate_and_instantiate(&osr_compiled.wasm_bytes);
    h.reset_ctx();
    h.write_u64(ARGS_BUF_ADDR, 10);
    h.write_u64(ARGS_BUF_ADDR + 8, 1000);
    let typed_osr = f_osr.typed::<(i32, i32), i64>(&h.store).expect("osr sig");
    let osr_ret = typed_osr
        .call(&mut h.store, (CTX_ADDR as i32, ARGS_BUF_ADDR as i32))
        .expect("call osr");
    assert_eq!(osr_ret as i32, 1055);
    assert_eq!(h.jit_stack_ptr(), JIT_STACK_BASE);

    // 3. Sync intrinsic trampolines: 0-arg, 3-arg (reg packed onto linear jit_stack!), and 6-arg (wide ptr)
    let owner: Arc<dyn std::any::Any + Send + Sync> = Arc::new(0u8);
    let tramp0 = FastCompiler::compile_wasm_sync_intrinsic_trampoline_bytes(
        vec![],
        FastValueKind::Long,
        0x100,
        Arc::clone(&owner),
        &h.helper_slots,
        true,
    )?;
    let (_i0, f_t0, _) = h.validate_and_instantiate(&tramp0.wasm_bytes);
    h.reset_ctx();
    assert_eq!(h.call0(&f_t0), 0);
    assert_eq!(h.store.data().intrinsic_calls, 1);
    assert_eq!(h.store.data().last_intrinsic_desc, 0x100);

    let tramp3 = FastCompiler::compile_wasm_sync_intrinsic_trampoline_bytes(
        vec![FastValueKind::Int, FastValueKind::Int, FastValueKind::Int],
        FastValueKind::Long,
        0x203, // low byte = 3 args
        Arc::clone(&owner),
        &h.helper_slots,
        true,
    )?;
    let (_i3, f_t3, _) = h.validate_and_instantiate(&tramp3.wasm_bytes);
    h.reset_ctx();
    assert_eq!(h.call3(&f_t3, 10, 20, 30), 60);
    assert_eq!(h.store.data().last_intrinsic_args, vec![10, 20, 30]);
    assert_eq!(h.jit_stack_ptr(), JIT_STACK_BASE);

    let tramp7 = FastCompiler::compile_wasm_sync_intrinsic_trampoline_bytes(
        vec![FastValueKind::Int; 7],
        FastValueKind::Long,
        0x307, // low byte = 7 args (> MAX_REG_ARGS=6 -> wide ABI)
        Arc::clone(&owner),
        &h.helper_slots,
        true,
    )?;
    let (_i7, f_t7, _) = h.validate_and_instantiate(&tramp7.wasm_bytes);
    h.reset_ctx();
    for i in 0..7u32 {
        h.write_u64(ARGS_BUF_ADDR + i * 8, u64::from(i + 1) * 10);
    }
    let typed_t7 = f_t7.typed::<(i32, i32), i64>(&h.store).expect("wide sig");
    assert_eq!(
        typed_t7
            .call(&mut h.store, (CTX_ADDR as i32, ARGS_BUF_ADDR as i32))
            .expect("call wide"),
        280
    );
    assert_eq!(h.jit_stack_ptr(), JIT_STACK_BASE);

    // 4. `try_table` restores `ctx.jit_stack_ptr` when a callee throws `env.__ristretto_exc_tag`!
    {
        use wasm_encoder::{
            CodeSection, EntityType, ExportKind, ExportSection, Function as WasmFn,
            FunctionSection, ImportSection, Instruction as WI, Module as WasmMod, TagKind,
            TagType as WTagType, TypeSection, ValType as WV,
        };
        let mut m = WasmMod::new();
        let mut ts = TypeSection::new();
        ts.ty().function([WV::I64], []); // type 0: tag sig
        ts.ty().function([WV::I32, WV::I32, WV::I32], [WV::I64]); // type 1: CALL_SYNC_INTRINSIC sig
        m.section(&ts);
        let mut imps = ImportSection::new();
        imps.import(
            "env",
            "__ristretto_exc_tag",
            EntityType::Tag(WTagType {
                kind: TagKind::Exception,
                func_type_idx: 0,
            }),
        );
        m.section(&imps);
        let mut fns = FunctionSection::new();
        fns.function(1);
        m.section(&fns);
        let mut exps = ExportSection::new();
        exps.export("f", ExportKind::Func, 0);
        m.section(&exps);
        let mut body = WasmFn::new([]);
        body.instruction(&WI::I64Const(0xDEAD_BEEFi64));
        body.instruction(&WI::Throw(0));
        body.instruction(&WI::End);
        let mut cs = CodeSection::new();
        cs.function(&body);
        m.section(&cs);
        let thrower_bytes = m.finish();
        let (_ti, thrower_fn, _) = h.validate_and_instantiate(&thrower_bytes);

        // Overwrite CALL_SYNC_INTRINSIC slot with our throwing Wasm function!
        let call_sync_slot = h
            .helper_slots
            .iter()
            .find(|&&(n, _)| n == symbols::CALL_SYNC_INTRINSIC)
            .expect("call_sync_intrinsic slot")
            .1;
        h.table
            .set(
                &mut h.store,
                u64::from(call_sync_slot),
                Ref::Func(Some(thrower_fn)),
            )
            .expect("overwrite slot");

        h.reset_ctx();
        let typed_t3 = f_t3
            .typed::<(i32, i64, i64, i64), i64>(&h.store)
            .expect("sig3");
        let err = typed_t3.call(&mut h.store, (CTX_ADDR as i32, 1, 2, 3));
        assert!(err.is_err(), "thrown tag must unwind out of trampoline");
        assert_eq!(
            h.jit_stack_ptr(),
            JIT_STACK_BASE,
            "try_table unwind handler must restore ctx.jit_stack_ptr to exact pre-call value"
        );
    }
    Ok(())
}

#[test]
fn coop_yield_preserves_dead_synchronized_receiver_monitor() -> Result<()> {
    let mut h = WasmHarness::new();
    for tier2 in [false, true] {
        // Instance `ACC_SYNCHRONIZED` method `int spin(int n)` where local slot 0 (`this`) is
        // never read in the bytecode body, so liveness marks slot 0 dead at the loop backedge.
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("SyncDeadThis")?;
        let obj_class = pool.add_class("java/lang/Object")?;
        let code_idx = pool.add_utf8("Code")?;
        let name_idx = pool.add_utf8("spin")?;
        let desc_idx = pool.add_utf8("(I)I")?;
        let code = vec![
            Instruction::Iload_1,     // 0 (1)
            Instruction::Ifle(9),     // 1 (3) -> 10
            Instruction::Iinc(1, -1), // 4 (3)
            Instruction::Goto(-7),    // 7 (3) -> 0
            Instruction::Bipush(42),  // 10 (2)
            Instruction::Ireturn,     // 12 (1)
        ];
        let max_stack = code.max_stack(&pool)?;
        let mut method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::SYNCHRONIZED,
            name_index: name_idx,
            descriptor_index: desc_idx,
            attributes: Vec::new(),
        };
        let max_locals = code.max_locals(&pool, &method)?;
        method.attributes.push(Attribute::Code {
            name_index: code_idx,
            max_stack,
            max_locals,
            code,
            exception_table: Vec::new(),
            attributes: Vec::new(),
        });
        let cf = ClassFile {
            version: Version::Java17 { minor: 0 },
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            super_class: obj_class,
            methods: vec![method],
            ..Default::default()
        };
        let compiled = FastCompiler::compile_wasm_bytes_with_inliner(
            &cf,
            &cf.methods[0],
            0x3000,
            0x3001,
            TEST_HEAP_ABI,
            &h.helper_slots,
            &TierInliner(tier2),
            false,
        )?;
        h.store.data_mut().last_ic_table = Some(compiled.ic_table.clone());
        let (_inst, f_sync, _slot) = h.validate_and_instantiate(&compiled.wasm_bytes);

        let recv_addr = TLAB_START + 0x400;

        // 1. Normal execution acquires and releases the thin lock inline with zero slow calls.
        h.reset_ctx();
        h.write_u64(recv_addr, 0);
        h.write_u32(recv_addr + TEST_HEAP_ABI.type_id_offset, 77);
        assert_eq!(h.call2(&f_sync, i64::from(recv_addr), 5) as i32, 42);
        assert_eq!(h.pending_exception(), 0);
        assert_eq!(
            h.read_u64(recv_addr),
            0,
            "thin lock must be released on return"
        );
        assert_eq!(
            h.read_u64(CTX_ADDR + AbiLayout::WASM32.ctx_thin_lock_obj as u32),
            0
        );
        assert_eq!(h.store.data().monitorenter_slow, 0);
        assert_eq!(h.store.data().monitorexit_slow, 0);

        // 2. Cooperative yield at backedge safepoint keeps the monitor locked for interpreter
        // resume AND preserves `this` (recv_addr) in the captured deopt locals despite dead slot 0.
        h.reset_ctx();
        h.write_u64(recv_addr, 0);
        h.write_u32(recv_addr + TEST_HEAP_ABI.type_id_offset, 77);
        h.write_u32(CTX_ADDR + AbiLayout::WASM32.ctx_coop_budget as u32, 3);
        h.store.data_mut().refill_coop_budget = 3;
        h.store.data_mut().trigger_coop_yield_after_polls = Some(2);
        let _ = h.call2(&f_sync, i64::from(recv_addr), 100);
        assert_eq!(h.pending_exception(), FastJitContext::COOP_YIELD_SENTINEL);
        assert_ne!(
            h.read_u64(recv_addr) & 0x1000,
            0,
            "CoopYield must exit via epilogue_no_unlock_block while monitor stays locked"
        );
        assert_eq!(
            h.store.data().deopt_calls.len(),
            1,
            "CoopYield must capture continuation frame via deopt_trap"
        );
        let (site_id, captured_vals) = &h.store.data().deopt_calls[0];
        let site = compiled
            .ic_table
            .deopt_site(*site_id as usize)
            .expect("deopt site metadata");
        assert_eq!(site.reason, DeoptReason::CoopYield);
        assert_eq!(site.frames.len(), 1);
        let frame = &site.frames[0];
        let mut preserved_monitor = None;
        for (i, &(slot, kind)) in frame.locals.iter().enumerate() {
            if (slot == 0 || slot == u16::MAX) && kind == FastValueKind::Object {
                preserved_monitor = Some(captured_vals[i]);
            }
        }
        assert_eq!(
            preserved_monitor,
            Some(u64::from(recv_addr)),
            "dead slot-0 ACC_SYNCHRONIZED receiver must be preserved on CoopYield (tier2={tier2})"
        );
    }
    Ok(())
}

struct SyncCalleeInliner<'a> {
    callee_cf: &'a ClassFile<'a>,
    work_ref: u16,
}

impl InlineProvider for SyncCalleeInliner<'_> {
    fn is_tier2(&self) -> bool {
        true
    }
    fn with_inline_callee(
        &self,
        caller_class_ptr: usize,
        _invoke_kind: u32,
        cp_index: u16,
        f: &mut InlineCalleeCallback<'_>,
    ) -> bool {
        if caller_class_ptr == 0x5000 && cp_index == self.work_ref {
            f(
                self.callee_cf,
                &self.callee_cf.methods[0],
                0x6000,
                0x6001,
                InlineCalleeKind::Direct,
                None,
            );
            true
        } else {
            false
        }
    }
}

#[test]
fn inlined_synchronized_callee_contended_enter_coop_yield_captures_chain_and_skips_unlock()
-> Result<()> {
    // Regression test: a caller unconditionally inlines an `ACC_SYNCHRONIZED` callee. When the
    // callee's entry `monitorenter` contends and triggers `COOP_YIELD_SENTINEL`, the compiled code
    // must capture BOTH `[caller(call_bci), callee(bci=0)]` with `DeoptReason::CoopYield` AND exit
    // via `epilogue_no_unlock_block` without prematurely invoking `monitorexit`.
    let mut callee_pool = ConstantPool::default();
    let callee_this = callee_pool.add_class("InnerLock")?;
    let callee_obj = callee_pool.add_class("java/lang/Object")?;
    let callee_code_idx = callee_pool.add_utf8("Code")?;
    let callee_name = callee_pool.add_utf8("work")?;
    let callee_desc = callee_pool.add_utf8("(I)I")?;
    let callee_code = vec![
        Instruction::Iload_1,
        Instruction::Bipush(7),
        Instruction::Iadd,
        Instruction::Ireturn,
    ];
    let callee_max_stack = callee_code.max_stack(&callee_pool)?;
    let mut callee_method = Method {
        access_flags: MethodAccessFlags::PUBLIC
            | MethodAccessFlags::FINAL
            | MethodAccessFlags::SYNCHRONIZED,
        name_index: callee_name,
        descriptor_index: callee_desc,
        attributes: Vec::new(),
    };
    let callee_max_locals = callee_code.max_locals(&callee_pool, &callee_method)?;
    callee_method.attributes.push(Attribute::Code {
        name_index: callee_code_idx,
        max_stack: callee_max_stack,
        max_locals: callee_max_locals,
        code: callee_code,
        exception_table: Vec::new(),
        attributes: Vec::new(),
    });
    let callee_cf = ClassFile {
        version: Version::Java17 { minor: 0 },
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: callee_pool,
        this_class: callee_this,
        super_class: callee_obj,
        methods: vec![callee_method],
        ..Default::default()
    };

    let mut caller_pool = ConstantPool::default();
    let caller_this = caller_pool.add_class("OuterLock")?;
    let caller_obj = caller_pool.add_class("java/lang/Object")?;
    let inner_cls_ref = caller_pool.add_class("InnerLock")?;
    let work_ref = caller_pool.add_method_ref(inner_cls_ref, "work", "(I)I")?;
    let caller_code_idx = caller_pool.add_utf8("Code")?;
    let caller_name = caller_pool.add_utf8("outer")?;
    let caller_desc = caller_pool.add_utf8("(LInnerLock;I)I")?;
    // Byte offsets:
    //  0: aload_1 (1)
    //  1: iload_2 (1)
    //  2: invokevirtual work (3)
    //  5: ireturn (1)
    let caller_code = vec![
        Instruction::Aload_1,
        Instruction::Iload_2,
        Instruction::Invokevirtual(work_ref),
        Instruction::Ireturn,
    ];
    let caller_max_stack = caller_code.max_stack(&caller_pool)?;
    let mut caller_method = Method {
        access_flags: MethodAccessFlags::PUBLIC,
        name_index: caller_name,
        descriptor_index: caller_desc,
        attributes: Vec::new(),
    };
    let caller_max_locals = caller_code.max_locals(&caller_pool, &caller_method)?;
    caller_method.attributes.push(Attribute::Code {
        name_index: caller_code_idx,
        max_stack: caller_max_stack,
        max_locals: caller_max_locals,
        code: caller_code,
        exception_table: Vec::new(),
        attributes: Vec::new(),
    });
    let caller_cf = ClassFile {
        version: Version::Java17 { minor: 0 },
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: caller_pool,
        this_class: caller_this,
        super_class: caller_obj,
        methods: vec![caller_method],
        ..Default::default()
    };

    let mut h = WasmHarness::new();
    let inliner = SyncCalleeInliner {
        callee_cf: &callee_cf,
        work_ref,
    };
    let compiled = FastCompiler::compile_wasm_bytes_with_inliner(
        &caller_cf,
        &caller_cf.methods[0],
        0x5000,
        0x5001,
        TEST_HEAP_ABI,
        &h.helper_slots,
        &inliner,
        false,
    )?;
    h.store.data_mut().last_ic_table = Some(compiled.ic_table.clone());
    let (_inst, f_outer, _slot) = h.validate_and_instantiate(&compiled.wasm_bytes);

    let outer_obj = TLAB_START + 0x500;
    let inner_obj = TLAB_START + 0x540;

    // Force `outer_obj` to acquire its thin lock cleanly, while `inner_obj` is inflated/contended
    // (bit 0 set in mark word) so the inlined callee's entry `monitorenter` calls `MONITORENTER`
    // and triggers `COOP_YIELD_SENTINEL`.
    h.reset_ctx();
    h.write_u64(outer_obj, 0);
    h.write_u32(outer_obj + TEST_HEAP_ABI.type_id_offset, 88);
    h.write_u64(inner_obj, 0x3000); // inflated lock bits (`LOCK_MASK`) force slow-path monitorenter
    h.write_u32(inner_obj + TEST_HEAP_ABI.type_id_offset, 89);
    h.store.data_mut().monitorenter_triggers_coop_yield = true;

    let _ = h.call3(&f_outer, i64::from(outer_obj), i64::from(inner_obj), 35);

    assert_eq!(h.pending_exception(), FastJitContext::COOP_YIELD_SENTINEL);
    assert_eq!(h.store.data().monitorenter_slow, 1);
    assert_eq!(
        h.store.data().monitorexit_slow,
        0,
        "CoopYield on contended inlined monitorenter must not call monitorexit"
    );
    assert_eq!(
        h.store.data().deopt_calls.len(),
        1,
        "contended inlined monitorenter CoopYield must capture full frame chain"
    );
    let (site_id, _vals) = &h.store.data().deopt_calls[0];
    let site = compiled
        .ic_table
        .deopt_site(*site_id as usize)
        .expect("deopt site metadata");
    assert_eq!(site.reason, DeoptReason::CoopYield);
    assert_eq!(
        site.frames.len(),
        2,
        "deopt chain must include both outer caller and inlined synchronized callee"
    );
    assert_eq!(site.frames[0].method_ptr, 0x5001);
    assert_eq!(site.frames[0].bci, 2);
    assert_eq!(site.frames[1].method_ptr, 0x6001);
    assert_eq!(site.frames[1].bci, 0);
    Ok(())
}

#[test]
fn osr_entry_skips_unreachable_pre_loop_prologue_and_handles_try_finally() -> Result<()> {
    // Regression test: OSR entry into a loop whose pre-loop prologue (`bci = 0..osr_bci`) reads a
    // mutable local variable and whose loop body sits inside a `try/finally` exception table must
    // compile without referencing unreachable pre-OSR SSA values (`Value::reserved_value()`),
    // validate as Wasm, execute accurately from `osr_bci`, and capture `CoopYield` cleanly.
    //
    // Byte offsets:
    //  0: iload_0 (1)       // reads mutable local 0 in unreachable pre-OSR prologue!
    //  1: iconst_1 (1)
    //  2: iadd (1)
    //  3: istore_0 (1)
    //  4: iconst_0 (1)
    //  5: istore_1 (1)
    //  6: iload_0 (1)       // <--- OSR entry BCI = 6 (empty stack!)
    //  7: ifle +13->20 (3)
    // 10: iload_1 (1)
    // 11: iload_0 (1)
    // 12: iadd (1)
    // 13: istore_1 (1)
    // 14: iinc 0 -1 (3)
    // 17: goto -11->6 (3)
    // 20: iload_1 (1)
    // 21: ireturn (1)
    // 22: astore_2 (1)      // catch-any handler for [6..20)
    // 23: aload_2 (1)
    // 24: athrow (1)
    let code = vec![
        Instruction::Iload_0,     // 0 (1)
        Instruction::Iconst_1,    // 1 (1)
        Instruction::Iadd,        // 2 (1)
        Instruction::Istore_0,    // 3 (1)
        Instruction::Iconst_0,    // 4 (1)
        Instruction::Istore_1,    // 5 (1)
        Instruction::Iload_0,     // 6 (1): OSR loop header
        Instruction::Ifle(13),    // 7 (3) -> 20
        Instruction::Iload_1,     // 10 (1)
        Instruction::Iload_0,     // 11 (1)
        Instruction::Iadd,        // 12 (1)
        Instruction::Istore_1,    // 13 (1)
        Instruction::Iinc(0, -1), // 14 (3)
        Instruction::Goto(-11),   // 17 (3) -> 6
        Instruction::Iload_1,     // 20 (1)
        Instruction::Ireturn,     // 21 (1)
        Instruction::Astore_2,    // 22 (1)
        Instruction::Aload_2,     // 23 (1)
        Instruction::Athrow,      // 24 (1)
    ];
    let exc_table = vec![ExceptionTableEntry {
        range_pc: 6..20,
        handler_pc: 22,
        catch_type: 0,
    }];
    let cf = make_single_method_class("OsrTryFinally", "sum", "(I)I", code, exc_table, |_| Ok(()))?;

    let mut h = WasmHarness::new();
    let local_kinds = [FastValueKind::Int, FastValueKind::Int, FastValueKind::Void];
    let compiled = FastCompiler::compile_wasm_osr_bytes(
        &cf,
        &cf.methods[0],
        0x7000,
        0x7001,
        6,
        &local_kinds,
        TEST_HEAP_ABI,
        &h.helper_slots,
        &TierInliner(true),
        false,
    )?;
    h.store.data_mut().last_ic_table = Some(compiled.ic_table.clone());
    let (_inst, f_osr, _slot) = h.validate_and_instantiate(&compiled.wasm_bytes);

    // 1. Enter mid-loop at BCI 6 with local0 = 10, local1 = 500 -> 500 + (10+9+...+1) = 555.
    h.reset_ctx();
    let locals_addr = ARGS_BUF_ADDR + 0x200;
    h.write_u64(locals_addr, 10);
    h.write_u64(locals_addr + 8, 500);
    h.write_u64(locals_addr + 16, 0);
    let typed = f_osr.typed::<(i32, i32), i64>(&h.store).unwrap();
    let res = typed
        .call(&mut h.store, (CTX_ADDR as i32, locals_addr as i32))
        .unwrap();
    assert_eq!(res as i32, 555);
    assert_eq!(h.pending_exception(), 0);

    // 2. Cooperative yield inside OSR loop captures live locals at BCI 6 without entering catch-any.
    h.reset_ctx();
    h.write_u64(locals_addr, 50);
    h.write_u64(locals_addr + 8, 1000);
    h.write_u64(locals_addr + 16, 0);
    h.write_u32(CTX_ADDR + AbiLayout::WASM32.ctx_coop_budget as u32, 4);
    h.store.data_mut().refill_coop_budget = 4;
    h.store.data_mut().trigger_coop_yield_after_polls = Some(2);
    let _ = typed
        .call(&mut h.store, (CTX_ADDR as i32, locals_addr as i32))
        .unwrap();
    assert_eq!(h.pending_exception(), FastJitContext::COOP_YIELD_SENTINEL);
    assert_eq!(h.store.data().deopt_calls.len(), 1);
    let (site_id, _vals) = &h.store.data().deopt_calls[0];
    let site = compiled
        .ic_table
        .deopt_site(*site_id as usize)
        .expect("OSR CoopYield deopt site");
    assert_eq!(site.reason, DeoptReason::CoopYield);
    assert_eq!(site.frames[0].bci, 6);
    Ok(())
}

/// Regression test for `java/math/BigInteger.stripLeadingZeroInts` SSA dominance across
/// versioned counted loops: `arraylength` loaded inside the checked loop copy must not be
/// cached into post-loop dominator facts (since the fast loop copy also exits into the same
/// post-loop merge block).
#[test]
fn versioned_loop_post_exit_arraylength_preserves_ssa_dominance() -> Result<()> {
    let mut h = WasmHarness::new();
    let arr_addr: u32 = 0x1_0000;
    h.write_u32(arr_addr + TEST_HEAP_ABI.aux_offset, 4);
    let data = arr_addr + TEST_HEAP_ABI.header_size;
    h.write_u32(data, 0);
    h.write_u32(data + 4, 0);
    h.write_u32(data + 8, 7);
    h.write_u32(data + 12, 9);

    let code = vec![
        Instruction::Iconst_0,      // 0 (1)
        Instruction::Istore_2,      // 1 (1)
        Instruction::Iload_2,       // 2 (1)  <- versioned loop header
        Instruction::Aload_0,       // 3 (1)
        Instruction::Arraylength,   // 4 (1)  <- loads array length inside checked loop
        Instruction::If_icmpge(15), // 5 (3)  -> 20
        Instruction::Aload_0,       // 8 (1)
        Instruction::Iload_2,       // 9 (1)
        Instruction::Iaload,        // 10 (1)
        Instruction::Ifne(9),       // 11 (3) -> 20
        Instruction::Iinc(2, 1),    // 14 (3)
        Instruction::Goto(-15),     // 17 (3) -> 2
        Instruction::Iload_1,       // 20 (1) <- post-loop merge block
        Instruction::Ifeq(5),       // 21 (3) -> 26
        Instruction::Iload_2,       // 24 (1)
        Instruction::Ireturn,       // 25 (1)
        Instruction::Aload_0,       // 26 (1)
        Instruction::Arraylength,   // 27 (1) <- must not reuse checked-loop SSA value!
        Instruction::Iload_2,       // 28 (1)
        Instruction::Isub,          // 29 (1)
        Instruction::Ireturn,       // 30 (1)
    ];
    let cf =
        make_single_method_class("StripLeadingZeros", "strip", "([II)I", code, vec![], |_| {
            Ok(())
        })?;
    for tier2 in [false, true] {
        let f = h.compile_and_install(&cf, 0, &TierInliner(tier2));
        h.reset_ctx();
        // flag == 1 -> returns index of first non-zero element (2)
        assert_eq!(h.call2(&f, i64::from(arr_addr), 1) as i32, 2);
        // flag == 0 -> returns length - index (4 - 2 = 2)
        assert_eq!(h.call2(&f, i64::from(arr_addr), 0) as i32, 2);
        assert_eq!(h.pending_exception(), 0);
    }
    Ok(())
}

/// Regression test for unreachable dead bytecode padding (e.g. Scala 3's `nop; nop; athrow`)
/// immediately following a `goto` before the next block leader: `BytecodeCfg` must stop each
/// block at its first control-flow terminator so outgoing edges are never erased and live
/// targets are not misclassified into `dead_after_cut_pcs`.
#[test]
fn dead_padding_after_goto_preserves_live_successor_edge() -> Result<()> {
    let mut h = WasmHarness::new();
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("DeadAfterGoto")?;
    let name_idx = cp.add_utf8("check")?;
    let desc_idx = cp.add_utf8("(I)I")?;
    let code_name = cp.add_utf8("Code")?;
    let exc_class = cp.add_class("java/lang/RuntimeException")?;
    let code = vec![
        Instruction::Iload_0,  // 0 (1)
        Instruction::Ifne(16), // 1 (3) -> 17
        Instruction::Iload_0,  // 4 (1)
        Instruction::Ifeq(7),  // 5 (3) -> 12
        // Cold heavy throw tail (triggers `cold_throw_cut_pcs` on wasm32):
        Instruction::New(exc_class), // 8 (3)
        Instruction::Athrow,         // 11 (1)
        Instruction::Iconst_0,       // 12 (1)
        Instruction::Goto(11),       // 13 (3) -> 24
        Instruction::Athrow,         // 16 (1) <- unreachable dead padding after `goto 24`!
        Instruction::Iconst_1,       // 17 (1) <- live target of `ifne 17`
        Instruction::Goto(6),        // 18 (3) -> 24
        Instruction::Nop,            // 21 (1) <- unreachable dead padding after `goto 24`!
        Instruction::Nop,            // 22 (1)
        Instruction::Athrow,         // 23 (1)
        Instruction::Ireturn,        // 24 (1) <- live return block reached from 13 and 18
    ];
    let method = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: name_idx,
        descriptor_index: desc_idx,
        attributes: vec![Attribute::Code {
            name_index: code_name,
            max_stack: 4,
            max_locals: 2,
            code,
            exception_table: vec![],
            attributes: vec![],
        }],
    };
    let cf = ClassFile {
        version: Version::Java21 { minor: 0 },
        constant_pool: cp,
        this_class,
        methods: vec![method],
        ..Default::default()
    };
    for tier2 in [false, true] {
        let f = h.compile_and_install(&cf, 0, &TierInliner(tier2));
        h.reset_ctx();
        assert_eq!(h.call1(&f, 0) as i32, 0);
        assert_eq!(h.call1(&f, 1) as i32, 1);
        assert_eq!(h.pending_exception(), 0);
    }
    Ok(())
}

/// Regression test for `thread_constant_branches` on loop back-edges: when a loop body jumps
/// back to the header passing a constant for a header parameter that feeds a branch while
/// another value defined in the header escapes into the loop body, back-edge threading must
/// not violate SSA dominance.
#[test]
fn thread_constant_branches_skips_loop_backedge_dominance() -> Result<()> {
    let mut h = WasmHarness::new();
    let cf = make_single_method_class(
        "BackedgeThread",
        "run",
        "(II)I",
        vec![
            Instruction::Iconst_0,    // 0 (1)
            Instruction::Istore_2,    // 1 (1)
            Instruction::Iload_1,     // 2 (1) <- loop header
            Instruction::Ifeq(15),    // 3 (3) -> 18
            Instruction::Iload_2,     // 6 (1)
            Instruction::Iload_0,     // 7 (1)
            Instruction::Iadd,        // 8 (1)
            Instruction::Istore_2,    // 9 (1)
            Instruction::Iconst_0,    // 10 (1)
            Instruction::Istore_1,    // 11 (1)
            Instruction::Iinc(0, -1), // 12 (3)
            Instruction::Goto(-13),   // 15 (3) -> 2 (back-edge!)
            Instruction::Iload_2,     // 18 (1)
            Instruction::Ireturn,     // 19 (1)
        ],
        vec![],
        |_| Ok(()),
    )?;
    for tier2 in [false, true] {
        let f = h.compile_and_install(&cf, 0, &TierInliner(tier2));
        h.reset_ctx();
        assert_eq!(h.call2(&f, 42, 0) as i32, 0);
        assert_eq!(h.call2(&f, 42, 1) as i32, 42);
        assert_eq!(h.pending_exception(), 0);
    }
    Ok(())
}
