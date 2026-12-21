use super::{FakeHeader, TEST_HEAP_ABI, stub_symbols, test_jit_context};
use ristretto_classfile::attributes::{Attribute, Instruction, MaxLocals, MaxStack};
use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, Method, MethodAccessFlags};
use ristretto_jit::Result;
use ristretto_jit::fast::{
    CallIc, FastCompiler, FastJitContext, FastValueKind, FlatHeapAbi, InlineCalleeCallback,
    InlineProvider, ResolvedInstanceField, symbols,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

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
            trust_final: false,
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

    let mut val_a = FakeHeader {
        mark_word: 0,
        type_id: 1,
        aux: 0,
    };
    let mut val_b = FakeHeader {
        mark_word: 0,
        type_id: 2,
        aux: 0,
    };
    let first_val_addr = std::ptr::from_mut(&mut val_a) as usize as u64;
    let second_val_addr = std::ptr::from_mut(&mut val_b) as usize as u64;

    SATB_COUNT.store(0, Ordering::SeqCst);
    SATB_LAST_OLD.store(0, Ordering::SeqCst);
    // SAFETY: `ctx` and `obj_buf` are valid for the compiled static `(Object, Object) -> Object` method.
    let ret1 = unsafe { init_fn.call_raw(&raw mut ctx, &[first_val_addr, second_val_addr]) };
    assert_eq!(ret1 as usize, obj_addr);
    assert_eq!(obj_buf.0[2], first_val_addr);
    assert_eq!(obj_buf.0[3], second_val_addr);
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
    let ret2 = unsafe { overwrite_fn.call_raw(&raw mut ctx, &[first_val_addr, second_val_addr]) };
    assert_eq!(ret2 as usize, obj_addr);
    assert_eq!(obj_buf.0[2], second_val_addr);
    assert_eq!(
        SATB_COUNT.load(Ordering::SeqCst),
        1,
        "second write to fresh field must run SATB"
    );
    assert_eq!(
        SATB_LAST_OLD.load(Ordering::SeqCst),
        first_val_addr as usize
    );
    assert_eq!(
        cards[0], 1,
        "fresh object still skips card mark on second write"
    );
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end barrier test covers Full-GC null/non-null and Young-GC inline OLD_BIT filtering"
)]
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

    let old_young = FakeHeader {
        mark_word: 0,
        type_id: 1,
        aux: 0,
    };
    let old_tenured = FakeHeader {
        mark_word: ristretto_jit::fast::header_bits::OLD_BIT,
        type_id: 2,
        aux: 0,
    };
    let new_val_hdr = FakeHeader {
        mark_word: 0,
        type_id: 3,
        aux: 0,
    };
    let old_young_addr = std::ptr::from_ref(&old_young) as usize as u64;
    let old_tenured_addr = std::ptr::from_ref(&old_tenured) as usize as u64;
    let new_val_addr = std::ptr::from_ref(&new_val_hdr) as usize as u64;

    // Known null store on old object during Full GC (`satb_active = 1`): SATB fires, card stays CLEAN.
    obj_buf.0[2] = old_young_addr;
    SATB_COUNT.store(0, Ordering::SeqCst);
    SATB_LAST_OLD.store(0, Ordering::SeqCst);
    // SAFETY: `obj_addr` points to 512-byte aligned buffer matching offset +16.
    unsafe {
        let _ = null_fn.call_raw(&raw mut ctx, &[obj_addr as u64]);
    }
    assert_eq!(obj_buf.0[2], 0);
    assert_eq!(SATB_COUNT.load(Ordering::SeqCst), 1);
    assert_eq!(
        SATB_LAST_OLD.load(Ordering::SeqCst),
        old_young_addr as usize
    );
    assert_eq!(cards[0], 1, "known-null store must skip card mark");

    // Non-null store on old object during Full GC: SATB fires and card becomes DIRTY (`0`).
    obj_buf.0[2] = old_tenured_addr;
    SATB_COUNT.store(0, Ordering::SeqCst);
    SATB_LAST_OLD.store(0, Ordering::SeqCst);
    // SAFETY: `obj_addr` points to 512-byte aligned buffer matching offset +16.
    unsafe {
        let _ = store_fn.call_raw(&raw mut ctx, &[obj_addr as u64, new_val_addr]);
    }
    assert_eq!(obj_buf.0[2], new_val_addr);
    assert_eq!(SATB_COUNT.load(Ordering::SeqCst), 1);
    assert_eq!(
        SATB_LAST_OLD.load(Ordering::SeqCst),
        old_tenured_addr as usize
    );
    assert_eq!(cards[0], 0, "non-fresh reference store must dirty card");

    // During Young GC (`satb_active = 2`), inline barrier filters old-gen `old_val` without FFI,
    // while still calling SATB for young `old_val`.
    let young_satb = 2u8;
    ctx.satb_active = std::ptr::from_ref(&young_satb);
    cards = [1u8; 4];
    obj_buf.0[2] = old_tenured_addr;
    SATB_COUNT.store(0, Ordering::SeqCst);
    // SAFETY: `old_tenured_addr` has `OLD_BIT` set.
    unsafe {
        let _ = null_fn.call_raw(&raw mut ctx, &[obj_addr as u64]);
    }
    assert_eq!(
        SATB_COUNT.load(Ordering::SeqCst),
        0,
        "Young GC inline SATB filter must skip old-gen previous referent"
    );
    obj_buf.0[2] = old_young_addr;
    // SAFETY: `old_young_addr` does not have `OLD_BIT` set.
    unsafe {
        let _ = null_fn.call_raw(&raw mut ctx, &[obj_addr as u64]);
    }
    assert_eq!(obj_buf.0[2], 0);
    assert_eq!(cards[0], 1, "known-null store must keep card clean");
    assert_eq!(
        SATB_COUNT.load(Ordering::SeqCst),
        1,
        "Young GC inline SATB filter must record young previous referent"
    );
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
    _site_ptr: *const ristretto_jit::fast::InvokeSlowSite,
    _args_ptr: *const u64,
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

static COLD_THROW_DEOPT_CALLS: AtomicUsize = AtomicUsize::new(0);
static COLD_THROW_DEOPT_SITE: AtomicUsize = AtomicUsize::new(usize::MAX);
static COLD_THROW_DEOPT_ARG0: AtomicUsize = AtomicUsize::new(0);

extern "C" fn cold_throw_deopt_trap(
    ctx: *mut FastJitContext,
    desc_ptr: *const ristretto_jit::fast::DeoptTrapSite,
    vals_ptr: *const u64,
) -> i64 {
    COLD_THROW_DEOPT_CALLS.fetch_add(1, Ordering::SeqCst);
    // SAFETY: `desc_ptr` and `vals_ptr` are valid for the duration of the deopt trap call.
    unsafe {
        let desc = *desc_ptr;
        COLD_THROW_DEOPT_SITE.store(
            usize::try_from(desc.site_id).unwrap_or(usize::MAX),
            Ordering::SeqCst,
        );
        if desc.nvals > 0 && !vals_ptr.is_null() {
            COLD_THROW_DEOPT_ARG0.store((*vals_ptr) as usize, Ordering::SeqCst);
        }
        (*ctx).pending_exception = 0xCAFE_BABE;
    }
    0
}

extern "C" fn cold_throw_invoke_slow(
    ctx: *mut FastJitContext,
    site_ptr: *const ristretto_jit::fast::InvokeSlowSite,
    _args_ptr: *const u64,
) -> i64 {
    COLD_THROW_CALLS.fetch_add(1, Ordering::SeqCst);
    // SAFETY: `site_ptr` points to a pinned `InvokeSlowSite` in `ic_table`.
    let site = unsafe { *site_ptr };
    let ic_ptr = site.ic_ptr as *const CallIc;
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
        } else if *name == symbols::DEOPT_TRAP {
            *ptr = cold_throw_deopt_trap as *const u8;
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

    // 3. Uncaught cold `athrow`-only tail (`x = -120`): pruned via `DeoptReason::ColdThrow` trap
    //    at `bci = 6`, preserving hot-path leaf-frame elision and capturing local `x = -120`!
    COLD_THROW_DEOPT_CALLS.store(0, Ordering::SeqCst);
    COLD_THROW_DEOPT_SITE.store(usize::MAX, Ordering::SeqCst);
    COLD_THROW_DEOPT_ARG0.store(0, Ordering::SeqCst);
    // SAFETY: valid test context.
    let _ = unsafe { func.call_raw(&raw mut ctx, &[u64::from((-120i32).cast_unsigned())]) };
    assert_eq!(ctx.pending_exception, 0xCAFE_BABE);
    assert!(ctx.shadow_frame_top.is_null());
    assert_eq!(COLD_THROW_DEOPT_CALLS.load(Ordering::SeqCst), 1);
    let site_idx = COLD_THROW_DEOPT_SITE.load(Ordering::SeqCst);
    let site = func
        .ic_table()
        .deopt_site(site_idx)
        .expect("ColdThrow deopt site metadata");
    assert_eq!(site.reason, ristretto_jit::fast::DeoptReason::ColdThrow);
    assert_eq!(site.frames.len(), 1);
    assert_eq!(site.frames[0].bci, 6);
    assert_eq!(
        COLD_THROW_DEOPT_ARG0.load(Ordering::SeqCst).cast_signed(),
        -120
    );
    assert_eq!(COLD_THROW_CALLS.load(Ordering::SeqCst), 1);
    assert!(COLD_THROW_SAW_LINKED_FRAME.load(Ordering::SeqCst) >= 1);
    Ok(())
}

struct LoopCalleeInliner<'a> {
    cf: &'a ClassFile<'a>,
    callee: &'a Method,
    callee_cp: u16,
    field_cp: u16,
}

impl InlineProvider for LoopCalleeInliner<'_> {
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

    fn resolve_instance_field(
        &self,
        caller_class_ptr: usize,
        cp_index: u16,
    ) -> Option<ResolvedInstanceField> {
        (cp_index == self.field_cp).then_some(ResolvedInstanceField {
            byte_offset: 16,
            field_kind: ristretto_jit::fast::FastFieldKind::Int,
            is_volatile: false,
            is_final: false,
            trust_final: false,
            in_arena: true,
            declaring_class_ptr: caller_class_ptr,
            owner: None,
        })
    }
}

#[test]
fn inlined_callee_loop_header_at_bci_zero_reloads_caller_cached_field() -> Result<()> {
    #[repr(align(16))]
    struct FakeObj([u8; 32]);

    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("InlineLoopZero")?;
    let field_ref = pool.add_field_ref(this_class, "count", "I")?;
    let callee_ref = pool.add_method_ref(this_class, "drain", "(LInlineLoopZero;I)I")?;
    let code_index = pool.add_utf8("Code")?;
    let outer_name = pool.add_utf8("caller")?;
    let outer_desc = pool.add_utf8("(LInlineLoopZero;I)I")?;
    let inner_name = pool.add_utf8("drain")?;
    let inner_desc = pool.add_utf8("(LInlineLoopZero;I)I")?;

    let outer_code = vec![
        Instruction::Aload_0,
        Instruction::Getfield(field_ref),
        Instruction::Pop,
        Instruction::Aload_0,
        Instruction::Iload_1,
        Instruction::Invokestatic(callee_ref),
        Instruction::Ireturn,
    ];
    let inner_code = vec![
        Instruction::Aload_0,
        Instruction::Getfield(field_ref),
        Instruction::Ifle(23),
        Instruction::Iload_1,
        Instruction::Ifle(19),
        Instruction::Aload_0,
        Instruction::Dup,
        Instruction::Getfield(field_ref),
        Instruction::Iconst_1,
        Instruction::Isub,
        Instruction::Putfield(field_ref),
        Instruction::Iinc(1, -1),
        Instruction::Goto(-24),
        Instruction::Iload_1,
        Instruction::Ireturn,
    ];
    let make_method = |name_index, descriptor_index, code| Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index,
        descriptor_index,
        attributes: vec![Attribute::Code {
            name_index: code_index,
            max_stack: 3,
            max_locals: 2,
            code,
            exception_table: Vec::new(),
            attributes: Vec::new(),
        }],
    };
    let cf = ClassFile {
        constant_pool: pool,
        this_class,
        methods: vec![
            make_method(outer_name, outer_desc, outer_code),
            make_method(inner_name, inner_desc, inner_code),
        ],
        ..Default::default()
    };

    let syms = stub_symbols();
    let compiler = FastCompiler::new()?;
    let inliner = LoopCalleeInliner {
        cf: &cf,
        callee: &cf.methods[1],
        callee_cp: callee_ref,
        field_cp: field_ref,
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
    assert_eq!(func.ic_table().inline_frames.len(), 1);

    let mut obj = FakeObj([0u8; 32]);
    obj.0[16..20].copy_from_slice(&3i32.to_ne_bytes());
    let flag = 0u8;
    let mut ctx = test_jit_context(&flag);
    let obj_ptr = (&raw mut obj).cast::<u8>() as usize as u64;
    // SAFETY: valid test context and aligned heap buffer.
    let rem = unsafe { func.call_raw(&raw mut ctx, &[obj_ptr, 10]) } as i32;
    let final_count = i32::from_ne_bytes([obj.0[16], obj.0[17], obj.0[18], obj.0[19]]);
    assert_eq!(rem, 7, "inlined loop at BCI 0 must reload mutated field");
    assert_eq!(final_count, 0);
    Ok(())
}
