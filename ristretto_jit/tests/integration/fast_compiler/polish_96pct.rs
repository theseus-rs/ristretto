#![expect(
    clippy::items_after_statements,
    clippy::similar_names,
    clippy::too_many_lines,
    reason = "focused FastCompiler integration tests define local InlineProvider fixtures and synthetic bytecode"
)]

use super::{TEST_HEAP_ABI as TEST_HEAP, stub_symbols, test_jit_context};
use ristretto_classfile::attributes::{
    ArrayType, Attribute, ExceptionTableEntry, Instruction, MaxLocals, MaxStack,
};
use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, Method, MethodAccessFlags};
use ristretto_jit::Result;
use ristretto_jit::fast::{
    BundledCalleeCallback, CallIc, CallIcTarget, FastCompiler, FastFieldKind, FastIcTable,
    InlineCalleeCallback, InlineCalleeKind, InlineProvider, ResolvedAllocInfo, ResolvedFieldLayout,
    ResolvedIndyTarget, ResolvedInstanceField, ResolvedStaticField, SpeculativeCalleeCallback,
    symbols,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

struct NoInline;
impl InlineProvider for NoInline {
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
        (symbols::FREM, 30),
        (symbols::DREM, 31),
        (symbols::SIN, 32),
        (symbols::COS, 33),
    ]
}

struct CodeBuilder {
    insns: Vec<Instruction>,
    labels: Vec<Option<usize>>,
    fixups: Vec<(usize, usize)>,
}

impl CodeBuilder {
    const fn new() -> Self {
        Self {
            insns: Vec::new(),
            labels: Vec::new(),
            fixups: Vec::new(),
        }
    }
    fn label(&mut self) -> usize {
        let id = self.labels.len();
        self.labels.push(None);
        id
    }
    fn bind(&mut self, label: usize) {
        self.labels[label] = Some(self.insns.len());
    }
    fn emit(&mut self, ins: Instruction) {
        self.insns.push(ins);
    }
    fn branch(&mut self, ins: Instruction, label: usize) {
        let idx = self.insns.len();
        self.insns.push(ins);
        self.fixups.push((idx, label));
    }
    #[expect(
        clippy::cast_possible_wrap,
        reason = "synthetic test methods are well under 32 KiB of bytecode"
    )]
    fn finish(mut self) -> Vec<Instruction> {
        let mut pcs = Vec::with_capacity(self.insns.len() + 1);
        let mut pc = 0usize;
        for ins in &self.insns {
            pcs.push(pc);
            pc += ins.byte_len(pc);
        }
        pcs.push(pc);
        for (ins_idx, label) in self.fixups {
            let target_idx = self.labels[label].unwrap_or(self.insns.len());
            let diff = (pcs[target_idx] as i64) - (pcs[ins_idx] as i64);
            let d16 = diff as i16;
            let d32 = diff as i32;
            self.insns[ins_idx] = match &self.insns[ins_idx] {
                Instruction::Ifeq(_) => Instruction::Ifeq(d16),
                Instruction::Ifne(_) => Instruction::Ifne(d16),
                Instruction::Iflt(_) => Instruction::Iflt(d16),
                Instruction::Ifge(_) => Instruction::Ifge(d16),
                Instruction::Ifgt(_) => Instruction::Ifgt(d16),
                Instruction::Ifle(_) => Instruction::Ifle(d16),
                Instruction::If_icmpeq(_) => Instruction::If_icmpeq(d16),
                Instruction::If_icmpne(_) => Instruction::If_icmpne(d16),
                Instruction::If_icmplt(_) => Instruction::If_icmplt(d16),
                Instruction::If_icmpge(_) => Instruction::If_icmpge(d16),
                Instruction::If_icmpgt(_) => Instruction::If_icmpgt(d16),
                Instruction::If_icmple(_) => Instruction::If_icmple(d16),
                Instruction::If_acmpeq(_) => Instruction::If_acmpeq(d16),
                Instruction::If_acmpne(_) => Instruction::If_acmpne(d16),
                Instruction::Ifnull(_) => Instruction::Ifnull(d16),
                Instruction::Ifnonnull(_) => Instruction::Ifnonnull(d16),
                Instruction::Goto(_) => Instruction::Goto(d16),
                Instruction::Goto_w(_) => Instruction::Goto_w(d32),
                other => other.clone(),
            };
        }
        self.insns
    }
}

fn make_method(
    pool: &mut ConstantPool<'static>,
    name: &str,
    descriptor: &str,
    access_flags: MethodAccessFlags,
    code: Vec<Instruction>,
    exception_table: Vec<ExceptionTableEntry>,
) -> Result<Method> {
    make_method_with_locals(
        pool,
        name,
        descriptor,
        access_flags,
        code,
        exception_table,
        None,
    )
}

fn make_method_with_locals(
    pool: &mut ConstantPool<'static>,
    name: &str,
    descriptor: &str,
    access_flags: MethodAccessFlags,
    code: Vec<Instruction>,
    exception_table: Vec<ExceptionTableEntry>,
    max_locals_override: Option<u16>,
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
    let computed_locals = code.max_locals(pool, &method)?;
    let max_locals = max_locals_override.unwrap_or(computed_locals);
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

/// 1. Partial early-return CHA inlining in a synchronized caller (hits `speculative.rs:694-735` = 40 lines),
///    leading `Goto` in `search_early_return_guards` (`analysis.rs:1547-1551`),
///    wasm32 speculative guard-miss coop budget reset (`speculative.rs:1414-1420`),
///    codegen-phase error paths in `speculative.rs:1720-1753` and `calls.rs:1060-1084, 1329-1353`,
///    and instance-method tail self-recursion (`calls.rs:259-262`).
#[test]
fn partial_early_return_cha_sync_speculative_wasm_and_instance_tce() -> Result<()> {
    let compiler = FastCompiler::new()?;
    let syms = stub_symbols();

    // 1a. `PartialEarlyReturn` with `ChaSpeculative` inside a `SYNCHRONIZED` caller (`emit.has_monitors == true`),
    //     forcing the IC invalidation fallback (`speculative.rs:694-735`)!
    //     Also exercises `Goto` at entry of `search_early_return_guards` (`analysis.rs:1547-1551`),
    //     plus `ThisField` (Boolean, Char, Int, Ref) and `StaticField` guards,
    //     plus `emit_ctx.rs:504-508` (synchronized caller with deopt while `this` is live).
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("PartialChaSync")?;
        let m_void_guard = pool.add_method_ref(this_class, "voidGuard", "(I)V")?;
        let m_field_guard = pool.add_method_ref(this_class, "fieldGuard", "()V")?;
        let m_slow = pool.add_method_ref(this_class, "slowSink", "(I)I")?;
        let f_z = pool.add_field_ref(this_class, "fz", "Z")?;
        let f_c = pool.add_field_ref(this_class, "fc", "C")?;
        let f_i = pool.add_field_ref(this_class, "fi", "I")?;
        let f_r = pool.add_field_ref(this_class, "fr", "Ljava/lang/Object;")?;
        let fs_i = pool.add_field_ref(this_class, "sFlag", "I")?;
        let fs_r = pool.add_field_ref(this_class, "sRef", "Ljava/lang/Object;")?;

        // Callee 1: leading `Goto` -> arg guard `if (arg == 0) return;` -> >90 insn body!
        let mut cb = CodeBuilder::new();
        let l_check = cb.label();
        let l_ret = cb.label();
        cb.branch(Instruction::Goto(0), l_check);
        cb.bind(l_check);
        cb.emit(Instruction::Iload_1);
        cb.branch(Instruction::Ifeq(0), l_ret);
        for _ in 0..32 {
            cb.emit(Instruction::Iconst_1);
            cb.emit(Instruction::Iconst_2);
            cb.emit(Instruction::Iadd);
            cb.emit(Instruction::Pop);
        }
        cb.emit(Instruction::Iload_1);
        cb.emit(Instruction::Invokestatic(m_slow));
        cb.emit(Instruction::Pop);
        cb.bind(l_ret);
        cb.emit(Instruction::Return);
        let void_guard = make_method(
            &mut pool,
            "voidGuard",
            "(I)V",
            MethodAccessFlags::PUBLIC,
            cb.finish(),
            Vec::new(),
        )?;

        // Callee 2: chained `ThisField` (Boolean, Char, Int, Ref) + `StaticField` (Int, Ref) guards!
        let mut cb2 = CodeBuilder::new();
        let l_slow = cb2.label();
        cb2.emit(Instruction::Aload_0);
        cb2.emit(Instruction::Getfield(f_z));
        cb2.branch(Instruction::Ifne(0), l_slow);
        cb2.emit(Instruction::Aload_0);
        cb2.emit(Instruction::Getfield(f_c));
        cb2.branch(Instruction::Ifne(0), l_slow);
        cb2.emit(Instruction::Aload_0);
        cb2.emit(Instruction::Getfield(f_i));
        cb2.branch(Instruction::Ifne(0), l_slow);
        cb2.emit(Instruction::Aload_0);
        cb2.emit(Instruction::Getfield(f_r));
        cb2.branch(Instruction::Ifnonnull(0), l_slow);
        cb2.emit(Instruction::Getstatic(fs_i));
        cb2.branch(Instruction::Ifne(0), l_slow);
        cb2.emit(Instruction::Getstatic(fs_r));
        cb2.branch(Instruction::Ifnonnull(0), l_slow);
        cb2.emit(Instruction::Return);
        cb2.bind(l_slow);
        for _ in 0..32 {
            cb2.emit(Instruction::Iconst_1);
            cb2.emit(Instruction::Iconst_2);
            cb2.emit(Instruction::Iadd);
            cb2.emit(Instruction::Pop);
        }
        cb2.emit(Instruction::Iconst_1);
        cb2.emit(Instruction::Invokestatic(m_slow));
        cb2.emit(Instruction::Pop);
        cb2.emit(Instruction::Return);
        let field_guard = make_method(
            &mut pool,
            "fieldGuard",
            "()V",
            MethodAccessFlags::PUBLIC,
            cb2.finish(),
            Vec::new(),
        )?;

        // Synchronized caller: `has_monitors == true` -> forces `else` branch (IC guard fallback)
        // for `PartialEarlyReturn { kind: ChaSpeculative }`!
        // Also has a cold `athrow` while `this` (local 0) is live -> hits `emit_ctx.rs:504-508`!
        let mut cb_caller = CodeBuilder::new();
        let l_ok = cb_caller.label();
        cb_caller.emit(Instruction::Aload_0);
        cb_caller.emit(Instruction::Iload_1);
        cb_caller.emit(Instruction::Invokevirtual(m_void_guard));
        cb_caller.emit(Instruction::Aload_0);
        cb_caller.emit(Instruction::Invokevirtual(m_field_guard));
        cb_caller.emit(Instruction::Iload_1);
        cb_caller.branch(Instruction::Ifge(0), l_ok);
        cb_caller.emit(Instruction::Aload_0);
        cb_caller.emit(Instruction::Getfield(f_r));
        cb_caller.emit(Instruction::Athrow);
        cb_caller.bind(l_ok);
        cb_caller.emit(Instruction::Aload_0);
        cb_caller.emit(Instruction::Getfield(f_i));
        cb_caller.emit(Instruction::Ireturn);
        let sync_caller = make_method(
            &mut pool,
            "syncDrive",
            "(I)I",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::SYNCHRONIZED,
            cb_caller.finish(),
            Vec::new(),
        )?;

        // Non-synchronized caller with TWO CHA sites at different stack depths -> grows `deopt_vals_slot`
        // (`ir_builder.rs:1003-1007`)!
        let two_deopt_caller = make_method(
            &mut pool,
            "twoDeopt",
            "(I)I",
            MethodAccessFlags::PUBLIC,
            vec![
                // Site 1: stack empty at call
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Invokevirtual(m_void_guard),
                // Site 2: push 4 ints on stack before call so need_bytes grows!
                Instruction::Iload_1,
                Instruction::Iload_1,
                Instruction::Iload_1,
                Instruction::Iload_1,
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Invokevirtual(m_void_guard),
                Instruction::Iadd,
                Instruction::Iadd,
                Instruction::Iadd,
                Instruction::Ireturn,
            ],
            Vec::new(),
        )?;

        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![sync_caller, void_guard, field_guard, two_deopt_caller],
            ..Default::default()
        };

        struct PartialChaInliner<'a> {
            cf: &'a ClassFile<'static>,
            m_void_guard: u16,
            m_field_guard: u16,
            f_z: u16,
            f_c: u16,
            f_i: u16,
            f_r: u16,
            fs_i: u16,
            fs_r: u16,
        }
        impl InlineProvider for PartialChaInliner<'_> {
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
                if cp_index == self.m_void_guard {
                    f(
                        self.cf,
                        &self.cf.methods[1],
                        0x1000,
                        0x2001,
                        InlineCalleeKind::ChaSpeculative,
                        None,
                    );
                    true
                } else if cp_index == self.m_field_guard {
                    f(
                        self.cf,
                        &self.cf.methods[2],
                        0x1000,
                        0x2002,
                        InlineCalleeKind::ChaSpeculative,
                        None,
                    );
                    true
                } else {
                    false
                }
            }
            fn resolve_instance_field(&self, _: usize, cp: u16) -> Option<ResolvedInstanceField> {
                let (off, kind) = if cp == self.f_z {
                    (16, FastFieldKind::Boolean)
                } else if cp == self.f_c {
                    (18, FastFieldKind::Char)
                } else if cp == self.f_i {
                    (20, FastFieldKind::Int)
                } else if cp == self.f_r {
                    (24, FastFieldKind::Reference)
                } else {
                    return None;
                };
                Some(ResolvedInstanceField {
                    byte_offset: off,
                    field_kind: kind,
                    is_volatile: false,
                    is_final: false,
                    trust_final: false,
                    in_arena: false,
                    declaring_class_ptr: 0x1000,
                    owner: None,
                })
            }
            fn resolve_static_field(&self, _: usize, cp: u16) -> Option<ResolvedStaticField> {
                (cp == self.fs_i || cp == self.fs_r).then_some(ResolvedStaticField {
                    cell_ptr: 0x6000,
                    is_volatile: false,
                    is_final: false,
                    constant_bits: None,
                    declaring_class_ptr: 0x1000,
                    owner: None,
                })
            }
        }
        let inl = PartialChaInliner {
            cf: &cf,
            m_void_guard,
            m_field_guard,
            f_z,
            f_c,
            f_i,
            f_r,
            fs_i,
            fs_r,
        };
        let f_sync = compiler.compile_with_inliner(
            &cf,
            &cf.methods[0],
            0x1000,
            0x2000,
            TEST_HEAP,
            &syms,
            &inl,
        )?;
        assert!(f_sync.code_bytes() > 0);
        let f_two = compiler.compile_with_inliner(
            &cf,
            &cf.methods[3],
            0x1000,
            0x2003,
            TEST_HEAP,
            &syms,
            &inl,
        )?;
        assert!(f_two.code_bytes() > 0);
        let w_sync = FastCompiler::compile_wasm_bytes_with_inliner(
            &cf,
            &cf.methods[0],
            0x1000,
            0x2000,
            TEST_HEAP,
            &wasm_helper_slots(),
            &inl,
            true,
        )?;
        assert_ne!(w_sync.wasm_bytes, [] as [u8; 0]);
    }
    Ok(())
}

#[test]
fn speculative_wasm_guard_miss_and_codegen_error_paths() -> Result<()> {
    let compiler = FastCompiler::new()?;
    let syms = stub_symbols();
    // 1b. Wasm32 speculative guarded call miss (`speculative.rs:1414-1420`)
    //     + codegen-phase error paths (`speculative.rs:1720-1753`, `calls.rs:1060-1084, 1329-1353`).
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("SpecWasmErr")?;
        let m_virt = pool.add_method_ref(this_class, "virt", "(I)I")?;
        let indy_ctor_cp = pool.add_invoke_dynamic(0, "mk", "(I)LSpecWasmErr;")?;
        let indy_dir_cp = pool.add_invoke_dynamic(1, "go", "(I)I")?;

        let caller_spec = make_method(
            &mut pool,
            "callSpec",
            "(I)I",
            MethodAccessFlags::PUBLIC,
            vec![
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Invokevirtual(m_virt),
                Instruction::Ireturn,
            ],
            Vec::new(),
        )?;
        let target_ok = make_method(
            &mut pool,
            "virt",
            "(I)I",
            MethodAccessFlags::PUBLIC,
            vec![
                Instruction::Iload_1,
                Instruction::Iconst_1,
                Instruction::Iadd,
                Instruction::Ireturn,
            ],
            Vec::new(),
        )?;
        let target_no_ret = make_method(
            &mut pool,
            "virtNoRet",
            "(I)I",
            MethodAccessFlags::PUBLIC,
            vec![
                Instruction::Nop,
                Instruction::Nop,
                Instruction::Aload_0,
                Instruction::Athrow,
            ],
            Vec::new(),
        )?;
        let caller_indy_ctor = make_method(
            &mut pool,
            "callIndyCtor",
            "(I)LSpecWasmErr;",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            vec![
                Instruction::Iload_0,
                Instruction::Invokedynamic(indy_ctor_cp),
                Instruction::Areturn,
            ],
            Vec::new(),
        )?;
        let caller_indy_dir = make_method(
            &mut pool,
            "callIndyDir",
            "(I)I",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            vec![
                Instruction::Iload_0,
                Instruction::Invokedynamic(indy_dir_cp),
                Instruction::Ireturn,
            ],
            Vec::new(),
        )?;
        let ctor_ok = make_method(
            &mut pool,
            "<init>",
            "(I)V",
            MethodAccessFlags::PUBLIC,
            vec![Instruction::Nop, Instruction::Return],
            Vec::new(),
        )?;
        let ctor_no_ret = make_method(
            &mut pool,
            "<init>",
            "(I)V",
            MethodAccessFlags::PUBLIC,
            vec![Instruction::Aload_0, Instruction::Athrow],
            Vec::new(),
        )?;
        let dir_ok = make_method(
            &mut pool,
            "dirOk",
            "(I)I",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            vec![Instruction::Iload_0, Instruction::Ireturn],
            Vec::new(),
        )?;
        let dir_no_ret = make_method(
            &mut pool,
            "dirNoRet",
            "(I)I",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            vec![Instruction::Aconst_null, Instruction::Athrow],
            Vec::new(),
        )?;

        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![
                caller_spec,      // 0
                target_ok,        // 1
                target_no_ret,    // 2
                caller_indy_ctor, // 3
                caller_indy_dir,  // 4
                ctor_ok,          // 5
                ctor_no_ret,      // 6
                dir_ok,           // 7
                dir_no_ret,       // 8
            ],
            ..Default::default()
        };

        // Wasm32 speculative guarded call miss -> hits `speculative.rs:1414-1420`!
        struct SpecWasmInl<'a>(&'a ClassFile<'static>);
        impl InlineProvider for SpecWasmInl<'_> {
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
            fn with_speculative_callees(
                &self,
                _: usize,
                _: usize,
                _: usize,
                _: u32,
                _: u16,
                f: &mut SpeculativeCalleeCallback<'_>,
            ) -> usize {
                f(55, self.0, &self.0.methods[1], 0x1000, 0x2001, None);
                1
            }
        }
        let w = FastCompiler::compile_wasm_bytes_with_inliner(
            &cf,
            &cf.methods[0],
            0x1000,
            0x2000,
            TEST_HEAP,
            &wasm_helper_slots(),
            &SpecWasmInl(&cf),
            true,
        )?;
        assert_ne!(w.wasm_bytes, [] as [u8; 0]);

        // Flaky provider: precount sees valid callee; codegen sees either no-return or missing!
        struct FlakyInliner<'a> {
            cf: &'a ClassFile<'static>,
            mode: u8, // 0 = no_ret, 1 = missing
            spec_calls: AtomicUsize,
            ctor_calls: AtomicUsize,
            dir_calls: AtomicUsize,
        }
        impl InlineProvider for FlakyInliner<'_> {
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
            fn with_speculative_callees(
                &self,
                _: usize,
                _: usize,
                _: usize,
                _: u32,
                _: u16,
                f: &mut SpeculativeCalleeCallback<'_>,
            ) -> usize {
                // Precount calls twice (pass 1 + pass 2); codegen calls on 3rd+ call!
                let n = self.spec_calls.fetch_add(1, Ordering::Relaxed);
                if n < 2 {
                    f(55, self.cf, &self.cf.methods[1], 0x1000, 0x2001, None);
                    1
                } else if self.mode == 0 {
                    f(55, self.cf, &self.cf.methods[2], 0x1000, 0x2001, None);
                    1
                } else {
                    0
                }
            }
            fn resolve_indy_site(
                &self,
                _: usize,
                _: usize,
                bci: usize,
            ) -> Option<ResolvedIndyTarget> {
                (bci == 1).then(|| ResolvedIndyTarget::Construct {
                    alloc_info: ResolvedAllocInfo {
                        type_id: 77,
                        alloc_size: 16,
                        is_initialized: true,
                        is_finalizable: false,
                        is_reference_subclass: false,
                        fields: Vec::new(),
                        owner: None,
                    },
                    ctor_class_ptr: 0x1000,
                    ctor_method_ptr: 0x2005,
                    owner: None,
                })
            }
            fn with_indy_ctor(&self, _: usize, _: usize, f: &mut InlineCalleeCallback<'_>) -> bool {
                let n = self.ctor_calls.fetch_add(1, Ordering::Relaxed);
                if n == 0 {
                    f(
                        self.cf,
                        &self.cf.methods[5],
                        0x1000,
                        0x2005,
                        InlineCalleeKind::Direct,
                        None,
                    );
                    true
                } else if self.mode == 0 {
                    f(
                        self.cf,
                        &self.cf.methods[6],
                        0x1000,
                        0x2005,
                        InlineCalleeKind::Direct,
                        None,
                    );
                    true
                } else {
                    false
                }
            }
            fn with_indy_direct(
                &self,
                _: usize,
                _: usize,
                f: &mut InlineCalleeCallback<'_>,
            ) -> bool {
                let n = self.dir_calls.fetch_add(1, Ordering::Relaxed);
                if n == 0 {
                    f(
                        self.cf,
                        &self.cf.methods[7],
                        0x1000,
                        0x2007,
                        InlineCalleeKind::Direct,
                        None,
                    );
                    true
                } else if self.mode == 0 {
                    f(
                        self.cf,
                        &self.cf.methods[8],
                        0x1000,
                        0x2007,
                        InlineCalleeKind::Direct,
                        None,
                    );
                    true
                } else {
                    false
                }
            }
        }
        struct FlakyIndyDir<'a> {
            cf: &'a ClassFile<'static>,
            mode: u8,
            calls: AtomicUsize,
        }
        impl InlineProvider for FlakyIndyDir<'_> {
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
            fn resolve_indy_site(
                &self,
                _: usize,
                _: usize,
                bci: usize,
            ) -> Option<ResolvedIndyTarget> {
                (bci == 1).then_some(ResolvedIndyTarget::DirectCall {
                    target_class_ptr: 0x1000,
                    target_method_ptr: 0x2007,
                    has_receiver_null_check: false,
                    owner: None,
                })
            }
            fn with_indy_direct(
                &self,
                _: usize,
                _: usize,
                f: &mut InlineCalleeCallback<'_>,
            ) -> bool {
                let n = self.calls.fetch_add(1, Ordering::Relaxed);
                if n == 0 {
                    f(
                        self.cf,
                        &self.cf.methods[7],
                        0x1000,
                        0x2007,
                        InlineCalleeKind::Direct,
                        None,
                    );
                    true
                } else if self.mode == 0 {
                    f(
                        self.cf,
                        &self.cf.methods[8],
                        0x1000,
                        0x2007,
                        InlineCalleeKind::Direct,
                        None,
                    );
                    true
                } else {
                    false
                }
            }
        }
        for mode in [0u8, 1u8] {
            let flaky = FlakyInliner {
                cf: &cf,
                mode,
                spec_calls: AtomicUsize::new(0),
                ctor_calls: AtomicUsize::new(0),
                dir_calls: AtomicUsize::new(0),
            };
            assert!(
                compiler
                    .compile_with_inliner(
                        &cf,
                        &cf.methods[0],
                        0x1000,
                        0x2000,
                        TEST_HEAP,
                        &syms,
                        &flaky
                    )
                    .is_err()
            );
            assert!(
                compiler
                    .compile_with_inliner(
                        &cf,
                        &cf.methods[3],
                        0x1000,
                        0x2003,
                        TEST_HEAP,
                        &syms,
                        &flaky
                    )
                    .is_err()
            );
            let flaky_dir = FlakyIndyDir {
                cf: &cf,
                mode,
                calls: AtomicUsize::new(0),
            };
            assert!(
                compiler
                    .compile_with_inliner(
                        &cf,
                        &cf.methods[4],
                        0x1000,
                        0x2004,
                        TEST_HEAP,
                        &syms,
                        &flaky_dir
                    )
                    .is_err()
            );
        }
    }
    Ok(())
}

#[test]
fn instance_method_tail_self_recursion() -> Result<()> {
    let compiler = FastCompiler::new()?;
    let syms = stub_symbols();
    // 1c. Instance-method tail self-recursion (`calls.rs:259-262` — `has_recv == true` in TCE!)
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("InstanceTce")?;
        let m_self = pool.add_method_ref(this_class, "countDown", "(I)I")?;
        let mut cb = CodeBuilder::new();
        let l_rec = cb.label();
        cb.emit(Instruction::Iload_1);
        cb.branch(Instruction::Ifgt(0), l_rec);
        cb.emit(Instruction::Iconst_0);
        cb.emit(Instruction::Ireturn);
        cb.bind(l_rec);
        cb.emit(Instruction::Aload_0);
        cb.emit(Instruction::Iload_1);
        cb.emit(Instruction::Iconst_1);
        cb.emit(Instruction::Isub);
        cb.emit(Instruction::Invokespecial(m_self));
        cb.emit(Instruction::Ireturn);
        let m = make_method(
            &mut pool,
            "countDown",
            "(I)I",
            MethodAccessFlags::PRIVATE,
            cb.finish(),
            Vec::new(),
        )?;
        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![m],
            ..Default::default()
        };
        let f = compiler.compile_with_inliner(
            &cf,
            &cf.methods[0],
            0x1000,
            0x2000,
            TEST_HEAP,
            &syms,
            &NoInline,
        )?;
        assert!(f.code_bytes() > 0);
        let flag = 0u8;
        let mut ctx = test_jit_context(&flag);
        let mut dummy_obj = [0u64; 4];
        // SAFETY: `ctx` is initialized and `dummy_obj` is non-null receiver for private `(I)I` TCE.
        let out = unsafe { f.call_raw(&raw mut ctx, &[dummy_obj.as_mut_ptr() as u64, 5]) };
        assert_eq!(out as i32, 0);
    }
    Ok(())
}

/// 2. Wasm32 recursive self-bundle (`wasm_func_idx == 0` -> `use_native_abi == false`, hitting
///    ALL 35 lines of `inlining.rs:848-854, 884-917`!), PLUS non-leaf bundled callees for ALL 5
///    return kinds (`Void`, `Int`, `Long`, `Float`, `Double`) hitting `ir_builder.rs:708-726`,
///    PLUS Tier-1 Wasm compile hitting `ir_builder.rs:893-896`.
#[test]
fn wasm_self_recursive_bundle_and_bundled_overflow_all_return_kinds() -> Result<()> {
    // 2a. Non-tail recursive root WITH a loop (so `enable_bundling == true`) and `is_stabilized_loop_callee == true`
    //     so `can_bundle == true`, registering `(0x1000, self_mptr)` -> `wasm_func_idx == 0`!
    //     Both `<= MAX_REG_ARGS` (Object, Int, Long, Float, Double) AND `> MAX_REG_ARGS` (9 args)!
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("WasmSelfRec")?;
        let m_reg = pool.add_method_ref(this_class, "recReg", "(IJFDLjava/lang/Object;)I")?;
        let m_wide = pool.add_method_ref(this_class, "recWide", "(IIIIIIII)I")?;
        let m_aux = pool.add_method_ref(this_class, "aux", "(I)I")?;

        // Non-tail self-recursive with a loop at entry!
        let mut cb_reg = CodeBuilder::new();
        let l_loop = cb_reg.label();
        let l_body = cb_reg.label();
        let l_rec = cb_reg.label();
        cb_reg.emit(Instruction::Iconst_0);
        cb_reg.emit(Instruction::Istore(8));
        cb_reg.bind(l_loop);
        cb_reg.emit(Instruction::Iload(8));
        cb_reg.branch(Instruction::Ifle(0), l_body);
        cb_reg.emit(Instruction::Iinc(8, -1));
        cb_reg.branch(Instruction::Goto(0), l_loop);
        cb_reg.bind(l_body);
        cb_reg.emit(Instruction::Iload_1);
        cb_reg.branch(Instruction::Ifgt(0), l_rec);
        cb_reg.emit(Instruction::Aload_0);
        cb_reg.emit(Instruction::Iload_1);
        cb_reg.emit(Instruction::Invokevirtual(m_aux));
        cb_reg.emit(Instruction::Ireturn);
        cb_reg.bind(l_rec);
        cb_reg.emit(Instruction::Aload_0);
        cb_reg.emit(Instruction::Iload_1);
        cb_reg.emit(Instruction::Iconst_1);
        cb_reg.emit(Instruction::Isub);
        cb_reg.emit(Instruction::Lload_2);
        cb_reg.emit(Instruction::Fload(4));
        cb_reg.emit(Instruction::Dload(5));
        cb_reg.emit(Instruction::Aload(7));
        cb_reg.emit(Instruction::Invokevirtual(m_reg));
        cb_reg.emit(Instruction::Iconst_1);
        cb_reg.emit(Instruction::Iadd); // NON-TAIL so TCE does not consume it!
        cb_reg.emit(Instruction::Ireturn);
        let rec_reg = make_method(
            &mut pool,
            "recReg",
            "(IJFDLjava/lang/Object;)I",
            MethodAccessFlags::PUBLIC,
            cb_reg.finish(),
            Vec::new(),
        )?;

        let mut cb_wide = CodeBuilder::new();
        let lw_loop = cb_wide.label();
        let lw_body = cb_wide.label();
        let lw_rec = cb_wide.label();
        cb_wide.emit(Instruction::Iconst_0);
        cb_wide.emit(Instruction::Istore(9));
        cb_wide.bind(lw_loop);
        cb_wide.emit(Instruction::Iload(9));
        cb_wide.branch(Instruction::Ifle(0), lw_body);
        cb_wide.emit(Instruction::Iinc(9, -1));
        cb_wide.branch(Instruction::Goto(0), lw_loop);
        cb_wide.bind(lw_body);
        cb_wide.emit(Instruction::Iload_1);
        cb_wide.branch(Instruction::Ifgt(0), lw_rec);
        cb_wide.emit(Instruction::Iconst_0);
        cb_wide.emit(Instruction::Ireturn);
        cb_wide.bind(lw_rec);
        cb_wide.emit(Instruction::Aload_0);
        cb_wide.emit(Instruction::Iload_1);
        cb_wide.emit(Instruction::Iconst_1);
        cb_wide.emit(Instruction::Isub);
        cb_wide.emit(Instruction::Iload_2);
        cb_wide.emit(Instruction::Iload_3);
        cb_wide.emit(Instruction::Iload(4));
        cb_wide.emit(Instruction::Iload(5));
        cb_wide.emit(Instruction::Iload(6));
        cb_wide.emit(Instruction::Iload(7));
        cb_wide.emit(Instruction::Iload(8));
        cb_wide.emit(Instruction::Invokevirtual(m_wide));
        cb_wide.emit(Instruction::Iconst_1);
        cb_wide.emit(Instruction::Iadd); // NON-TAIL!
        cb_wide.emit(Instruction::Ireturn);
        let rec_wide = make_method(
            &mut pool,
            "recWide",
            "(IIIIIIII)I",
            MethodAccessFlags::PUBLIC,
            cb_wide.finish(),
            Vec::new(),
        )?;

        let aux = make_method(
            &mut pool,
            "aux",
            "(I)I",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::SYNCHRONIZED,
            vec![Instruction::Iload_1, Instruction::Ireturn],
            Vec::new(),
        )?;

        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![rec_reg, rec_wide, aux],
            ..Default::default()
        };

        struct SelfRecInliner<'a> {
            cf: &'a ClassFile<'static>,
            self_idx: usize,
            self_mptr: usize,
            self_cp: u16,
            aux_cp: u16,
        }
        impl InlineProvider for SelfRecInliner<'_> {
            fn is_tier2(&self) -> bool {
                true
            }
            fn is_stabilized_loop_callee(&self, _: usize, method_ptr: usize) -> bool {
                method_ptr == self.self_mptr
            }
            fn with_inline_callee(
                &self,
                _: usize,
                _: u32,
                cp_index: u16,
                f: &mut InlineCalleeCallback<'_>,
            ) -> bool {
                if cp_index == self.aux_cp {
                    f(
                        self.cf,
                        &self.cf.methods[2],
                        0x1000,
                        0x2002,
                        InlineCalleeKind::Direct,
                        None,
                    );
                    true
                } else {
                    false
                }
            }
            fn with_speculative_callees(
                &self,
                _: usize,
                _: usize,
                _: usize,
                _: u32,
                cp_index: u16,
                f: &mut SpeculativeCalleeCallback<'_>,
            ) -> usize {
                if cp_index == self.self_cp {
                    f(
                        100,
                        self.cf,
                        &self.cf.methods[self.self_idx],
                        0x1000,
                        self.self_mptr,
                        None,
                    );
                    1
                } else {
                    0
                }
            }
            fn with_bundled_callee(
                &self,
                _: usize,
                method_ptr: usize,
                f: &mut BundledCalleeCallback<'_>,
            ) -> bool {
                if method_ptr == 0x2002 {
                    f(self.cf, &self.cf.methods[2]);
                    true
                } else {
                    false
                }
            }
        }
        for (idx, mptr, cp) in [(0usize, 0x2000usize, m_reg), (1, 0x2001, m_wide)] {
            let inl = SelfRecInliner {
                cf: &cf,
                self_idx: idx,
                self_mptr: mptr,
                self_cp: cp,
                aux_cp: m_aux,
            };
            let w = FastCompiler::compile_wasm_bytes_with_inliner(
                &cf,
                &cf.methods[idx],
                0x1000,
                mptr,
                TEST_HEAP,
                &wasm_helper_slots(),
                &inl,
                true,
            )?;
            assert_ne!(w.wasm_bytes, [] as [u8; 0]);
        }
    }

    // 2b. Non-leaf bundled callees with `max_locals = 600` (`depth_cost > 2` -> `skip_call_depth == false`)
    //     for ALL 5 return kinds (`Void`, `Int`, `Long`, `Float`, `Double`) -> hits `ir_builder.rs:708-726`!
    //     Plus Tier-1 Wasm compile -> hits `ir_builder.rs:893-896`!
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("BundledOverflowKinds")?;
        let m_ext = pool.add_method_ref(this_class, "ext", "()V")?;
        let m_v = pool.add_method_ref(this_class, "retV", "()V")?;
        let m_i = pool.add_method_ref(this_class, "retI", "()I")?;
        let m_j = pool.add_method_ref(this_class, "retJ", "()J")?;
        let m_f = pool.add_method_ref(this_class, "retF", "()F")?;
        let m_d = pool.add_method_ref(this_class, "retD", "()D")?;

        let b_v = make_method_with_locals(
            &mut pool,
            "retV",
            "()V",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::SYNCHRONIZED,
            vec![Instruction::Invokestatic(m_ext), Instruction::Return],
            Vec::new(),
            Some(600),
        )?;
        let b_i = make_method_with_locals(
            &mut pool,
            "retI",
            "()I",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::SYNCHRONIZED,
            vec![
                Instruction::Invokestatic(m_ext),
                Instruction::Iconst_1,
                Instruction::Ireturn,
            ],
            Vec::new(),
            Some(600),
        )?;
        let b_j = make_method_with_locals(
            &mut pool,
            "retJ",
            "()J",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::SYNCHRONIZED,
            vec![
                Instruction::Invokestatic(m_ext),
                Instruction::Lconst_1,
                Instruction::Lreturn,
            ],
            Vec::new(),
            Some(600),
        )?;
        let b_f = make_method_with_locals(
            &mut pool,
            "retF",
            "()F",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::SYNCHRONIZED,
            vec![
                Instruction::Invokestatic(m_ext),
                Instruction::Fconst_1,
                Instruction::Freturn,
            ],
            Vec::new(),
            Some(600),
        )?;
        let b_d = make_method_with_locals(
            &mut pool,
            "retD",
            "()D",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::SYNCHRONIZED,
            vec![
                Instruction::Invokestatic(m_ext),
                Instruction::Dconst_1,
                Instruction::Dreturn,
            ],
            Vec::new(),
            Some(600),
        )?;

        let mut cb = CodeBuilder::new();
        let l_loop = cb.label();
        let l_done = cb.label();
        cb.bind(l_loop);
        cb.emit(Instruction::Iload_1);
        cb.branch(Instruction::Ifle(0), l_done);
        cb.emit(Instruction::Iinc(1, -1));
        cb.emit(Instruction::Aload_0);
        cb.emit(Instruction::Invokevirtual(m_v));
        cb.emit(Instruction::Aload_0);
        cb.emit(Instruction::Invokevirtual(m_i));
        cb.emit(Instruction::Pop);
        cb.emit(Instruction::Aload_0);
        cb.emit(Instruction::Invokevirtual(m_j));
        cb.emit(Instruction::Pop2);
        cb.emit(Instruction::Aload_0);
        cb.emit(Instruction::Invokevirtual(m_f));
        cb.emit(Instruction::Pop);
        cb.emit(Instruction::Aload_0);
        cb.emit(Instruction::Invokevirtual(m_d));
        cb.emit(Instruction::Pop2);
        cb.branch(Instruction::Goto(0), l_loop);
        cb.bind(l_done);
        cb.emit(Instruction::Iconst_0);
        cb.emit(Instruction::Ireturn);
        let root = make_method(
            &mut pool,
            "drive",
            "(I)I",
            MethodAccessFlags::PUBLIC,
            cb.finish(),
            Vec::new(),
        )?;

        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![root, b_v, b_i, b_j, b_f, b_d],
            ..Default::default()
        };
        struct OverflowBundleInl<'a> {
            cf: &'a ClassFile<'static>,
            cps: [u16; 5],
            is_t2: bool,
        }
        impl InlineProvider for OverflowBundleInl<'_> {
            fn is_tier2(&self) -> bool {
                self.is_t2
            }
            fn with_inline_callee(
                &self,
                _: usize,
                _: u32,
                cp_index: u16,
                f: &mut InlineCalleeCallback<'_>,
            ) -> bool {
                if let Some(pos) = self.cps.iter().position(|&c| c == cp_index) {
                    let midx = pos + 1;
                    f(
                        self.cf,
                        &self.cf.methods[midx],
                        0x1000,
                        0x2100 + midx,
                        InlineCalleeKind::Direct,
                        None,
                    );
                    true
                } else {
                    false
                }
            }
            fn with_bundled_callee(
                &self,
                _: usize,
                method_ptr: usize,
                f: &mut BundledCalleeCallback<'_>,
            ) -> bool {
                if let Some(midx) = method_ptr.checked_sub(0x2100)
                    && let Some(m) = self.cf.methods.get(midx)
                {
                    f(self.cf, m);
                    return true;
                }
                false
            }
        }
        for is_t2 in [true, false] {
            let inl = OverflowBundleInl {
                cf: &cf,
                cps: [m_v, m_i, m_j, m_f, m_d],
                is_t2,
            };
            let w = FastCompiler::compile_wasm_bytes_with_inliner(
                &cf,
                &cf.methods[0],
                0x1000,
                0x2100,
                TEST_HEAP,
                &wasm_helper_slots(),
                &inl,
                true,
            )?;
            assert_ne!(w.wasm_bytes, [] as [u8; 0]);
        }
    }
    Ok(())
}

/// 3. Wasm32 `try { ... } catch (java/io/IOException)` (does NOT catch NPE/AIOOBE!) around
///    inlined regular call, indy `Construct`, indy `DirectCall`, and nested `ThrowPolicy::Local { fallback: Some(_) }`!
///    Hits `emit_ctx.rs:770-776, 800-806`, `pipeline.rs:1704-1725`, `calls.rs:924-927, 1069-1080, 1188-1191, 1338-1349`!
#[test]
fn wasm_lazy_npe_aioobe_in_non_builtin_try_catch_and_nested_indy() -> Result<()> {
    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("LazyNpeAioobe")?;
    let io_exc = pool.add_class("java/io/IOException")?;
    let box_class = pool.add_class("LazyBox")?;
    let f_arr = pool.add_field_ref(box_class, "arr", "[I")?;
    let f_val = pool.add_field_ref(box_class, "val", "I")?;
    let m_direct_helper = pool.add_method_ref(this_class, "helper", "(LLazyBox;[II)I")?;
    let m_nested_wrapper = pool.add_method_ref(this_class, "nestedWrap", "(LLazyBox;[II)I")?;
    let indy_ctor_cp = pool.add_invoke_dynamic(0, "mk", "(LLazyBox;[II)LLazyBox;")?;
    let indy_dir_cp = pool.add_invoke_dynamic(1, "go", "(LLazyBox;[II)I")?;

    // Helper doing nullable getfield (NPE) + iaload (AIOOBE)
    let helper = make_method(
        &mut pool,
        "helper",
        "(LLazyBox;[II)I",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        vec![
            Instruction::Aload_0,
            Instruction::Getfield(f_val),
            Instruction::Aload_1,
            Instruction::Iload_2,
            Instruction::Iaload,
            Instruction::Iadd,
            Instruction::Ireturn,
        ],
        Vec::new(),
    )?;

    // Indy constructor doing nullable getfield on arg1 (NPE) + iaload on arg2 (AIOOBE)
    let ctor_m = make_method(
        &mut pool,
        "<init>",
        "(LLazyBox;[II)V",
        MethodAccessFlags::PUBLIC,
        vec![
            Instruction::Aload_0,
            Instruction::Aload_2,
            Instruction::Putfield(f_arr),
            Instruction::Aload_1,
            Instruction::Getfield(f_val),
            Instruction::Aload_2,
            Instruction::Iload_3,
            Instruction::Iaload,
            Instruction::Iadd,
            Instruction::Pop,
            Instruction::Return,
        ],
        Vec::new(),
    )?;

    // Indy direct target doing nullable getfield on arg0 (NPE) + iaload on arg1 (AIOOBE)
    let dir_m = make_method(
        &mut pool,
        "goDirect",
        "(LLazyBox;[II)I",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        vec![
            Instruction::Aload_0,
            Instruction::Getfield(f_val),
            Instruction::Aload_1,
            Instruction::Iload_2,
            Instruction::Iaload,
            Instruction::Iadd,
            Instruction::Ireturn,
        ],
        Vec::new(),
    )?;

    // Nested wrapper with its OWN try-catch covering ONLY pc 0..1 (`Nop`), so the indy calls
    // after pc 1 have `ThrowPolicy::Local { fallback: Some(_) }` with `caller_has_handler == false`!
    // Hits `calls.rs:924-927` and `1188-1191`!
    let mut cb_nest = CodeBuilder::new();
    let l_after_nop = cb_nest.label();
    let l_catch = cb_nest.label();
    cb_nest.emit(Instruction::Nop); // pc 0
    cb_nest.branch(Instruction::Goto(0), l_after_nop);
    cb_nest.bind(l_catch);
    cb_nest.emit(Instruction::Pop);
    cb_nest.emit(Instruction::Iconst_0);
    cb_nest.emit(Instruction::Ireturn);
    cb_nest.bind(l_after_nop);
    let nest_code_prefix_len = cb_nest.insns.len();
    cb_nest.emit(Instruction::Aload_0);
    cb_nest.emit(Instruction::Aload_1);
    cb_nest.emit(Instruction::Iload_2);
    cb_nest.emit(Instruction::Invokedynamic(indy_ctor_cp));
    cb_nest.emit(Instruction::Pop);
    cb_nest.emit(Instruction::Aload_0);
    cb_nest.emit(Instruction::Aload_1);
    cb_nest.emit(Instruction::Iload_2);
    cb_nest.emit(Instruction::Invokedynamic(indy_dir_cp));
    cb_nest.emit(Instruction::Ireturn);
    let nest_code = cb_nest.finish();
    let nest_pcs: Vec<usize> = Instruction::with_offsets(&nest_code)
        .map(|(p, _)| p)
        .collect();
    let nest_handler_pc = u16::try_from(nest_pcs[2])?;
    let nest_indy_ctor_bci = nest_pcs[nest_code_prefix_len + 3];
    let nest_indy_dir_bci = nest_pcs[nest_code_prefix_len + 8];
    let nested_wrapper = make_method(
        &mut pool,
        "nestedWrap",
        "(LLazyBox;[II)I",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        nest_code,
        vec![ExceptionTableEntry {
            range_pc: 0..1,
            handler_pc: nest_handler_pc,
            catch_type: io_exc,
        }],
    )?;

    // Root caller: `try { helper(); indy_ctor(); indy_dir(); nestedWrap(); } catch (IOException e) { return -1; }`
    let root_code = vec![
        Instruction::Aload_0,
        Instruction::Aload_1,
        Instruction::Iload_2,
        Instruction::Invokestatic(m_direct_helper),
        Instruction::Pop,
        Instruction::Aload_0,
        Instruction::Aload_1,
        Instruction::Iload_2,
        Instruction::Invokedynamic(indy_ctor_cp),
        Instruction::Pop,
        Instruction::Aload_0,
        Instruction::Aload_1,
        Instruction::Iload_2,
        Instruction::Invokedynamic(indy_dir_cp),
        Instruction::Pop,
        Instruction::Aload_0,
        Instruction::Aload_1,
        Instruction::Iload_2,
        Instruction::Invokestatic(m_nested_wrapper),
        Instruction::Ireturn,
        // handler
        Instruction::Pop,
        Instruction::Iconst_m1,
        Instruction::Ireturn,
    ];
    let root_pcs: Vec<usize> = Instruction::with_offsets(&root_code)
        .map(|(p, _)| p)
        .collect();
    let root_handler_pc = u16::try_from(root_pcs[root_code.len() - 3])?;
    let root_indy_ctor_bci = root_pcs[8];
    let root_indy_dir_bci = root_pcs[13];
    let root = make_method(
        &mut pool,
        "drive",
        "(LLazyBox;[II)I",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        root_code,
        vec![ExceptionTableEntry {
            range_pc: 0..root_handler_pc,
            handler_pc: root_handler_pc,
            catch_type: io_exc,
        }],
    )?;

    let cf = ClassFile {
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: pool,
        this_class,
        methods: vec![root, helper, ctor_m, dir_m, nested_wrapper],
        ..Default::default()
    };

    struct LazyThrowInliner<'a> {
        cf: &'a ClassFile<'static>,
        m_direct_helper: u16,
        m_nested_wrapper: u16,
        f_arr: u16,
        f_val: u16,
        root_indy_ctor_bci: usize,
        root_indy_dir_bci: usize,
        nest_indy_ctor_bci: usize,
        nest_indy_dir_bci: usize,
    }
    impl InlineProvider for LazyThrowInliner<'_> {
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
            if cp_index == self.m_direct_helper {
                f(
                    self.cf,
                    &self.cf.methods[1],
                    0x1000,
                    0x2201,
                    InlineCalleeKind::Direct,
                    None,
                );
                true
            } else if cp_index == self.m_nested_wrapper {
                f(
                    self.cf,
                    &self.cf.methods[4],
                    0x1000,
                    0x2204,
                    InlineCalleeKind::Direct,
                    None,
                );
                true
            } else {
                false
            }
        }
        fn resolve_indy_site(
            &self,
            _: usize,
            method_ptr: usize,
            bci: usize,
        ) -> Option<ResolvedIndyTarget> {
            let is_ctor = (method_ptr == 0x2200 && bci == self.root_indy_ctor_bci)
                || (method_ptr == 0x2204 && bci == self.nest_indy_ctor_bci);
            let is_dir = (method_ptr == 0x2200 && bci == self.root_indy_dir_bci)
                || (method_ptr == 0x2204 && bci == self.nest_indy_dir_bci);
            if is_ctor {
                Some(ResolvedIndyTarget::Construct {
                    alloc_info: ResolvedAllocInfo {
                        type_id: 88,
                        alloc_size: 32,
                        is_initialized: true,
                        is_finalizable: false,
                        is_reference_subclass: false,
                        fields: vec![
                            ResolvedFieldLayout {
                                byte_offset: 16,
                                kind: FastFieldKind::Reference,
                                is_volatile: false,
                            },
                            ResolvedFieldLayout {
                                byte_offset: 24,
                                kind: FastFieldKind::Int,
                                is_volatile: false,
                            },
                        ],
                        owner: None,
                    },
                    ctor_class_ptr: 0x1000,
                    ctor_method_ptr: 0x2202,
                    owner: None,
                })
            } else if is_dir {
                Some(ResolvedIndyTarget::DirectCall {
                    target_class_ptr: 0x1000,
                    target_method_ptr: 0x2203,
                    has_receiver_null_check: false,
                    owner: None,
                })
            } else {
                None
            }
        }
        fn with_indy_ctor(
            &self,
            _: usize,
            method_ptr: usize,
            f: &mut InlineCalleeCallback<'_>,
        ) -> bool {
            if method_ptr == 0x2202 {
                f(
                    self.cf,
                    &self.cf.methods[2],
                    0x1000,
                    0x2202,
                    InlineCalleeKind::Direct,
                    None,
                );
                true
            } else {
                false
            }
        }
        fn with_indy_direct(
            &self,
            _: usize,
            method_ptr: usize,
            f: &mut InlineCalleeCallback<'_>,
        ) -> bool {
            if method_ptr == 0x2203 {
                f(
                    self.cf,
                    &self.cf.methods[3],
                    0x1000,
                    0x2203,
                    InlineCalleeKind::Direct,
                    None,
                );
                true
            } else {
                false
            }
        }
        fn resolve_instance_field(&self, _: usize, cp: u16) -> Option<ResolvedInstanceField> {
            let (off, kind) = if cp == self.f_arr {
                (16, FastFieldKind::Reference)
            } else if cp == self.f_val {
                (24, FastFieldKind::Int)
            } else {
                return None;
            };
            Some(ResolvedInstanceField {
                byte_offset: off,
                field_kind: kind,
                is_volatile: false,
                is_final: false,
                trust_final: false,
                in_arena: false,
                declaring_class_ptr: 0x1000,
                owner: None,
            })
        }
    }

    let inl = LazyThrowInliner {
        cf: &cf,
        m_direct_helper,
        m_nested_wrapper,
        f_arr,
        f_val,
        root_indy_ctor_bci,
        root_indy_dir_bci,
        nest_indy_ctor_bci,
        nest_indy_dir_bci,
    };
    let w = FastCompiler::compile_wasm_bytes_with_inliner(
        &cf,
        &cf.methods[0],
        0x1000,
        0x2200,
        TEST_HEAP,
        &wasm_helper_slots(),
        &inl,
        true,
    )?;
    assert_ne!(w.wasm_bytes, [] as [u8; 0]);
    Ok(())
}

/// 4. Wasm32 bundling with a LOOPING root (`enable_bundling == true`!) hitting:
///    - `analysis.rs:1461-1515` (`is_pure_gc_free_nothrow`: `Ldc`, `Ldc_w`, `Ldc2_w`, `Getstatic` prim/ref/unres!)
///    - `precount.rs:261-264` (speculative sync target bundled), `298-312` (`partial_mega` & bundled callee try/catch),
///      `341-344` (speculative nested loop + exc bundled), `366-369` (bundled leaf),
///      `515-519` & `548-561` (`reject_for_wasm_call_ic` rollback + `try_bundle`),
///      `1511-1517` (bundled callee calling try/catch with >2 hot calls),
///      `1566-1571` (wasm32 depth>=2 loop-free calling looping callee >=12 hot insns),
///      `1615-1635` (`in_partial_mega` calling non-trivial direct helper with >=2 hot calls!)
///    - `ea.rs:485-494` (passing allocated object into guarded `BundledCall` arm!)
///    - `wasm_bundle.rs:515-519, 705` (transitive bundling & owner retention!)
#[test]
fn precount_wasm_bundle_with_looping_root_pure_leaf_mega_and_rollbacks() -> Result<()> {
    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("PrecountLoopBundle")?;
    let exc_class = pool.add_class("java/lang/Exception")?;
    let obj_class = pool.add_class("BundleBox")?;
    let obj_init = pool.add_method_ref(obj_class, "<init>", "()V")?;
    let int_cp = pool.add_integer(42)?;
    let flt_cp = pool.add_float(1.5)?;
    let str_cp = pool.add_string("hello")?;
    let lng_cp = pool.add_long(999_999)?;
    let dbl_cp = pool.add_double(2.5)?;
    let fs_int = pool.add_field_ref(this_class, "sInt", "I")?;
    let fs_ref = pool.add_field_ref(this_class, "sRef", "Ljava/lang/Object;")?;
    let fs_unres = pool.add_field_ref(this_class, "sUnres", "I")?;

    let m_ext = pool.add_method_ref(this_class, "extSink", "(I)I")?;
    let m_leaf_ok = pool.add_method_ref(this_class, "leafOk", "(I)I")?;
    let m_leaf_str = pool.add_method_ref(this_class, "leafStr", "(I)I")?;
    let m_leaf_str_w = pool.add_method_ref(this_class, "leafStrW", "(I)I")?;
    let m_leaf_ref = pool.add_method_ref(this_class, "leafRef", "(I)I")?;
    let m_leaf_unres = pool.add_method_ref(this_class, "leafUnres", "(I)I")?;
    let m_sync_spec = pool.add_method_ref(this_class, "syncSpec", "(LBundleBox;I)I")?;
    let m_try_loop_spec = pool.add_method_ref(this_class, "tryLoopSpec", "(I)I")?;
    let m_bundled_caller = pool.add_method_ref(this_class, "bundledCaller", "(I)I")?;
    let m_try_heavy = pool.add_method_ref(this_class, "tryHeavy", "(I)I")?;
    let m_small_leaf = pool.add_method_ref(this_class, "smallLeaf", "(I)I")?;
    let m_ten_calls = pool.add_method_ref(this_class, "tenCalls", "(I)I")?;
    let m_mega_site = pool.add_method_ref(this_class, "megaSite", "(I)I")?;
    let m_two_hot_calls = pool.add_method_ref(this_class, "twoHotCalls", "(I)I")?;
    let m_d1 = pool.add_method_ref(this_class, "d1", "(I)I")?;
    let m_d2 = pool.add_method_ref(this_class, "d2", "(I)I")?;
    let m_loop12 = pool.add_method_ref(this_class, "loop12", "(I)I")?;

    // Pure leaf callees exercising EVERY branch of `is_pure_gc_free_nothrow` (`analysis.rs:1461-1515`)
    let leaf_ok = make_method(
        &mut pool,
        "leafOk",
        "(I)I",
        MethodAccessFlags::PUBLIC,
        vec![
            Instruction::Ldc(u8::try_from(int_cp)?),
            Instruction::Ldc_w(flt_cp),
            Instruction::F2i,
            Instruction::Iadd,
            Instruction::Ldc2_w(lng_cp),
            Instruction::L2i,
            Instruction::Iadd,
            Instruction::Ldc2_w(dbl_cp),
            Instruction::D2i,
            Instruction::Iadd,
            Instruction::Getstatic(fs_int),
            Instruction::Iadd,
            Instruction::Iload_1,
            Instruction::Iadd,
            Instruction::Ireturn,
        ],
        Vec::new(),
    )?;
    let leaf_str = make_method(
        &mut pool,
        "leafStr",
        "(I)I",
        MethodAccessFlags::PUBLIC,
        vec![
            Instruction::Ldc(u8::try_from(str_cp)?),
            Instruction::Pop,
            Instruction::Iload_1,
            Instruction::Ireturn,
        ],
        Vec::new(),
    )?;
    let leaf_str_w = make_method(
        &mut pool,
        "leafStrW",
        "(I)I",
        MethodAccessFlags::PUBLIC,
        vec![
            Instruction::Ldc_w(str_cp),
            Instruction::Pop,
            Instruction::Iload_1,
            Instruction::Ireturn,
        ],
        Vec::new(),
    )?;
    let leaf_ref = make_method(
        &mut pool,
        "leafRef",
        "(I)I",
        MethodAccessFlags::PUBLIC,
        vec![
            Instruction::Getstatic(fs_ref),
            Instruction::Pop,
            Instruction::Iload_1,
            Instruction::Ireturn,
        ],
        Vec::new(),
    )?;
    let leaf_unres = make_method(
        &mut pool,
        "leafUnres",
        "(I)I",
        MethodAccessFlags::PUBLIC,
        vec![Instruction::Getstatic(fs_unres), Instruction::Ireturn],
        Vec::new(),
    )?;

    // Synchronized speculative callee taking a `BundleBox` (hits `precount.rs:261-264` & `ea.rs:485-494`!)
    let sync_spec = make_method(
        &mut pool,
        "syncSpec",
        "(LBundleBox;I)I",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::SYNCHRONIZED,
        vec![
            Instruction::Iload_2,
            Instruction::Iconst_1,
            Instruction::Iadd,
            Instruction::Ireturn,
        ],
        Vec::new(),
    )?;

    // Speculative callee with loop + exception table (hits `precount.rs:341-344`!)
    let mut cb_tl = CodeBuilder::new();
    let l_tl_top = cb_tl.label();
    let l_tl_done = cb_tl.label();
    let l_tl_catch = cb_tl.label();
    cb_tl.bind(l_tl_top);
    cb_tl.emit(Instruction::Iload_1);
    cb_tl.branch(Instruction::Ifle(0), l_tl_done);
    cb_tl.emit(Instruction::Iinc(1, -1));
    cb_tl.branch(Instruction::Goto(0), l_tl_top);
    cb_tl.bind(l_tl_done);
    cb_tl.emit(Instruction::Iload_1);
    cb_tl.emit(Instruction::Ireturn);
    cb_tl.bind(l_tl_catch);
    cb_tl.emit(Instruction::Pop);
    cb_tl.emit(Instruction::Iconst_0);
    cb_tl.emit(Instruction::Ireturn);
    let tl_code = cb_tl.finish();
    let tl_pcs: Vec<usize> = Instruction::with_offsets(&tl_code)
        .map(|(p, _)| p)
        .collect();
    let tl_catch_pc = u16::try_from(tl_pcs[tl_code.len() - 3])?;
    let try_loop_spec = make_method(
        &mut pool,
        "tryLoopSpec",
        "(I)I",
        MethodAccessFlags::PUBLIC,
        tl_code,
        vec![ExceptionTableEntry {
            range_pc: 0..tl_catch_pc,
            handler_pc: tl_catch_pc,
            catch_type: exc_class,
        }],
    )?;

    // Try/catch callee with 3 hot calls (`callee_hot_calls > 2` & `!callee_exc_table.is_empty()`)
    // Hits `precount.rs:298-312` (speculative) AND `precount.rs:1511-1517` (direct)!
    let th_code = vec![
        Instruction::Iload_1,
        Instruction::Invokestatic(m_ext),
        Instruction::Invokestatic(m_ext),
        Instruction::Invokestatic(m_ext),
        Instruction::Ireturn,
        Instruction::Pop,
        Instruction::Iconst_0,
        Instruction::Ireturn,
    ];
    let th_pcs: Vec<usize> = Instruction::with_offsets(&th_code)
        .map(|(p, _)| p)
        .collect();
    let th_catch_pc = u16::try_from(th_pcs[5])?;
    let try_heavy = make_method(
        &mut pool,
        "tryHeavy",
        "(I)I",
        MethodAccessFlags::PUBLIC,
        th_code,
        vec![ExceptionTableEntry {
            range_pc: 0..th_catch_pc,
            handler_pc: th_catch_pc,
            catch_type: exc_class,
        }],
    )?;

    // Small loop-free leaf (hits `precount.rs:366-369` `callee_keeps_bundled_leaf`!)
    let small_leaf = make_method(
        &mut pool,
        "smallLeaf",
        "(I)I",
        MethodAccessFlags::PUBLIC,
        vec![
            Instruction::Iload_1,
            Instruction::Iconst_2,
            Instruction::Iadd,
            Instruction::Iconst_3,
            Instruction::Imul,
            Instruction::Ireturn,
        ],
        Vec::new(),
    )?;

    // Callee making 10 hot uninlined calls -> triggers `reject_for_wasm_call_ic` inside loop-free
    // bundled callee (`precount.rs:515-519` + rollback + `try_bundle` at `548-561`!)
    let mut ten_code = vec![Instruction::Iload_1];
    for _ in 0..10 {
        ten_code.push(Instruction::Invokestatic(m_ext));
    }
    ten_code.push(Instruction::Ireturn);
    let ten_calls = make_method(
        &mut pool,
        "tenCalls",
        "(I)I",
        MethodAccessFlags::PUBLIC,
        ten_code,
        Vec::new(),
    )?;

    // Bundled callee (`SYNCHRONIZED` so root bundles it -> compiled with `is_bundled_callee == true`
    // and `!root_has_loop`!): calls `tryHeavy` (speculative + direct), `smallLeaf` (speculative),
    // `tenCalls` (speculative -> rollback + bundle!).
    let bundled_caller = make_method(
        &mut pool,
        "bundledCaller",
        "(I)I",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::SYNCHRONIZED,
        vec![
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Invokevirtual(m_try_heavy), // speculative -> 298-312!
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Invokespecial(m_try_heavy), // direct -> 1511-1517!
            Instruction::Iadd,
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Invokevirtual(m_small_leaf), // speculative -> 366-369!
            Instruction::Iadd,
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Invokevirtual(m_ten_calls), // speculative -> 515-519 & 548-561!
            Instruction::Iadd,
            Instruction::Ireturn,
        ],
        Vec::new(),
    )?;

    // Non-trivial (>16 insn) direct helper with 2 hot calls -> called inside `in_partial_mega`
    // -> hits `precount.rs:1615-1635` (19 lines)!
    let mut two_hot_code = vec![Instruction::Iload_1];
    for _ in 0..8 {
        two_hot_code.push(Instruction::Iconst_1);
        two_hot_code.push(Instruction::Iadd);
    }
    two_hot_code.push(Instruction::Invokestatic(m_ext));
    two_hot_code.push(Instruction::Invokestatic(m_ext));
    two_hot_code.push(Instruction::Ireturn);
    let two_hot_calls = make_method(
        &mut pool,
        "twoHotCalls",
        "(I)I",
        MethodAccessFlags::PUBLIC,
        two_hot_code,
        Vec::new(),
    )?;

    // Partial-mega target calling `twoHotCalls` directly -> hits `precount.rs:1615-1635`!
    let mega_arm_two = make_method(
        &mut pool,
        "megaArmTwo",
        "(I)I",
        MethodAccessFlags::PUBLIC,
        vec![
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Invokespecial(m_two_hot_calls),
            Instruction::Ireturn,
        ],
        Vec::new(),
    )?;

    // Partial-mega target with 1 uninlined call -> hits `is_partial_mega && state.call_count > saved_state.call_count`
    // -> rollback + `try_bundle` (`precount.rs:548-561`)!
    let mega_arm_call = make_method(
        &mut pool,
        "megaArmCall",
        "(I)I",
        MethodAccessFlags::PUBLIC,
        vec![
            Instruction::Iload_1,
            Instruction::Invokestatic(m_ext),
            Instruction::Ireturn,
        ],
        Vec::new(),
    )?;

    // Deep loop-free chain on wasm32: rootNoLoop (depth 0) -> d1 (depth 1) -> d2 (depth 2) -> loop12 (>=12 hot insns loop!)
    // Hits `precount.rs:1566-1571`!
    let mut cb_l12 = CodeBuilder::new();
    let l12_top = cb_l12.label();
    let l12_done = cb_l12.label();
    cb_l12.emit(Instruction::Iconst_0);
    cb_l12.emit(Instruction::Istore_2);
    cb_l12.bind(l12_top);
    cb_l12.emit(Instruction::Iload_1);
    cb_l12.branch(Instruction::Ifle(0), l12_done);
    cb_l12.emit(Instruction::Iload_2);
    cb_l12.emit(Instruction::Iload_1);
    cb_l12.emit(Instruction::Iadd);
    cb_l12.emit(Instruction::Iconst_1);
    cb_l12.emit(Instruction::Iadd);
    cb_l12.emit(Instruction::Iconst_2);
    cb_l12.emit(Instruction::Ixor);
    cb_l12.emit(Instruction::Istore_2);
    cb_l12.emit(Instruction::Iinc(1, -1));
    cb_l12.branch(Instruction::Goto(0), l12_top);
    cb_l12.bind(l12_done);
    cb_l12.emit(Instruction::Iload_2);
    cb_l12.emit(Instruction::Ireturn);
    let loop12 = make_method(
        &mut pool,
        "loop12",
        "(I)I",
        MethodAccessFlags::PUBLIC,
        cb_l12.finish(),
        Vec::new(),
    )?;
    let d2 = make_method(
        &mut pool,
        "d2",
        "(I)I",
        MethodAccessFlags::PUBLIC,
        vec![
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Invokespecial(m_loop12),
            Instruction::Ireturn,
        ],
        Vec::new(),
    )?;
    let d1 = make_method(
        &mut pool,
        "d1",
        "(I)I",
        MethodAccessFlags::PUBLIC,
        vec![
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Invokespecial(m_d2),
            Instruction::Ireturn,
        ],
        Vec::new(),
    )?;
    let root_no_loop = make_method(
        &mut pool,
        "rootNoLoop",
        "(I)I",
        MethodAccessFlags::PUBLIC,
        vec![
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Invokespecial(m_d1),
            Instruction::Ireturn,
        ],
        Vec::new(),
    )?;

    // Main LOOPING root (`FastCompiler::has_loop(root) == true` -> `enable_bundling == true`!):
    let mut cb_root = CodeBuilder::new();
    let lr_top = cb_root.label();
    let lr_done = cb_root.label();
    cb_root.emit(Instruction::Iconst_0);
    cb_root.emit(Instruction::Istore_2);
    cb_root.bind(lr_top);
    cb_root.emit(Instruction::Iload_1);
    cb_root.branch(Instruction::Ifle(0), lr_done);
    cb_root.emit(Instruction::Iinc(1, -1));
    // Allocate BundleBox and pass to speculative bundled `syncSpec` (hits `ea.rs:485-494`!)
    cb_root.emit(Instruction::New(obj_class));
    cb_root.emit(Instruction::Dup);
    cb_root.emit(Instruction::Invokespecial(obj_init));
    cb_root.emit(Instruction::Astore_3);
    cb_root.emit(Instruction::Aload_0);
    cb_root.emit(Instruction::Aload_3);
    cb_root.emit(Instruction::Iload_1);
    cb_root.emit(Instruction::Invokevirtual(m_sync_spec));
    cb_root.emit(Instruction::Iload_2);
    cb_root.emit(Instruction::Iadd);
    cb_root.emit(Instruction::Istore_2);
    for cp in [
        m_leaf_ok,
        m_leaf_str,
        m_leaf_str_w,
        m_leaf_ref,
        m_leaf_unres,
        m_try_loop_spec,
        m_bundled_caller,
    ] {
        cb_root.emit(Instruction::Aload_0);
        cb_root.emit(Instruction::Iload_2);
        cb_root.emit(Instruction::Invokevirtual(cp));
        cb_root.emit(Instruction::Istore_2);
    }
    // Partial-megamorphic site!
    let mega_ins_idx = cb_root.insns.len() + 2;
    cb_root.emit(Instruction::Aload_0);
    cb_root.emit(Instruction::Iload_2);
    cb_root.emit(Instruction::Invokevirtual(m_mega_site));
    cb_root.emit(Instruction::Istore_2);
    cb_root.branch(Instruction::Goto(0), lr_top);
    cb_root.bind(lr_done);
    cb_root.emit(Instruction::Iload_2);
    cb_root.emit(Instruction::Ireturn);
    let root_code = cb_root.finish();
    let root_pcs: Vec<usize> = Instruction::with_offsets(&root_code)
        .map(|(p, _)| p)
        .collect();
    let mega_bci = root_pcs[mega_ins_idx];
    let root = make_method(
        &mut pool,
        "rootLoop",
        "(I)I",
        MethodAccessFlags::PUBLIC,
        root_code,
        Vec::new(),
    )?;

    let cf = ClassFile {
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: pool,
        this_class,
        methods: vec![
            root,           // 0
            leaf_ok,        // 1
            leaf_str,       // 2
            leaf_str_w,     // 3
            leaf_ref,       // 4
            leaf_unres,     // 5
            sync_spec,      // 6
            try_loop_spec,  // 7
            bundled_caller, // 8
            try_heavy,      // 9
            small_leaf,     // 10
            ten_calls,      // 11
            two_hot_calls,  // 12
            mega_arm_two,   // 13
            mega_arm_call,  // 14
            loop12,         // 15
            d2,             // 16
            d1,             // 17
            root_no_loop,   // 18
        ],
        ..Default::default()
    };

    struct LoopBundleInliner<'a> {
        cf: &'a ClassFile<'static>,
        obj_class: u16,
        fs_int: u16,
        fs_ref: u16,
        m_leaf_ok: u16,
        m_leaf_str: u16,
        m_leaf_str_w: u16,
        m_leaf_ref: u16,
        m_leaf_unres: u16,
        m_sync_spec: u16,
        m_try_loop_spec: u16,
        m_bundled_caller: u16,
        m_try_heavy: u16,
        m_small_leaf: u16,
        m_ten_calls: u16,
        m_mega_site: u16,
        m_two_hot_calls: u16,
        m_d1: u16,
        m_d2: u16,
        m_loop12: u16,
        mega_bci: usize,
    }
    impl InlineProvider for LoopBundleInliner<'_> {
        fn is_tier2(&self) -> bool {
            true
        }
        fn is_mega_specialized(&self) -> bool {
            true
        }
        fn has_bundled_mega_callee(&self) -> bool {
            true
        }
        fn is_partial_megamorphic_site(&self, _: usize, scope_id: usize, bci: usize) -> bool {
            scope_id == 0 && bci == self.mega_bci
        }
        fn is_stabilized_loop_callee(&self, _: usize, method_ptr: usize) -> bool {
            method_ptr == 0x2507
        }
        fn is_object_init_noop(&self, _: usize) -> bool {
            true
        }
        fn resolve_alloc_info(&self, _: usize, cp: u16) -> Option<ResolvedAllocInfo> {
            (cp == self.obj_class).then_some(ResolvedAllocInfo {
                type_id: 95,
                alloc_size: 16,
                is_initialized: true,
                is_finalizable: false,
                is_reference_subclass: false,
                fields: Vec::new(),
                owner: None,
            })
        }
        fn resolve_static_field(&self, _: usize, cp: u16) -> Option<ResolvedStaticField> {
            (cp == self.fs_int || cp == self.fs_ref).then_some(ResolvedStaticField {
                cell_ptr: 0x7000,
                is_volatile: false,
                is_final: false,
                constant_bits: None,
                declaring_class_ptr: 0x1000,
                owner: None,
            })
        }
        fn with_inline_callee(
            &self,
            _: usize,
            invoke_kind: u32,
            cp_index: u16,
            f: &mut InlineCalleeCallback<'_>,
        ) -> bool {
            // Direct callees (`Invokespecial` has invoke_kind == 1 or Direct dispatch for bundled_caller/d1/d2/loop12/two_hot_calls)
            let midx = if cp_index == self.m_bundled_caller {
                8
            } else if cp_index == self.m_try_heavy && invoke_kind == 1 {
                9
            } else if cp_index == self.m_two_hot_calls {
                12
            } else if cp_index == self.m_loop12 {
                15
            } else if cp_index == self.m_d2 {
                16
            } else if cp_index == self.m_d1 {
                17
            } else {
                return false;
            };
            f(
                self.cf,
                &self.cf.methods[midx],
                0x1000,
                0x2500 + midx,
                InlineCalleeKind::Direct,
                Some(Arc::new(midx)),
            );
            true
        }
        fn with_speculative_callees(
            &self,
            _: usize,
            _: usize,
            _: usize,
            _: u32,
            cp_index: u16,
            f: &mut SpeculativeCalleeCallback<'_>,
        ) -> usize {
            if cp_index == self.m_mega_site {
                f(
                    201,
                    self.cf,
                    &self.cf.methods[9],
                    0x1000,
                    0x2509,
                    Some(Arc::new(9usize)),
                );
                f(
                    202,
                    self.cf,
                    &self.cf.methods[13],
                    0x1000,
                    0x250D,
                    Some(Arc::new(13usize)),
                );
                f(
                    203,
                    self.cf,
                    &self.cf.methods[14],
                    0x1000,
                    0x250E,
                    Some(Arc::new(14usize)),
                );
                return 3;
            }
            let midx = if cp_index == self.m_leaf_ok {
                1
            } else if cp_index == self.m_leaf_str {
                2
            } else if cp_index == self.m_leaf_str_w {
                3
            } else if cp_index == self.m_leaf_ref {
                4
            } else if cp_index == self.m_leaf_unres {
                5
            } else if cp_index == self.m_sync_spec {
                6
            } else if cp_index == self.m_try_loop_spec {
                7
            } else if cp_index == self.m_try_heavy {
                9
            } else if cp_index == self.m_small_leaf {
                10
            } else if cp_index == self.m_ten_calls {
                11
            } else {
                return 0;
            };
            f(
                100 + midx as u32,
                self.cf,
                &self.cf.methods[midx],
                0x1000,
                0x2500 + midx,
                Some(Arc::new(midx)),
            );
            1
        }
        fn with_bundled_callee(
            &self,
            _: usize,
            method_ptr: usize,
            f: &mut BundledCalleeCallback<'_>,
        ) -> bool {
            if let Some(midx) = method_ptr.checked_sub(0x2500)
                && let Some(m) = self.cf.methods.get(midx)
            {
                f(self.cf, m);
                return true;
            }
            false
        }
    }

    let inl = LoopBundleInliner {
        cf: &cf,
        obj_class,
        fs_int,
        fs_ref,
        m_leaf_ok,
        m_leaf_str,
        m_leaf_str_w,
        m_leaf_ref,
        m_leaf_unres,
        m_sync_spec,
        m_try_loop_spec,
        m_bundled_caller,
        m_try_heavy,
        m_small_leaf,
        m_ten_calls,
        m_mega_site,
        m_two_hot_calls,
        m_d1,
        m_d2,
        m_loop12,
        mega_bci,
    };

    let w_root = FastCompiler::compile_wasm_bytes_with_inliner(
        &cf,
        &cf.methods[0],
        0x1000,
        0x2500,
        TEST_HEAP,
        &wasm_helper_slots(),
        &inl,
        true,
    )?;
    assert_ne!(w_root.wasm_bytes, [] as [u8; 0]);

    // Compile `rootNoLoop` on wasm32 -> hits `precount.rs:1566-1571` (depth>=2 loop-free calling looping callee >=12 insns!)
    let w_noloop = FastCompiler::compile_wasm_bytes_with_inliner(
        &cf,
        &cf.methods[18],
        0x1000,
        0x2512,
        TEST_HEAP,
        &wasm_helper_slots(),
        &inl,
        true,
    )?;
    assert_ne!(w_noloop.wasm_bytes, [] as [u8; 0]);
    Ok(())
}

/// 5. Comprehensive `if_convert.rs` coverage (~80+ missed lines!):
///    - Wide local loads/stores (`Iload_w`, `Lload_w`, `Fload_2`, `Fload_3`, `Fload_w`, `Dload_w`,
///      `Aload_w`, `Istore_w`, `Lstore_w`, `Fstore_1..3`, `Fstore_w`, `Dstore_2`, `Dstore_w`, `Astore_w`)
///    - `Swap`, `Lmul`, `Lxor`, `Lushr`
///    - Conversions `I2f`, `I2d`, `L2f`, `L2d`, `F2d`, `D2f`
///    - Scalar-replaced `NoEscape` vobj with `Boolean`, `Byte`, `Char`, `Short`, `Int`, `Long`,
///      `Float`, `Double` fields written & read inside two-sided and one-sided diamonds
///    - Fused `dcmpl` + backward `iflt` with a reference live on the operand stack (`if_convert.rs:1334-1337`)!
#[test]
fn if_convert_wide_ops_conversions_swap_scalar_fields_and_fused_stack_ref() -> Result<()> {
    let compiler = FastCompiler::new()?;
    let syms = stub_symbols();

    // 5a. Wide loads/stores, Float/Double slots 1..3, Swap, Lmul/Lxor/Lushr, and I2f/I2d/L2f/L2d/F2d/D2f
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("IfConvOps")?;

        // Diamond batch 1: wide loads/stores & Fload_2/3, Fstore_1/2/3, Dstore_2, Swap
        // Signature: (IFFFDDJLjava/lang/Object;)I
        // Locals: 0=cond(I), 1=f1(F), 2=f2(F), 3=f3(F), 4-5=d1(D), 6-7=d2(D), 8-9=l1(J), 10=ref
        let mut cb = CodeBuilder::new();
        // D1: Fload_2, Fload_3, Fstore_1, Fstore_2, Fstore_3
        let d1_else = cb.label();
        let d1_join = cb.label();
        cb.emit(Instruction::Iload_0);
        cb.branch(Instruction::Ifeq(0), d1_else);
        cb.emit(Instruction::Fload_2);
        cb.emit(Instruction::Fstore_1);
        cb.emit(Instruction::Fload_3);
        cb.emit(Instruction::Fstore_2);
        cb.branch(Instruction::Goto(0), d1_join);
        cb.bind(d1_else);
        cb.emit(Instruction::Fload_3);
        cb.emit(Instruction::Fstore_1);
        cb.emit(Instruction::Fload_2);
        cb.emit(Instruction::Fstore_3);
        cb.bind(d1_join);

        // D2: Iload_w, Istore_w, Lload_w, Lstore_w, Fload_w, Fstore_w
        let d2_else = cb.label();
        let d2_join = cb.label();
        cb.emit(Instruction::Iload_0);
        cb.branch(Instruction::Ifeq(0), d2_else);
        cb.emit(Instruction::Iload_w(0));
        cb.emit(Instruction::Iconst_1);
        cb.emit(Instruction::Iadd);
        cb.emit(Instruction::Istore_w(12));
        cb.emit(Instruction::Lload_w(8));
        cb.emit(Instruction::Lstore_w(14));
        cb.emit(Instruction::Fload_w(1));
        cb.emit(Instruction::Fstore_w(16));
        cb.branch(Instruction::Goto(0), d2_join);
        cb.bind(d2_else);
        cb.emit(Instruction::Iload_w(0));
        cb.emit(Instruction::Istore_w(12));
        cb.emit(Instruction::Lload_w(8));
        cb.emit(Instruction::Lconst_1);
        cb.emit(Instruction::Ladd);
        cb.emit(Instruction::Lstore_w(14));
        cb.emit(Instruction::Fload_w(2));
        cb.emit(Instruction::Fstore_w(16));
        cb.bind(d2_join);

        // D3: Dload_w, Dstore_w, Aload_w, Astore_w, Dstore_2? (use a separate method for Dstore_2)
        let d3_else = cb.label();
        let d3_join = cb.label();
        cb.emit(Instruction::Iload_0);
        cb.branch(Instruction::Ifeq(0), d3_else);
        cb.emit(Instruction::Dload_w(4));
        cb.emit(Instruction::Dstore_w(18));
        cb.emit(Instruction::Aload_w(10));
        cb.emit(Instruction::Astore_w(20));
        cb.branch(Instruction::Goto(0), d3_join);
        cb.bind(d3_else);
        cb.emit(Instruction::Dload_w(6));
        cb.emit(Instruction::Dstore_w(18));
        cb.emit(Instruction::Aconst_null);
        cb.emit(Instruction::Astore_w(20));
        cb.bind(d3_join);

        // D4: Swap + Lmul + Lxor + Lushr!
        let d4_else = cb.label();
        let d4_join = cb.label();
        cb.emit(Instruction::Iload_0);
        cb.branch(Instruction::Ifeq(0), d4_else);
        cb.emit(Instruction::Iload_0);
        cb.emit(Instruction::Iconst_5);
        cb.emit(Instruction::Swap);
        cb.emit(Instruction::Isub);
        cb.emit(Instruction::Istore(12));
        cb.emit(Instruction::Lload(8));
        cb.emit(Instruction::Lload(14));
        cb.emit(Instruction::Lmul);
        cb.emit(Instruction::Lload(8));
        cb.emit(Instruction::Lxor);
        cb.emit(Instruction::Iconst_1);
        cb.emit(Instruction::Lushr);
        cb.emit(Instruction::Lstore(14));
        cb.branch(Instruction::Goto(0), d4_join);
        cb.bind(d4_else);
        cb.emit(Instruction::Iconst_3);
        cb.emit(Instruction::Istore(12));
        cb.emit(Instruction::Lload(8));
        cb.emit(Instruction::Lstore(14));
        cb.bind(d4_join);

        // D5: I2f, I2d, L2f, L2d, F2d, D2f!
        let d5_else = cb.label();
        let d5_join = cb.label();
        cb.emit(Instruction::Iload_0);
        cb.branch(Instruction::Ifeq(0), d5_else);
        cb.emit(Instruction::Iload_0);
        cb.emit(Instruction::I2f);
        cb.emit(Instruction::F2d);
        cb.emit(Instruction::D2f);
        cb.emit(Instruction::Fstore(16));
        cb.emit(Instruction::Iload_0);
        cb.emit(Instruction::I2d);
        cb.emit(Instruction::Dstore(18));
        cb.branch(Instruction::Goto(0), d5_join);
        cb.bind(d5_else);
        cb.emit(Instruction::Lload(8));
        cb.emit(Instruction::L2f);
        cb.emit(Instruction::Fstore(16));
        cb.emit(Instruction::Lload(8));
        cb.emit(Instruction::L2d);
        cb.emit(Instruction::Dstore(18));
        cb.bind(d5_join);

        // D6: One-sided `if (cond != 0)` modifying Long, Float, Ref (hits lines 1101, 1102, 1104, 1118!)
        let d6_skip = cb.label();
        cb.emit(Instruction::Iload_0);
        cb.branch(Instruction::Ifeq(0), d6_skip);
        cb.emit(Instruction::Lconst_1);
        cb.emit(Instruction::Lstore(14));
        cb.emit(Instruction::Fconst_2);
        cb.emit(Instruction::Fstore(16));
        cb.emit(Instruction::Aload(10));
        cb.emit(Instruction::Astore(20));
        cb.bind(d6_skip);

        cb.emit(Instruction::Iload(12));
        cb.emit(Instruction::Lload(14));
        cb.emit(Instruction::L2i);
        cb.emit(Instruction::Iadd);
        cb.emit(Instruction::Fload(16));
        cb.emit(Instruction::F2i);
        cb.emit(Instruction::Iadd);
        cb.emit(Instruction::Dload(18));
        cb.emit(Instruction::D2i);
        cb.emit(Instruction::Iadd);
        cb.emit(Instruction::Ireturn);

        let m_ops = make_method(
            &mut pool,
            "ops",
            "(IFFFDDJLjava/lang/Object;)I",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            cb.finish(),
            Vec::new(),
        )?;

        // Separate tiny method for `Dstore_2` AND fused `dcmpl + iflt(backedge)` with ref on stack (`1334-1337`)!
        // Signature: (ILjava/lang/Object;D)Ljava/lang/Object; (0=cond, 1=obj, 2-3=d)
        let mut cb2 = CodeBuilder::new();
        let l2_skip = cb2.label();
        cb2.emit(Instruction::Iload_0);
        cb2.branch(Instruction::Ifeq(0), l2_skip);
        cb2.emit(Instruction::Dconst_1);
        cb2.emit(Instruction::Dstore_2);
        cb2.bind(l2_skip);
        // Push ref on stack, loop with `dcmpl + iflt` backedge keeping ref on operand stack!
        let l2_loop = cb2.label();
        cb2.emit(Instruction::Aload_1);
        cb2.bind(l2_loop);
        cb2.emit(Instruction::Dload_2);
        cb2.emit(Instruction::Dconst_1);
        cb2.emit(Instruction::Dadd);
        cb2.emit(Instruction::Dstore_2);
        cb2.emit(Instruction::Dload_2);
        cb2.emit(Instruction::Dconst_1);
        cb2.emit(Instruction::Dcmpl);
        cb2.branch(Instruction::Iflt(0), l2_loop);
        cb2.emit(Instruction::Areturn);
        let m_d2_loop = make_method(
            &mut pool,
            "d2AndFusedBackedge",
            "(ILjava/lang/Object;D)Ljava/lang/Object;",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            cb2.finish(),
            Vec::new(),
        )?;

        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![m_ops, m_d2_loop],
            ..Default::default()
        };
        let f_ops = compiler.compile_with_inliner(
            &cf,
            &cf.methods[0],
            0x1000,
            0x2600,
            TEST_HEAP,
            &syms,
            &NoInline,
        )?;
        assert!(f_ops.code_bytes() > 0);
        let flag = 0u8;
        let mut ctx = test_jit_context(&flag);
        // SAFETY: `ctx` is initialized and args match `(IFFFDDJLjava/lang/Object;)I`.
        let r1 = unsafe {
            f_ops.call_raw(
                &raw mut ctx,
                &[
                    1,
                    u64::from(1.0f32.to_bits()),
                    u64::from(2.0f32.to_bits()),
                    u64::from(3.0f32.to_bits()),
                    4.0f64.to_bits(),
                    5.0f64.to_bits(),
                    10,
                    0,
                ],
            )
        };
        // SAFETY: `ctx` is initialized and args match `(IFFFDDJLjava/lang/Object;)I`.
        let r0 = unsafe {
            f_ops.call_raw(
                &raw mut ctx,
                &[
                    0,
                    u64::from(1.0f32.to_bits()),
                    u64::from(2.0f32.to_bits()),
                    u64::from(3.0f32.to_bits()),
                    4.0f64.to_bits(),
                    5.0f64.to_bits(),
                    10,
                    0,
                ],
            )
        };
        assert_ne!(r1 as i32, r0 as i32);

        let f_d2 = compiler.compile_with_inliner(
            &cf,
            &cf.methods[1],
            0x1000,
            0x2601,
            TEST_HEAP,
            &syms,
            &NoInline,
        )?;
        assert!(f_d2.code_bytes() > 0);
    }

    // 5b. Scalar-replaced `NoEscape` object with Boolean, Byte, Char, Short, Long, Float, Double fields
    //     written & read inside two-sided and one-sided if-converted diamonds (`if_convert.rs:182-184, 1017-1025, 1153, 1160`)!
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("IfConvScalar")?;
        let box_class = pool.add_class("ScalarBox")?;
        let ctor_ref = pool.add_method_ref(box_class, "<init>", "()V")?;
        let f_z = pool.add_field_ref(box_class, "fz", "Z")?;
        let f_b = pool.add_field_ref(box_class, "fb", "B")?;
        let f_c = pool.add_field_ref(box_class, "fc", "C")?;
        let f_s = pool.add_field_ref(box_class, "fs", "S")?;
        let f_j = pool.add_field_ref(box_class, "fj", "J")?;
        let f_f = pool.add_field_ref(box_class, "ff", "F")?;
        let f_d = pool.add_field_ref(box_class, "fd", "D")?;

        let ctor = make_method(
            &mut pool,
            "<init>",
            "()V",
            MethodAccessFlags::PUBLIC,
            vec![Instruction::Return],
            Vec::new(),
        )?;

        let mut cb = CodeBuilder::new();
        cb.emit(Instruction::New(box_class));
        cb.emit(Instruction::Dup);
        cb.emit(Instruction::Invokespecial(ctor_ref));
        cb.emit(Instruction::Astore_2);

        // Diamond A: write Boolean, Byte, Char, Short on `then` only (one-sided!) -> hits 1017, 1019-1020, 1022, 1024-1025, 1153, 1160!
        let la_skip = cb.label();
        cb.emit(Instruction::Iload_0);
        cb.branch(Instruction::Ifeq(0), la_skip);
        cb.emit(Instruction::Aload_2);
        cb.emit(Instruction::Iload_1);
        cb.emit(Instruction::Putfield(f_z));
        cb.emit(Instruction::Aload_2);
        cb.emit(Instruction::Iload_1);
        cb.emit(Instruction::Putfield(f_b));
        cb.emit(Instruction::Aload_2);
        cb.emit(Instruction::Iload_1);
        cb.emit(Instruction::Putfield(f_c));
        cb.emit(Instruction::Aload_2);
        cb.emit(Instruction::Iload_1);
        cb.emit(Instruction::Putfield(f_s));
        cb.bind(la_skip);

        // Diamond B: two-sided write + read of Long, Float, Double fields -> hits 182, 183, 184!
        let lb_else = cb.label();
        let lb_join = cb.label();
        cb.emit(Instruction::Iload_0);
        cb.branch(Instruction::Ifeq(0), lb_else);
        cb.emit(Instruction::Aload_2);
        cb.emit(Instruction::Lconst_1);
        cb.emit(Instruction::Putfield(f_j));
        cb.emit(Instruction::Aload_2);
        cb.emit(Instruction::Fconst_2);
        cb.emit(Instruction::Putfield(f_f));
        cb.emit(Instruction::Aload_2);
        cb.emit(Instruction::Dconst_1);
        cb.emit(Instruction::Putfield(f_d));
        cb.branch(Instruction::Goto(0), lb_join);
        cb.bind(lb_else);
        cb.emit(Instruction::Aload_2);
        cb.emit(Instruction::Aload_2);
        cb.emit(Instruction::Getfield(f_j));
        cb.emit(Instruction::Lconst_1);
        cb.emit(Instruction::Ladd);
        cb.emit(Instruction::Putfield(f_j));
        cb.emit(Instruction::Aload_2);
        cb.emit(Instruction::Fconst_1);
        cb.emit(Instruction::Putfield(f_f));
        cb.bind(lb_join);

        // Sum all fields so nothing is DCE'd
        cb.emit(Instruction::Aload_2);
        cb.emit(Instruction::Getfield(f_z));
        cb.emit(Instruction::Aload_2);
        cb.emit(Instruction::Getfield(f_b));
        cb.emit(Instruction::Iadd);
        cb.emit(Instruction::Aload_2);
        cb.emit(Instruction::Getfield(f_c));
        cb.emit(Instruction::Iadd);
        cb.emit(Instruction::Aload_2);
        cb.emit(Instruction::Getfield(f_s));
        cb.emit(Instruction::Iadd);
        cb.emit(Instruction::Aload_2);
        cb.emit(Instruction::Getfield(f_j));
        cb.emit(Instruction::L2i);
        cb.emit(Instruction::Iadd);
        cb.emit(Instruction::Aload_2);
        cb.emit(Instruction::Getfield(f_f));
        cb.emit(Instruction::F2i);
        cb.emit(Instruction::Iadd);
        cb.emit(Instruction::Aload_2);
        cb.emit(Instruction::Getfield(f_d));
        cb.emit(Instruction::D2i);
        cb.emit(Instruction::Iadd);
        cb.emit(Instruction::Ireturn);

        let drive = make_method(
            &mut pool,
            "drive",
            "(II)I",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            cb.finish(),
            Vec::new(),
        )?;
        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![drive, ctor],
            ..Default::default()
        };
        struct ScalarInl<'a> {
            cf: &'a ClassFile<'static>,
            box_class: u16,
            ctor_ref: u16,
            fields: [(u16, u32, FastFieldKind); 7],
        }
        impl InlineProvider for ScalarInl<'_> {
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
                if cp_index == self.ctor_ref {
                    f(
                        self.cf,
                        &self.cf.methods[1],
                        0x1000,
                        0x2611,
                        InlineCalleeKind::Direct,
                        None,
                    );
                    true
                } else {
                    false
                }
            }
            fn resolve_alloc_info(&self, _: usize, cp: u16) -> Option<ResolvedAllocInfo> {
                (cp == self.box_class).then(|| ResolvedAllocInfo {
                    type_id: 92,
                    alloc_size: 64,
                    is_initialized: true,
                    is_finalizable: false,
                    is_reference_subclass: false,
                    fields: self
                        .fields
                        .iter()
                        .map(|&(_, off, kind)| ResolvedFieldLayout {
                            byte_offset: off,
                            kind,
                            is_volatile: false,
                        })
                        .collect(),
                    owner: None,
                })
            }
            fn resolve_instance_field(&self, _: usize, cp: u16) -> Option<ResolvedInstanceField> {
                self.fields
                    .iter()
                    .find(|&&(c, _, _)| c == cp)
                    .map(|&(_, off, kind)| ResolvedInstanceField {
                        byte_offset: off,
                        field_kind: kind,
                        is_volatile: false,
                        is_final: false,
                        trust_final: false,
                        in_arena: false,
                        declaring_class_ptr: 0x1000,
                        owner: None,
                    })
            }
        }
        let inl = ScalarInl {
            cf: &cf,
            box_class,
            ctor_ref,
            fields: [
                (f_z, 16, FastFieldKind::Boolean),
                (f_b, 17, FastFieldKind::Byte),
                (f_c, 18, FastFieldKind::Char),
                (f_s, 20, FastFieldKind::Short),
                (f_j, 24, FastFieldKind::Long),
                (f_f, 32, FastFieldKind::Float),
                (f_d, 40, FastFieldKind::Double),
            ],
        };
        let func = compiler.compile_with_inliner(
            &cf,
            &cf.methods[0],
            0x1000,
            0x2610,
            TEST_HEAP,
            &syms,
            &inl,
        )?;
        assert!(func.code_bytes() > 0);
        let flag = 0u8;
        let mut ctx = test_jit_context(&flag);
        // SAFETY: `ctx` is initialized and scalar-replaced object requires no heap allocation.
        let out_t = unsafe { func.call_raw(&raw mut ctx, &[1, 300]) };
        // f_z = 300 & 1 = 0, f_b = 300 as i8 = 44, f_c = 300, f_s = 300, f_j = 1, f_f = 2, f_d = 1 -> 648
        assert_eq!(out_t as i32, 648);
        // SAFETY: `ctx` is initialized and scalar-replaced object requires no heap allocation.
        let out_f = unsafe { func.call_raw(&raw mut ctx, &[0, 300]) };
        // f_z..f_s = 0, f_j = 1, f_f = 1, f_d = 0 -> 2
        assert_eq!(out_f as i32, 2);
    }
    Ok(())
}

/// 6. `byte_array_peephole.rs`:
///    - Unverified `[B` param `StoreLe32` & `StoreLe16` (`byte_array_peephole.rs:422-435` = 13 lines + `257-258`, `265-266`)
///    - Form A `sipush 255; <arr>; iload; baload; iand` for byte 1 (`137`) + storing result in
///      local 0, local 1, local 3 (`74, 75, 77`)!
#[test]
fn byte_array_peephole_unverified_store_and_form_a_loads() -> Result<()> {
    let compiler = FastCompiler::new()?;
    let syms = stub_symbols();
    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("ByteArrPeep")?;

    // Unverified `[B` param StoreLe32 -> hits `is_store && !known_byte_array` (`422-435`!)
    let store32 = make_method(
        &mut pool,
        "store32",
        "([BII)V",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        vec![
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Iload_2,
            Instruction::I2b,
            Instruction::Bastore,
            Instruction::Iinc(1, 1),
            Instruction::Iload_2,
            Instruction::Bipush(8),
            Instruction::Ishr,
            Instruction::Istore_2,
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Iload_2,
            Instruction::I2b,
            Instruction::Bastore,
            Instruction::Iinc(1, 1),
            Instruction::Iload_2,
            Instruction::Bipush(8),
            Instruction::Ishr,
            Instruction::Istore_2,
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Iload_2,
            Instruction::I2b,
            Instruction::Bastore,
            Instruction::Iinc(1, 1),
            Instruction::Iload_2,
            Instruction::Bipush(8),
            Instruction::Ishr,
            Instruction::Istore_2,
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Iload_2,
            Instruction::I2b,
            Instruction::Bastore,
            Instruction::Return,
        ],
        Vec::new(),
    )?;

    // Unverified `[B` param StoreLe16 (breaks out of 32-bit loop at step 1 -> hits `257-258`)
    let store16 = make_method(
        &mut pool,
        "store16",
        "([BII)V",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        vec![
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Iload_2,
            Instruction::I2b,
            Instruction::Bastore,
            Instruction::Iinc(1, 1),
            Instruction::Iload_2,
            Instruction::Bipush(8),
            Instruction::Ishr,
            Instruction::Istore_2,
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Iload_2,
            Instruction::I2b,
            Instruction::Bastore,
            Instruction::Return,
        ],
        Vec::new(),
    )?;

    // Form A (`sipush 255; aload; iload; baload; iand`) for byte 0 & byte 1, storing into
    // local 0 (`Istore_0`), local 1 (`Istore_1`), and local 3 (`Istore_3`) -> hits `74, 75, 77, 137`!
    // Signature: (I[BI)I -> local 0 = res0, local 1 = arr, local 2 = idx, local 3 = res3
    let load_form_a = make_method(
        &mut pool,
        "loadFormA",
        "(I[BI)I",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        vec![
            // Store into local 0 (`Istore_0`)
            Instruction::Sipush(255),
            Instruction::Aload_1,
            Instruction::Iload_2,
            Instruction::Baload,
            Instruction::Iand,
            Instruction::Istore_0,
            Instruction::Iinc(2, 1),
            Instruction::Iload_0,
            Instruction::Sipush(255),
            Instruction::Aload_1,
            Instruction::Iload_2,
            Instruction::Baload,
            Instruction::Iand,
            Instruction::Bipush(8),
            Instruction::Ishl,
            Instruction::Ior,
            Instruction::Istore_0,
            // Store into local 3 (`Istore_3`)
            Instruction::Sipush(255),
            Instruction::Aload_1,
            Instruction::Iload_2,
            Instruction::Baload,
            Instruction::Iand,
            Instruction::Istore_3,
            Instruction::Iinc(2, 1),
            Instruction::Iload_3,
            Instruction::Sipush(255),
            Instruction::Aload_1,
            Instruction::Iload_2,
            Instruction::Baload,
            Instruction::Iand,
            Instruction::Bipush(8),
            Instruction::Ishl,
            Instruction::Ior,
            Instruction::Istore_3,
            Instruction::Iload_0,
            Instruction::Iload_3,
            Instruction::Iadd,
            Instruction::Ireturn,
        ],
        Vec::new(),
    )?;

    // Store result into local 1 (`Istore_1`): signature ([BII)I -> local 0 = arr, local 1 = res, local 2 = idx
    let load_res1 = make_method(
        &mut pool,
        "loadRes1",
        "([BII)I",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        vec![
            Instruction::Sipush(255),
            Instruction::Aload_0,
            Instruction::Iload_2,
            Instruction::Baload,
            Instruction::Iand,
            Instruction::Istore_1,
            Instruction::Iinc(2, 1),
            Instruction::Iload_1,
            Instruction::Sipush(255),
            Instruction::Aload_0,
            Instruction::Iload_2,
            Instruction::Baload,
            Instruction::Iand,
            Instruction::Bipush(8),
            Instruction::Ishl,
            Instruction::Ior,
            Instruction::Istore_1,
            Instruction::Iload_1,
            Instruction::Ireturn,
        ],
        Vec::new(),
    )?;

    let cf = ClassFile {
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: pool,
        this_class,
        methods: vec![store32, store16, load_form_a, load_res1],
        ..Default::default()
    };
    for (idx, m) in cf.methods.iter().enumerate() {
        let f = compiler.compile_with_inliner(
            &cf,
            m,
            0x1000,
            0x2700 + idx,
            TEST_HEAP,
            &syms,
            &NoInline,
        )?;
        assert!(f.code_bytes() > 0);
    }
    Ok(())
}

/// 7. `versioned_loop.rs` (hoisted Byte/Char/Short/Long/Float/Double fields, step=2 aligned bound,
///    ref on stack across loop + early exit), `loop_opt.rs` (boolean[] SIMD fill + local 0..3 / `1+iv`),
///    and `loop_rce.rs` (`<init>`/`<clinit>` final field, `Lstore_w`/`Dstore_w`, `i+i` & `i-i` affine)!
#[test]
fn versioned_loop_all_field_kinds_stride_loop_opt_and_loop_rce() -> Result<()> {
    let compiler = FastCompiler::new()?;
    let syms = stub_symbols();
    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("LoopAllKinds")?;
    let f_b = pool.add_field_ref(this_class, "fb", "B")?;
    let f_c = pool.add_field_ref(this_class, "fc", "C")?;
    let f_s = pool.add_field_ref(this_class, "fs", "S")?;
    let f_j = pool.add_field_ref(this_class, "fj", "J")?;
    let f_f = pool.add_field_ref(this_class, "ff", "F")?;
    let f_d = pool.add_field_ref(this_class, "fd", "D")?;
    let f_fin = pool.add_field_ref(this_class, "fin", "I")?;

    // 7a. Versioned loop hoisting Byte, Char, Short, Long, Float, Double fields + step=2 with `a[i+1]`!
    //     Signature: ([II)I (0=this, 1=arr, 2=n, 3=i, 4=acc)
    let mut cb = CodeBuilder::new();
    let l_top = cb.label();
    let l_done = cb.label();
    cb.emit(Instruction::Iconst_0);
    cb.emit(Instruction::Istore_3); // i = 0
    cb.emit(Instruction::Iconst_0);
    cb.emit(Instruction::Istore(4)); // acc = 0
    cb.bind(l_top);
    cb.emit(Instruction::Iload_3);
    cb.emit(Instruction::Iload_2);
    cb.branch(Instruction::If_icmpge(0), l_done);
    cb.emit(Instruction::Iload(4));
    cb.emit(Instruction::Aload_1);
    cb.emit(Instruction::Iload_3);
    cb.emit(Instruction::Iconst_1);
    cb.emit(Instruction::Iadd);
    cb.emit(Instruction::Iaload);
    cb.emit(Instruction::Iadd);
    cb.emit(Instruction::Aload_0);
    cb.emit(Instruction::Getfield(f_b));
    cb.emit(Instruction::Iadd);
    cb.emit(Instruction::Aload_0);
    cb.emit(Instruction::Getfield(f_c));
    cb.emit(Instruction::Iadd);
    cb.emit(Instruction::Aload_0);
    cb.emit(Instruction::Getfield(f_s));
    cb.emit(Instruction::Iadd);
    cb.emit(Instruction::Aload_0);
    cb.emit(Instruction::Getfield(f_j));
    cb.emit(Instruction::L2i);
    cb.emit(Instruction::Iadd);
    cb.emit(Instruction::Aload_0);
    cb.emit(Instruction::Getfield(f_f));
    cb.emit(Instruction::F2i);
    cb.emit(Instruction::Iadd);
    cb.emit(Instruction::Aload_0);
    cb.emit(Instruction::Getfield(f_d));
    cb.emit(Instruction::D2i);
    cb.emit(Instruction::Iadd);
    cb.emit(Instruction::Istore(4));
    cb.emit(Instruction::Iinc(3, 2)); // power-of-2 stride > 1 -> hits `versioned_loop.rs:201-203`!
    cb.branch(Instruction::Goto(0), l_top);
    cb.bind(l_done);
    cb.emit(Instruction::Iload(4));
    cb.emit(Instruction::Ireturn);
    let m_vl_fields = make_method(
        &mut pool,
        "vlFieldsStride",
        "([II)I",
        MethodAccessFlags::PUBLIC,
        cb.finish(),
        Vec::new(),
    )?;

    // 7b. Versioned loop with early-return block INSIDE `start_ins_idx..end_ins_idx` + ref on stack
    //     (`versioned_loop.rs:561-562, 586-589, 673-677`)!
    let mut cb_early = CodeBuilder::new();
    let le_top = cb_early.label();
    let le_cont = cb_early.label();
    let le_exit = cb_early.label();
    cb_early.emit(Instruction::Iconst_0);
    cb_early.emit(Instruction::Istore_2);
    cb_early.emit(Instruction::Aload_0); // ref kept on stack across header!
    cb_early.bind(le_top);
    cb_early.emit(Instruction::Iload_2);
    cb_early.emit(Instruction::Iload_1);
    cb_early.branch(Instruction::If_icmpge(0), le_exit);
    cb_early.emit(Instruction::Aload_0);
    cb_early.emit(Instruction::Iload_2);
    cb_early.emit(Instruction::Iaload);
    cb_early.branch(Instruction::Ifeq(0), le_cont);
    cb_early.emit(Instruction::Pop);
    cb_early.emit(Instruction::Iconst_1);
    cb_early.emit(Instruction::Ireturn);
    cb_early.bind(le_cont);
    cb_early.emit(Instruction::Iinc(2, 1));
    cb_early.branch(Instruction::Goto(0), le_top);
    cb_early.bind(le_exit);
    cb_early.emit(Instruction::Pop);
    cb_early.emit(Instruction::Iconst_0);
    cb_early.emit(Instruction::Ireturn);
    let m_vl_early = make_method(
        &mut pool,
        "vlEarlyStackRef",
        "([II)I",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        cb_early.finish(),
        Vec::new(),
    )?;

    // 7c. `boolean[]` SIMD fill loop (`loop_opt.rs:840-842`) + `1 + iv` increment & `Istore_0`, `Aload_3` (`loop_opt.rs:117, 156, 165, 250`)!
    let mut cb_bfill = CodeBuilder::new();
    let lb_top = cb_bfill.label();
    let lb_done = cb_bfill.label();
    // Signature: (II)I -> local 0=i, local 1=n, local 2=val, local 3=arr
    cb_bfill.emit(Instruction::Iload_1);
    cb_bfill.emit(Instruction::Newarray(ArrayType::Boolean));
    cb_bfill.emit(Instruction::Astore_3);
    cb_bfill.emit(Instruction::Iconst_1);
    cb_bfill.emit(Instruction::Istore_2);
    cb_bfill.emit(Instruction::Iconst_0);
    cb_bfill.emit(Instruction::Istore_0);
    cb_bfill.bind(lb_top);
    cb_bfill.emit(Instruction::Iload_0);
    cb_bfill.emit(Instruction::Iload_1);
    cb_bfill.branch(Instruction::If_icmpge(0), lb_done);
    cb_bfill.emit(Instruction::Aload_3);
    cb_bfill.emit(Instruction::Iload_0);
    cb_bfill.emit(Instruction::Iload_2);
    cb_bfill.emit(Instruction::Bastore);
    cb_bfill.emit(Instruction::Iconst_1);
    cb_bfill.emit(Instruction::Iload_0);
    cb_bfill.emit(Instruction::Iadd);
    cb_bfill.emit(Instruction::Istore_0); // `1 + iv` stored via `Istore_0`!
    cb_bfill.branch(Instruction::Goto(0), lb_top);
    cb_bfill.bind(lb_done);
    cb_bfill.emit(Instruction::Iload_0);
    cb_bfill.emit(Instruction::Ireturn);
    let m_bool_fill = make_method(
        &mut pool,
        "boolFill",
        "(II)I",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        cb_bfill.finish(),
        Vec::new(),
    )?;

    // 7d. `<init>` and `<clinit>` with loops reading a `final` field (`loop_rce.rs:489-490, 582-583`),
    //     plus `Lstore_w`, `Dstore_w` (`678`), and `i + i` & `i - i` affine array indexing (`917, 922`)!
    let mut cb_init = CodeBuilder::new();
    let li_top = cb_init.label();
    let li_done = cb_init.label();
    cb_init.emit(Instruction::Iconst_0);
    cb_init.emit(Instruction::Istore_3);
    cb_init.bind(li_top);
    cb_init.emit(Instruction::Iload_3);
    cb_init.emit(Instruction::Iload_2);
    cb_init.branch(Instruction::If_icmpge(0), li_done);
    cb_init.emit(Instruction::Aload_0);
    cb_init.emit(Instruction::Getfield(f_fin));
    cb_init.emit(Instruction::Pop);
    cb_init.emit(Instruction::Aload_1);
    cb_init.emit(Instruction::Iload_3);
    cb_init.emit(Instruction::Iload_3);
    cb_init.emit(Instruction::Iadd); // i + i -> hits `loop_rce.rs:922`!
    cb_init.emit(Instruction::Iaload);
    cb_init.emit(Instruction::Pop);
    cb_init.emit(Instruction::Aload_1);
    cb_init.emit(Instruction::Iload_3);
    cb_init.emit(Instruction::Iload_3);
    cb_init.emit(Instruction::Isub); // i - i -> hits `loop_rce.rs:917`!
    cb_init.emit(Instruction::Iaload);
    cb_init.emit(Instruction::Pop);
    cb_init.emit(Instruction::Lconst_1);
    cb_init.emit(Instruction::Lstore_w(4));
    cb_init.emit(Instruction::Dconst_1);
    cb_init.emit(Instruction::Dstore_w(6));
    cb_init.emit(Instruction::Iinc(3, 1));
    cb_init.branch(Instruction::Goto(0), li_top);
    cb_init.bind(li_done);
    cb_init.emit(Instruction::Return);
    let m_init = make_method(
        &mut pool,
        "<init>",
        "([II)V",
        MethodAccessFlags::PUBLIC,
        cb_init.finish(),
        Vec::new(),
    )?;

    let mut cb_clinit = CodeBuilder::new();
    let lc_top = cb_clinit.label();
    let lc_done = cb_clinit.label();
    cb_clinit.emit(Instruction::Iconst_0);
    cb_clinit.emit(Instruction::Istore_0);
    cb_clinit.bind(lc_top);
    cb_clinit.emit(Instruction::Iload_0);
    cb_clinit.emit(Instruction::Bipush(10));
    cb_clinit.branch(Instruction::If_icmpge(0), lc_done);
    cb_clinit.emit(Instruction::Iinc(0, 1));
    cb_clinit.branch(Instruction::Goto(0), lc_top);
    cb_clinit.bind(lc_done);
    cb_clinit.emit(Instruction::Return);
    let m_clinit = make_method(
        &mut pool,
        "<clinit>",
        "()V",
        MethodAccessFlags::STATIC,
        cb_clinit.finish(),
        Vec::new(),
    )?;

    let cf = ClassFile {
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: pool,
        this_class,
        methods: vec![m_vl_fields, m_vl_early, m_bool_fill, m_init, m_clinit],
        ..Default::default()
    };
    struct LoopFieldInl {
        fields: [(u16, u32, FastFieldKind, bool); 7],
    }
    impl InlineProvider for LoopFieldInl {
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
        fn resolve_instance_field(&self, _: usize, cp: u16) -> Option<ResolvedInstanceField> {
            self.fields
                .iter()
                .find(|&&(c, _, _, _)| c == cp)
                .map(|&(_, off, kind, is_final)| ResolvedInstanceField {
                    byte_offset: off,
                    field_kind: kind,
                    is_volatile: false,
                    is_final,
                    trust_final: is_final,
                    in_arena: false,
                    declaring_class_ptr: 0x1000,
                    owner: None,
                })
        }
    }
    let inl = LoopFieldInl {
        fields: [
            (f_b, 16, FastFieldKind::Byte, true),
            (f_c, 18, FastFieldKind::Char, true),
            (f_s, 20, FastFieldKind::Short, true),
            (f_j, 24, FastFieldKind::Long, true),
            (f_f, 32, FastFieldKind::Float, true),
            (f_d, 40, FastFieldKind::Double, true),
            (f_fin, 48, FastFieldKind::Int, true),
        ],
    };
    for (idx, m) in cf.methods.iter().enumerate() {
        let f =
            compiler.compile_with_inliner(&cf, m, 0x1000, 0x2800 + idx, TEST_HEAP, &syms, &inl)?;
        assert!(f.code_bytes() > 0);
    }
    Ok(())
}

/// 8. Direct `FastIcTable` coverage for `POLYMORPHIC_FAST` and `MEGAMORPHIC` `replace_target_addr`
///    and `invalidate_target_addr` (`ic_table.rs:1573-1634`, `1436-1523`).
#[test]
fn ic_table_polymorphic_and_megamorphic_replace_and_invalidate() {
    let table = FastIcTable::new(0, 0, 0, 0, 2, 0, Vec::new());
    assert!(table.calls.len() > 1);
    let ic0 = &table.calls[0];
    let ic1 = &table.calls[1];
    let owner_a: Arc<dyn std::any::Any + Send + Sync> = Arc::new(1u32);
    let owner_b: Arc<dyn std::any::Any + Send + Sync> = Arc::new(2u32);
    let owner_new: Arc<dyn std::any::Any + Send + Sync> = Arc::new(3u32);

    // Promote ic0 to POLYMORPHIC_FAST (2 distinct targets)
    let _ = table.try_populate_call(
        ic0,
        0,
        CallIcTarget::PolymorphicFast {
            expected_type_id: 10,
            fn_ptr: 0xAAAA,
            owner: Arc::clone(&owner_a),
        },
    );
    let _ = table.try_populate_call(
        ic0,
        0,
        CallIcTarget::PolymorphicFast {
            expected_type_id: 20,
            fn_ptr: 0xBBBB,
            owner: Arc::clone(&owner_b),
        },
    );
    assert_eq!(ic0.state.load(Ordering::Acquire), CallIc::POLYMORPHIC_FAST);

    // Promote ic1 to MEGAMORPHIC (> PIC_ENTRIES distinct targets)
    for k in 0..8u32 {
        let _ = table.try_populate_call(
            ic1,
            0,
            CallIcTarget::PolymorphicFast {
                expected_type_id: 100 + k,
                fn_ptr: 0xAAAA + (k as usize) * 0x10,
                owner: Arc::clone(&owner_a),
            },
        );
    }
    assert_eq!(ic1.state.load(Ordering::Acquire), CallIc::MEGAMORPHIC);
    assert!(table.references_target_addr(0xAAAA));

    // Replace target 0xAAAA -> 0xCCCC across BOTH polymorphic and megamorphic sites!
    table.replace_target_addr(0xAAAA, 0xCCCC, &owner_new);
    assert!(table.references_target_addr(0xCCCC));
    // Replacing non-existent address returns cleanly
    table.replace_target_addr(0xDEAD, 0xEEEE, &owner_new);
    table.replace_target_addr(0, 0xEEEE, &owner_new);

    // Invalidate target 0xCCCC across BOTH polymorphic and megamorphic sites!
    table.invalidate_target_addr(0xCCCC);
    assert!(!table.references_target_addr(0xCCCC));
    // Invalidate remaining target in polymorphic ic0
    table.invalidate_target_addr(0xBBBB);
    assert!(!table.references_target_addr(0xBBBB));
}

/// 9. Wasm32 `try { helper(); indy_ctor(); indy_dir(); } catch (java/lang/Exception)` so
///    `outer_caught_builtins == 0b111` and `child_lazy_caught == 0` -> hits ALL 46 lines of
///    `pipeline.rs:1704-1725`, `calls.rs:1072-1079, 1341-1348`, `emit_ctx.rs:770-776, 800-806`,
///    PLUS scalar-replaced indy `Construct` with Long/Float/Double fields (`calls.rs:808-811`),
///    PLUS `indy_dir` returning a known-fact ref with no `exit_facts` (`calls.rs:1393-1395`).
#[test]
fn wasm_lazy_npe_aioobe_catch_exception_and_scalar_indy_wide_fields() -> Result<()> {
    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("LazyCatchAll")?;
    let exc_class = pool.add_class("java/lang/Exception")?;
    let box_class = pool.add_class("WideBox")?;
    let f_arr = pool.add_field_ref(box_class, "arr", "[I")?;
    let f_val = pool.add_field_ref(box_class, "val", "I")?;
    let f_j = pool.add_field_ref(box_class, "fj", "J")?;
    let f_f = pool.add_field_ref(box_class, "ff", "F")?;
    let f_d = pool.add_field_ref(box_class, "fd", "D")?;
    let m_helper = pool.add_method_ref(this_class, "helper", "(LWideBox;[II)I")?;
    let m_ext = pool.add_method_ref(this_class, "extSink", "()V")?;
    let indy_ctor_cp = pool.add_invoke_dynamic(0, "mk", "(LWideBox;[II)LWideBox;")?;
    let indy_dir_cp = pool.add_invoke_dynamic(1, "go", "(LWideBox;[II)I")?;
    let indy_ret_obj_cp = pool.add_invoke_dynamic(2, "mkObj", "(LWideBox;)Ljava/lang/Object;")?;

    // Helper: nullable getfield (NPE) + iaload (AIOOBE)
    let helper = make_method(
        &mut pool,
        "helper",
        "(LWideBox;[II)I",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        vec![
            Instruction::Aload_0,
            Instruction::Getfield(f_val),
            Instruction::Aload_1,
            Instruction::Iload_2,
            Instruction::Iaload,
            Instruction::Iadd,
            Instruction::Ireturn,
        ],
        Vec::new(),
    )?;

    // Scalar-replaced indy ctor: initializes WideBox (including Long/Float/Double defaults!) +
    // does nullable getfield on arg1 (NPE) + iaload on arg2 (AIOOBE)!
    let ctor_m = make_method(
        &mut pool,
        "<init>",
        "(LWideBox;[II)V",
        MethodAccessFlags::PUBLIC,
        vec![
            Instruction::Aload_0,
            Instruction::Aload_2,
            Instruction::Putfield(f_arr),
            Instruction::Aload_1,
            Instruction::Getfield(f_val),
            Instruction::Aload_2,
            Instruction::Iload_3,
            Instruction::Iaload,
            Instruction::Iadd,
            Instruction::Pop,
            Instruction::Return,
        ],
        Vec::new(),
    )?;

    // Indy direct target: nullable getfield (NPE) + iaload (AIOOBE)
    let dir_m = make_method(
        &mut pool,
        "goDirect",
        "(LWideBox;[II)I",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        vec![
            Instruction::Aload_0,
            Instruction::Getfield(f_val),
            Instruction::Aload_1,
            Instruction::Iload_2,
            Instruction::Iaload,
            Instruction::Iadd,
            Instruction::Ireturn,
        ],
        Vec::new(),
    )?;

    // Indy direct target returning a fresh `newarray int` after a call (so `exit_facts` is None
    // while `ret_val_fact` is Some, hitting `calls.rs:1393-1395`!)
    let dir_ret_obj = make_method(
        &mut pool,
        "mkObj",
        "(LWideBox;)Ljava/lang/Object;",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        vec![
            Instruction::Invokestatic(m_ext),
            Instruction::Iconst_4,
            Instruction::Newarray(ArrayType::Int),
            Instruction::Areturn,
        ],
        Vec::new(),
    )?;

    let root_code = vec![
        Instruction::Aload_0,
        Instruction::Aload_1,
        Instruction::Iload_2,
        Instruction::Invokestatic(m_helper),
        Instruction::Pop,
        Instruction::Aload_0,
        Instruction::Aload_1,
        Instruction::Iload_2,
        Instruction::Invokedynamic(indy_ctor_cp),
        Instruction::Pop, // does not escape -> scalar-replaced with Long/Float/Double fields!
        Instruction::Aload_0,
        Instruction::Aload_1,
        Instruction::Iload_2,
        Instruction::Invokedynamic(indy_dir_cp),
        Instruction::Pop,
        Instruction::Aload_0,
        Instruction::Invokedynamic(indy_ret_obj_cp),
        Instruction::Pop,
        Instruction::Iconst_0,
        Instruction::Ireturn,
        // catch (Exception)
        Instruction::Pop,
        Instruction::Iconst_m1,
        Instruction::Ireturn,
    ];
    let pcs: Vec<usize> = Instruction::with_offsets(&root_code)
        .map(|(p, _)| p)
        .collect();
    let handler_pc = u16::try_from(pcs[root_code.len() - 3])?;
    let ctor_bci = pcs[8];
    let dir_bci = pcs[13];
    let ret_obj_bci = pcs[16];
    let root = make_method(
        &mut pool,
        "driveCatchAll",
        "(LWideBox;[II)I",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        root_code,
        vec![ExceptionTableEntry {
            range_pc: 0..handler_pc,
            handler_pc,
            catch_type: exc_class,
        }],
    )?;

    let cf = ClassFile {
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: pool,
        this_class,
        methods: vec![root, helper, ctor_m, dir_m, dir_ret_obj],
        ..Default::default()
    };

    struct CatchAllInl<'a> {
        cf: &'a ClassFile<'static>,
        m_helper: u16,
        f_arr: u16,
        f_val: u16,
        f_j: u16,
        f_f: u16,
        f_d: u16,
        ctor_bci: usize,
        dir_bci: usize,
        ret_obj_bci: usize,
    }
    impl InlineProvider for CatchAllInl<'_> {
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
            if cp_index == self.m_helper {
                f(
                    self.cf,
                    &self.cf.methods[1],
                    0x1000,
                    0x2901,
                    InlineCalleeKind::Direct,
                    None,
                );
                true
            } else {
                false
            }
        }
        fn resolve_indy_site(&self, _: usize, _: usize, bci: usize) -> Option<ResolvedIndyTarget> {
            if bci == self.ctor_bci {
                Some(ResolvedIndyTarget::Construct {
                    alloc_info: ResolvedAllocInfo {
                        type_id: 97,
                        alloc_size: 56,
                        is_initialized: true,
                        is_finalizable: false,
                        is_reference_subclass: false,
                        fields: vec![
                            ResolvedFieldLayout {
                                byte_offset: 16,
                                kind: FastFieldKind::Reference,
                                is_volatile: false,
                            },
                            ResolvedFieldLayout {
                                byte_offset: 24,
                                kind: FastFieldKind::Int,
                                is_volatile: false,
                            },
                            ResolvedFieldLayout {
                                byte_offset: 32,
                                kind: FastFieldKind::Long,
                                is_volatile: false,
                            },
                            ResolvedFieldLayout {
                                byte_offset: 40,
                                kind: FastFieldKind::Float,
                                is_volatile: false,
                            },
                            ResolvedFieldLayout {
                                byte_offset: 48,
                                kind: FastFieldKind::Double,
                                is_volatile: false,
                            },
                        ],
                        owner: None,
                    },
                    ctor_class_ptr: 0x1000,
                    ctor_method_ptr: 0x2902,
                    owner: None,
                })
            } else if bci == self.dir_bci {
                Some(ResolvedIndyTarget::DirectCall {
                    target_class_ptr: 0x1000,
                    target_method_ptr: 0x2903,
                    has_receiver_null_check: false,
                    owner: None,
                })
            } else if bci == self.ret_obj_bci {
                Some(ResolvedIndyTarget::DirectCall {
                    target_class_ptr: 0x1000,
                    target_method_ptr: 0x2904,
                    has_receiver_null_check: false,
                    owner: None,
                })
            } else {
                None
            }
        }
        fn with_indy_ctor(
            &self,
            _: usize,
            method_ptr: usize,
            f: &mut InlineCalleeCallback<'_>,
        ) -> bool {
            if method_ptr == 0x2902 {
                f(
                    self.cf,
                    &self.cf.methods[2],
                    0x1000,
                    0x2902,
                    InlineCalleeKind::Direct,
                    None,
                );
                true
            } else {
                false
            }
        }
        fn with_indy_direct(
            &self,
            _: usize,
            method_ptr: usize,
            f: &mut InlineCalleeCallback<'_>,
        ) -> bool {
            if method_ptr == 0x2903 {
                f(
                    self.cf,
                    &self.cf.methods[3],
                    0x1000,
                    0x2903,
                    InlineCalleeKind::Direct,
                    None,
                );
                true
            } else if method_ptr == 0x2904 {
                f(
                    self.cf,
                    &self.cf.methods[4],
                    0x1000,
                    0x2904,
                    InlineCalleeKind::Direct,
                    None,
                );
                true
            } else {
                false
            }
        }
        fn resolve_instance_field(&self, _: usize, cp: u16) -> Option<ResolvedInstanceField> {
            let (off, kind) = if cp == self.f_arr {
                (16, FastFieldKind::Reference)
            } else if cp == self.f_val {
                (24, FastFieldKind::Int)
            } else if cp == self.f_j {
                (32, FastFieldKind::Long)
            } else if cp == self.f_f {
                (40, FastFieldKind::Float)
            } else if cp == self.f_d {
                (48, FastFieldKind::Double)
            } else {
                return None;
            };
            Some(ResolvedInstanceField {
                byte_offset: off,
                field_kind: kind,
                is_volatile: false,
                is_final: false,
                trust_final: false,
                in_arena: false,
                declaring_class_ptr: 0x1000,
                owner: None,
            })
        }
    }

    let inl = CatchAllInl {
        cf: &cf,
        m_helper,
        f_arr,
        f_val,
        f_j,
        f_f,
        f_d,
        ctor_bci,
        dir_bci,
        ret_obj_bci,
    };
    let w = FastCompiler::compile_wasm_bytes_with_inliner(
        &cf,
        &cf.methods[0],
        0x1000,
        0x2900,
        TEST_HEAP,
        &wasm_helper_slots(),
        &inl,
        true,
    )?;
    assert_ne!(w.wasm_bytes, [] as [u8; 0]);
    Ok(())
}

/// 10. Unverified `bastore` peephole (`byte_array_peephole.rs:422-435` = 13 lines + `257-258`, `265-266`),
///     `loop_opt.rs:166-168, 253-256, 641-643, 840-842` (non-const `boolean[]` SIMD fill + `Istore_1..3` +
///     same-array different-offset store rejection + non-unit IV increment),
///     and `versioned_loop.rs:586-589` (ref+int stack params on versioned loop backedge).
#[test]
fn unverified_bastore_peephole_boolean_simd_fill_and_versioned_stack_ref() -> Result<()> {
    let compiler = FastCompiler::new()?;
    let syms = stub_symbols();
    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("UnverifiedAndSimd")?;

    // 10a. Merged `[B` / `[Z` local -> `known_byte_array == false` -> hits `byte_array_peephole.rs:422-435`!
    //      Signature: (I[B[ZII)V -> 0=cond, 1=bArr, 2=zArr, 3=idx, 4=val, 5=arr
    let mut cb_ba = CodeBuilder::new();
    let l_else = cb_ba.label();
    let l_go = cb_ba.label();
    cb_ba.emit(Instruction::Iload_0);
    cb_ba.branch(Instruction::Ifeq(0), l_else);
    cb_ba.emit(Instruction::Aload_1);
    cb_ba.emit(Instruction::Astore(5));
    cb_ba.branch(Instruction::Goto(0), l_go);
    cb_ba.bind(l_else);
    cb_ba.emit(Instruction::Aload_2);
    cb_ba.emit(Instruction::Astore(5));
    cb_ba.bind(l_go);
    for step in 0..4 {
        if step > 0 {
            cb_ba.emit(Instruction::Iinc(3, 1));
            cb_ba.emit(Instruction::Iload(4));
            cb_ba.emit(Instruction::Bipush(8));
            cb_ba.emit(Instruction::Ishr);
            cb_ba.emit(Instruction::Istore(4));
        }
        cb_ba.emit(Instruction::Aload(5));
        cb_ba.emit(Instruction::Iload_3);
        cb_ba.emit(Instruction::Iload(4));
        cb_ba.emit(Instruction::I2b);
        cb_ba.emit(Instruction::Bastore);
    }
    cb_ba.emit(Instruction::Return);
    let m_unver_store32 = make_method(
        &mut pool,
        "unverStore32",
        "(I[B[ZII)V",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        cb_ba.finish(),
        Vec::new(),
    )?;

    // StoreLe16 with a broken 3rd byte (`iinc 1, 1` followed by `Iload_2; Bipush(8); Ishr; Istore_2; Return`)
    // -> hits `byte_array_peephole.rs:257-258` and `265-266`!
    let m_broken_store16 = make_method(
        &mut pool,
        "brokenStore16",
        "([BII)V",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        vec![
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Iload_2,
            Instruction::I2b,
            Instruction::Bastore,
            Instruction::Iinc(1, 1),
            Instruction::Iload_2,
            Instruction::Bipush(8),
            Instruction::Ishr,
            Instruction::Istore_2,
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Iload_2,
            Instruction::I2b,
            Instruction::Bastore,
            Instruction::Iinc(1, 1),
            Instruction::Iload_2,
            Instruction::Bipush(8),
            Instruction::Ishr,
            Instruction::Istore_2,
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Iload_2,
            Instruction::I2b,
            Instruction::Bastore,
            Instruction::Return,
        ],
        Vec::new(),
    )?;

    // 10b. `boolean[]` SIMD fill with NON-CONST param `Iload_2` -> hits `loop_opt.rs:840-842`!
    let mut cb_bf = CodeBuilder::new();
    let lbf_top = cb_bf.label();
    let lbf_done = cb_bf.label();
    cb_bf.emit(Instruction::Iload_1);
    cb_bf.emit(Instruction::Newarray(ArrayType::Boolean));
    cb_bf.emit(Instruction::Astore_3);
    cb_bf.emit(Instruction::Iconst_0);
    cb_bf.emit(Instruction::Istore_0);
    cb_bf.bind(lbf_top);
    cb_bf.emit(Instruction::Iload_0);
    cb_bf.emit(Instruction::Iload_1);
    cb_bf.branch(Instruction::If_icmpge(0), lbf_done);
    cb_bf.emit(Instruction::Aload_3);
    cb_bf.emit(Instruction::Iload_0);
    cb_bf.emit(Instruction::Iload_2); // non-const!
    cb_bf.emit(Instruction::Bastore);
    cb_bf.emit(Instruction::Iinc(0, 1));
    cb_bf.branch(Instruction::Goto(0), lbf_top);
    cb_bf.bind(lbf_done);
    cb_bf.emit(Instruction::Aload_3);
    cb_bf.emit(Instruction::Areturn);
    let m_bool_simd = make_method(
        &mut pool,
        "boolSimdFill",
        "(III)[Z",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        cb_bf.finish(),
        Vec::new(),
    )?;

    // 10c. Loop-opt IV stored via `Istore_1`, `Istore_2`, `Istore_3` (`166-168`), non-1 increment (`253-256`),
    //      and two stores to the same array with different offsets (`641-643`)!
    let mut cb_s1 = CodeBuilder::new();
    let ls1_top = cb_s1.label();
    let ls1_done = cb_s1.label();
    cb_s1.emit(Instruction::Iconst_0);
    cb_s1.emit(Instruction::Istore_1);
    cb_s1.bind(ls1_top);
    cb_s1.emit(Instruction::Iload_1);
    cb_s1.emit(Instruction::Iload_2);
    cb_s1.branch(Instruction::If_icmpge(0), ls1_done);
    cb_s1.emit(Instruction::Aload_0);
    cb_s1.emit(Instruction::Iload_1);
    cb_s1.emit(Instruction::Iload_3);
    cb_s1.emit(Instruction::Iastore);
    cb_s1.emit(Instruction::Iload_1);
    cb_s1.emit(Instruction::Iconst_1);
    cb_s1.emit(Instruction::Iadd);
    cb_s1.emit(Instruction::Istore_1); // Istore_1!
    cb_s1.branch(Instruction::Goto(0), ls1_top);
    cb_s1.bind(ls1_done);
    cb_s1.emit(Instruction::Return);
    let m_istore1 = make_method(
        &mut pool,
        "fillIstore1",
        "([IIII)V",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        cb_s1.finish(),
        Vec::new(),
    )?;

    let mut cb_s2 = CodeBuilder::new();
    let ls2_top = cb_s2.label();
    let ls2_done = cb_s2.label();
    cb_s2.emit(Instruction::Iconst_0);
    cb_s2.emit(Instruction::Istore_2);
    cb_s2.bind(ls2_top);
    cb_s2.emit(Instruction::Iload_2);
    cb_s2.emit(Instruction::Iload_1);
    cb_s2.branch(Instruction::If_icmpge(0), ls2_done);
    cb_s2.emit(Instruction::Aload_0);
    cb_s2.emit(Instruction::Iload_2);
    cb_s2.emit(Instruction::Iload_3);
    cb_s2.emit(Instruction::Iastore);
    cb_s2.emit(Instruction::Iload_2);
    cb_s2.emit(Instruction::Iconst_1);
    cb_s2.emit(Instruction::Iadd);
    cb_s2.emit(Instruction::Istore_2); // Istore_2!
    cb_s2.branch(Instruction::Goto(0), ls2_top);
    cb_s2.bind(ls2_done);
    cb_s2.emit(Instruction::Return);
    let m_istore2 = make_method(
        &mut pool,
        "fillIstore2",
        "([IIII)V",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        cb_s2.finish(),
        Vec::new(),
    )?;

    let mut cb_s3 = CodeBuilder::new();
    let ls3_top = cb_s3.label();
    let ls3_done = cb_s3.label();
    cb_s3.emit(Instruction::Iconst_0);
    cb_s3.emit(Instruction::Istore_3);
    cb_s3.bind(ls3_top);
    cb_s3.emit(Instruction::Iload_3);
    cb_s3.emit(Instruction::Iload_1);
    cb_s3.branch(Instruction::If_icmpge(0), ls3_done);
    cb_s3.emit(Instruction::Aload_0);
    cb_s3.emit(Instruction::Iload_3);
    cb_s3.emit(Instruction::Iload_2);
    cb_s3.emit(Instruction::Iastore);
    cb_s3.emit(Instruction::Aload_0);
    cb_s3.emit(Instruction::Iload_3);
    cb_s3.emit(Instruction::Iconst_1);
    cb_s3.emit(Instruction::Iadd);
    cb_s3.emit(Instruction::Iload_2);
    cb_s3.emit(Instruction::Iastore); // same array, different offset -> `641-643`!
    cb_s3.emit(Instruction::Iload_3);
    cb_s3.emit(Instruction::Iconst_2);
    cb_s3.emit(Instruction::Iadd);
    cb_s3.emit(Instruction::Istore_3); // `Istore_3` + `+2` -> `168` & `253-256`!
    cb_s3.branch(Instruction::Goto(0), ls3_top);
    cb_s3.bind(ls3_done);
    cb_s3.emit(Instruction::Return);
    let m_istore3 = make_method(
        &mut pool,
        "fillIstore3DiffOff",
        "([IIII)V",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        cb_s3.finish(),
        Vec::new(),
    )?;

    // 10d. Clean counted versioned loop with a reference + int live on operand stack across header!
    //      Hits `versioned_loop.rs:586-589`!
    let mut cb_vs = CodeBuilder::new();
    let lvs_top = cb_vs.label();
    let lvs_done = cb_vs.label();
    cb_vs.emit(Instruction::Iconst_0);
    cb_vs.emit(Instruction::Istore_2); // i = 0
    cb_vs.emit(Instruction::Aload_0); // ref on stack across loop header!
    cb_vs.emit(Instruction::Iconst_0); // int sum on stack across loop header!
    cb_vs.bind(lvs_top);
    cb_vs.emit(Instruction::Iload_2);
    cb_vs.emit(Instruction::Iload_1);
    cb_vs.branch(Instruction::If_icmpge(0), lvs_done);
    cb_vs.emit(Instruction::Aload_0);
    cb_vs.emit(Instruction::Iload_2);
    cb_vs.emit(Instruction::Iaload);
    cb_vs.emit(Instruction::Iadd);
    cb_vs.emit(Instruction::Iinc(2, 1));
    cb_vs.branch(Instruction::Goto(0), lvs_top);
    cb_vs.bind(lvs_done);
    cb_vs.emit(Instruction::Swap);
    cb_vs.emit(Instruction::Pop);
    cb_vs.emit(Instruction::Ireturn);
    let m_vl_stack = make_method(
        &mut pool,
        "vlStackRef",
        "([II)I",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        cb_vs.finish(),
        Vec::new(),
    )?;

    let cf = ClassFile {
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: pool,
        this_class,
        methods: vec![
            m_unver_store32,
            m_broken_store16,
            m_bool_simd,
            m_istore1,
            m_istore2,
            m_istore3,
            m_vl_stack,
        ],
        ..Default::default()
    };
    for (idx, m) in cf.methods.iter().enumerate() {
        let f = compiler.compile_with_inliner(
            &cf,
            m,
            0x1000,
            0x2A00 + idx,
            TEST_HEAP,
            &syms,
            &NoInline,
        )?;
        assert!(f.code_bytes() > 0);
    }
    Ok(())
}

/// 11. Targeted remaining gaps across `ir_builder.rs` (`231-233`, `1003-1007`),
///     `speculative.rs` (`586-588`, `607-609`), `precount.rs` (`67-69`, `397-399`, `559-568`,
///     `591-595`, `1568-1571`, `1814-1821`), `ea.rs` (`485-488`), and `wasm_bundle.rs` (`515-519`)!
#[test]
fn remaining_ir_builder_speculative_precount_ea_and_wasm_bundle_gaps() -> Result<()> {
    let compiler = FastCompiler::new()?;
    let syms = stub_symbols();

    // 11a. `ir_builder.rs:231-233` (shadow frame exceeds capacity -> Err)
    //      + `ir_builder.rs:1003-1007` (two CHA deopt sites separated by a call so second site grows `deopt_vals_slot`)
    //      + `speculative.rs:586-588, 607-609` (flaky direct `with_inline_callee`: missing & no-ret)!
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("IrBuilderAndFlakyDir")?;
        let m_ext = pool.add_method_ref(this_class, "ext", "()V")?;
        let m_cha = pool.add_method_ref(this_class, "chaLeaf", "(I)I")?;
        let m_dir = pool.add_method_ref(this_class, "dirTarget", "()V")?;

        let huge_locals = make_method_with_locals(
            &mut pool,
            "hugeLocals",
            "()V",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            vec![Instruction::Return],
            Vec::new(),
            Some(30_000),
        )?;
        let cha_leaf = make_method(
            &mut pool,
            "chaLeaf",
            "(I)I",
            MethodAccessFlags::PUBLIC,
            vec![
                Instruction::Iload_1,
                Instruction::Iconst_1,
                Instruction::Iadd,
                Instruction::Ireturn,
            ],
            Vec::new(),
        )?;
        // Two CHA sites separated by an uninlined call (clears `cha_epoch_verified`!) with 0 vs 4 values on stack!
        let two_cha = make_method(
            &mut pool,
            "twoChaGrowSlot",
            "(I)I",
            MethodAccessFlags::PUBLIC,
            vec![
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Invokevirtual(m_cha),
                Instruction::Pop,
                Instruction::Invokestatic(m_ext), // clears cha_epoch_verified!
                Instruction::Iload_1,
                Instruction::Iload_1,
                Instruction::Iload_1,
                Instruction::Iload_1,
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Invokevirtual(m_cha),
                Instruction::Iadd,
                Instruction::Iadd,
                Instruction::Iadd,
                Instruction::Iadd,
                Instruction::Ireturn,
            ],
            Vec::new(),
        )?;
        let dir_caller = make_method(
            &mut pool,
            "dirCaller",
            "()V",
            MethodAccessFlags::PUBLIC,
            vec![
                Instruction::Aload_0,
                Instruction::Invokespecial(m_dir),
                Instruction::Return,
            ],
            Vec::new(),
        )?;
        let dir_ok = make_method(
            &mut pool,
            "dirOk",
            "()V",
            MethodAccessFlags::PUBLIC,
            vec![Instruction::Nop, Instruction::Return],
            Vec::new(),
        )?;
        let dir_no_ret = make_method(
            &mut pool,
            "dirNoRet",
            "()V",
            MethodAccessFlags::PUBLIC,
            vec![Instruction::Aload_0, Instruction::Athrow],
            Vec::new(),
        )?;

        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![
                huge_locals,
                cha_leaf,
                two_cha,
                dir_caller,
                dir_ok,
                dir_no_ret,
            ],
            ..Default::default()
        };
        assert!(
            compiler
                .compile_with_inliner(
                    &cf,
                    &cf.methods[0],
                    0x1000,
                    0x2B00,
                    TEST_HEAP,
                    &syms,
                    &NoInline
                )
                .is_err()
        );

        struct ChaInl<'a> {
            cf: &'a ClassFile<'static>,
            m_cha: u16,
        }
        impl InlineProvider for ChaInl<'_> {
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
                if cp_index == self.m_cha {
                    f(
                        self.cf,
                        &self.cf.methods[1],
                        0x1000,
                        0x2B01,
                        InlineCalleeKind::ChaSpeculative,
                        None,
                    );
                    true
                } else {
                    false
                }
            }
        }
        let f_two = compiler.compile_with_inliner(
            &cf,
            &cf.methods[2],
            0x1000,
            0x2B02,
            TEST_HEAP,
            &syms,
            &ChaInl { cf: &cf, m_cha },
        )?;
        assert!(f_two.code_bytes() > 0);

        struct FlakyDirect<'a> {
            cf: &'a ClassFile<'static>,
            mode: u8,
            calls: AtomicUsize,
        }
        impl InlineProvider for FlakyDirect<'_> {
            fn is_tier2(&self) -> bool {
                true
            }
            fn with_inline_callee(
                &self,
                _: usize,
                _: u32,
                _: u16,
                f: &mut InlineCalleeCallback<'_>,
            ) -> bool {
                let n = self.calls.fetch_add(1, Ordering::Relaxed);
                if n == 0 {
                    f(
                        self.cf,
                        &self.cf.methods[4],
                        0x1000,
                        0x2B04,
                        InlineCalleeKind::Direct,
                        None,
                    );
                    true
                } else if self.mode == 0 {
                    f(
                        self.cf,
                        &self.cf.methods[5],
                        0x1000,
                        0x2B04,
                        InlineCalleeKind::Direct,
                        None,
                    );
                    true
                } else {
                    false
                }
            }
        }
        for mode in [0u8, 1u8] {
            let fl = FlakyDirect {
                cf: &cf,
                mode,
                calls: AtomicUsize::new(0),
            };
            assert!(
                compiler
                    .compile_with_inliner(
                        &cf,
                        &cf.methods[3],
                        0x1000,
                        0x2B03,
                        TEST_HEAP,
                        &syms,
                        &fl
                    )
                    .is_err()
            );
        }
    }

    // 11b. `precount.rs:67-69, 397-399, 559-568, 591-595, 1568-1571, 1814-1821`
    //      + `ea.rs:485-488` + `wasm_bundle.rs:515-519`!
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("PrecountEdgeGaps")?;
        let box_class = pool.add_class("EdgeBox")?;
        let box_init = pool.add_method_ref(box_class, "<init>", "()V")?;
        let m_ext = pool.add_method_ref(this_class, "ext", "(I)I")?;
        let m_c1 = pool.add_method_ref(this_class, "c1", "(I)I")?;
        let m_c2 = pool.add_method_ref(this_class, "c2", "(I)I")?;
        let m_c3 = pool.add_method_ref(this_class, "c3", "(I)I")?;
        let m_c4 = pool.add_method_ref(this_class, "c4", "(I)I")?;
        let m_spec_leaf = pool.add_method_ref(this_class, "specLeaf", "(I)I")?;
        let m_big_loop20 = pool.add_method_ref(this_class, "bigLoop20", "(I)I")?;
        let m_bad_cp_callee = pool.add_method_ref(this_class, "badCpCallee", "()V")?;
        let m_bundled_hot = pool.add_method_ref(this_class, "bundledHot", "(I)I")?;
        let m_non_tiny = pool.add_method_ref(this_class, "nonTinySpec", "(I)I")?;
        let m_pruned_spec = pool.add_method_ref(this_class, "prunedSpec", "(LEdgeBox;)I")?;
        let m_sync_box = pool.add_method_ref(this_class, "syncBox", "(LEdgeBox;)I")?;
        let m_big_shadow_callee = pool.add_method_ref(this_class, "bigShadow", "()V")?;

        let box_ctor = make_method(
            &mut pool,
            "<init>",
            "()V",
            MethodAccessFlags::PUBLIC,
            vec![Instruction::Return],
            Vec::new(),
        )?;
        let spec_leaf = make_method(
            &mut pool,
            "specLeaf",
            "(I)I",
            MethodAccessFlags::PUBLIC,
            vec![
                Instruction::Iload_1,
                Instruction::Iconst_1,
                Instruction::Iadd,
                Instruction::Ireturn,
            ],
            Vec::new(),
        )?;
        // Depth 0 -> c1 (depth 1) -> c2 (depth 2: spec call!) -> c3 (depth 3: spec call!) -> c4 (depth 4: spec call!)
        // Hits `precount.rs:67-69`!
        let c4 = make_method(
            &mut pool,
            "c4",
            "(I)I",
            MethodAccessFlags::PUBLIC,
            vec![
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Invokevirtual(m_spec_leaf),
                Instruction::Ireturn,
            ],
            Vec::new(),
        )?;
        let c3 = make_method(
            &mut pool,
            "c3",
            "(I)I",
            MethodAccessFlags::PUBLIC,
            vec![
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Invokevirtual(m_spec_leaf),
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Invokespecial(m_c4),
                Instruction::Iadd,
                Instruction::Ireturn,
            ],
            Vec::new(),
        )?;
        // Big loop with >=20 hot instructions -> called from c2 at depth >= 2 on wasm32 (`precount.rs:1568-1571`)!
        let mut cb_l20 = CodeBuilder::new();
        let l20_top = cb_l20.label();
        let l20_done = cb_l20.label();
        cb_l20.emit(Instruction::Iconst_0);
        cb_l20.emit(Instruction::Istore_2);
        cb_l20.bind(l20_top);
        cb_l20.emit(Instruction::Iload_1);
        cb_l20.branch(Instruction::Ifle(0), l20_done);
        cb_l20.emit(Instruction::Iload_2);
        for _ in 0..8 {
            cb_l20.emit(Instruction::Iconst_1);
            cb_l20.emit(Instruction::Iadd);
        }
        cb_l20.emit(Instruction::Istore_2);
        cb_l20.emit(Instruction::Iinc(1, -1));
        cb_l20.branch(Instruction::Goto(0), l20_top);
        cb_l20.bind(l20_done);
        cb_l20.emit(Instruction::Iload_2);
        cb_l20.emit(Instruction::Ireturn);
        let big_loop20 = make_method(
            &mut pool,
            "bigLoop20",
            "(I)I",
            MethodAccessFlags::PUBLIC,
            cb_l20.finish(),
            Vec::new(),
        )?;
        let c2 = make_method(
            &mut pool,
            "c2",
            "(I)I",
            MethodAccessFlags::PUBLIC,
            vec![
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Invokevirtual(m_spec_leaf),
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Invokespecial(m_c3),
                Instruction::Iadd,
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Invokespecial(m_big_loop20),
                Instruction::Iadd,
                Instruction::Ireturn,
            ],
            Vec::new(),
        )?;
        let c1 = make_method(
            &mut pool,
            "c1",
            "(I)I",
            MethodAccessFlags::PUBLIC,
            vec![
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Invokespecial(m_c2),
                Instruction::Ireturn,
            ],
            Vec::new(),
        )?;
        let root_chain = make_method(
            &mut pool,
            "rootChain",
            "(I)I",
            MethodAccessFlags::PUBLIC,
            vec![
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Invokespecial(m_c1),
                Instruction::Ireturn,
            ],
            Vec::new(),
        )?;

        // Non-tiny (>24 hot insns, 1 hot call) speculative callee called inside a bundled callee
        // that ALREADY has `hot_call_count >= 4` -> hits `precount.rs:397-399`!
        let mut nt_code = vec![Instruction::Iload_1];
        for _ in 0..14 {
            nt_code.push(Instruction::Iconst_1);
            nt_code.push(Instruction::Iadd);
        }
        nt_code.push(Instruction::Invokestatic(m_ext));
        nt_code.push(Instruction::Ireturn);
        let non_tiny = make_method(
            &mut pool,
            "nonTinySpec",
            "(I)I",
            MethodAccessFlags::PUBLIC,
            nt_code,
            Vec::new(),
        )?;

        // Two targets for `prunedSpec`:
        //   tid=95 -> `specBoxOk` (inlined)
        //   tid=96 -> `syncBox` (`SYNCHRONIZED` -> registered in `bundle.entries` during precount of `bundledHot`,
        //             then PRUNED during codegen of `bundledHot` because receiver is `new EdgeBox()` with tid=95!)
        //   -> hits `wasm_bundle.rs:515-519`!
        let spec_box_ok = make_method(
            &mut pool,
            "specBoxOk",
            "(LEdgeBox;)I",
            MethodAccessFlags::PUBLIC,
            vec![Instruction::Iconst_1, Instruction::Ireturn],
            Vec::new(),
        )?;
        let sync_box = make_method(
            &mut pool,
            "syncBox",
            "(LEdgeBox;)I",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::SYNCHRONIZED,
            vec![Instruction::Iconst_2, Instruction::Ireturn],
            Vec::new(),
        )?;

        // Bundled callee (`SYNCHRONIZED`, loop-free) making 5 hot calls first (`hot_call_count >= 4`),
        // then calling `nonTinySpec` (hits `precount.rs:397-399`), then `new EdgeBox()` + `prunedSpec`
        // (hits `wasm_bundle.rs:515-519` AND `ea.rs:485-488`!)
        let bundled_hot = make_method(
            &mut pool,
            "bundledHot",
            "(I)I",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::SYNCHRONIZED,
            vec![
                Instruction::Iload_1,
                Instruction::Invokestatic(m_ext),
                Instruction::Invokestatic(m_ext),
                Instruction::Invokestatic(m_ext),
                Instruction::Invokestatic(m_ext),
                Instruction::Invokestatic(m_ext),
                Instruction::Pop,
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Invokevirtual(m_non_tiny),
                Instruction::Pop,
                Instruction::New(box_class),
                Instruction::Dup,
                Instruction::Invokespecial(box_init),
                Instruction::Astore_2,
                Instruction::Aload_2,
                Instruction::Aload_2,
                Instruction::Invokevirtual(m_pruned_spec),
                Instruction::Ireturn,
            ],
            Vec::new(),
        )?;

        // Root with loop calling `bundledHot` + `new EdgeBox` passed directly to speculative `syncBox` (hits `ea.rs:485-488`)!
        let mut cb_r = CodeBuilder::new();
        let lr_top = cb_r.label();
        let lr_done = cb_r.label();
        cb_r.bind(lr_top);
        cb_r.emit(Instruction::Iload_1);
        cb_r.branch(Instruction::Ifle(0), lr_done);
        cb_r.emit(Instruction::Iinc(1, -1));
        cb_r.emit(Instruction::Aload_0);
        cb_r.emit(Instruction::Iload_1);
        cb_r.emit(Instruction::Invokespecial(m_bundled_hot));
        cb_r.emit(Instruction::Pop);
        cb_r.emit(Instruction::New(box_class));
        cb_r.emit(Instruction::Dup);
        cb_r.emit(Instruction::Invokespecial(box_init));
        cb_r.emit(Instruction::Astore_2);
        cb_r.emit(Instruction::Aload_0);
        cb_r.emit(Instruction::Aload_2);
        cb_r.emit(Instruction::Invokevirtual(m_sync_box));
        cb_r.emit(Instruction::Pop);
        cb_r.branch(Instruction::Goto(0), lr_top);
        cb_r.bind(lr_done);
        cb_r.emit(Instruction::Iconst_0);
        cb_r.emit(Instruction::Ireturn);
        let root_bundled = make_method(
            &mut pool,
            "rootBundled",
            "(I)I",
            MethodAccessFlags::PUBLIC,
            cb_r.finish(),
            Vec::new(),
        )?;

        // Callee with invalid CP index 9999 -> `precount` returns `Err(...)` -> hits
        // `precount.rs:564-568, 591-595` (speculative Err rollback) AND `1819-1821` (direct Err rollback)!
        let bad_cp_callee = Method {
            access_flags: MethodAccessFlags::PUBLIC,
            name_index: pool.add_utf8("badCpCallee")?,
            descriptor_index: pool.add_utf8("()V")?,
            attributes: vec![Attribute::Code {
                name_index: pool.add_utf8("Code")?,
                max_stack: 2,
                max_locals: 2,
                code: vec![Instruction::Invokestatic(9999), Instruction::Return],
                exception_table: Vec::new(),
                attributes: Vec::new(),
            }],
        };
        let caller_bad_spec = make_method(
            &mut pool,
            "callBadSpec",
            "()V",
            MethodAccessFlags::PUBLIC,
            vec![
                Instruction::Aload_0,
                Instruction::Invokevirtual(m_bad_cp_callee),
                Instruction::Return,
            ],
            Vec::new(),
        )?;
        let caller_bad_dir = make_method(
            &mut pool,
            "callBadDir",
            "()V",
            MethodAccessFlags::PUBLIC,
            vec![
                Instruction::Aload_0,
                Instruction::Invokespecial(m_bad_cp_callee),
                Instruction::Return,
            ],
            Vec::new(),
        )?;

        // Shadow budget rollback (`precount.rs:559-561` & `1814-1816`): caller with `max_locals = 1900`,
        // callee with `max_locals = 400` -> exceeds `MAX_SHADOW_ROOTS` (2048) budget!
        let big_shadow_callee = make_method_with_locals(
            &mut pool,
            "bigShadow",
            "()V",
            MethodAccessFlags::PUBLIC,
            vec![Instruction::Nop, Instruction::Return],
            Vec::new(),
            Some(400),
        )?;
        let mut cb_sh = CodeBuilder::new();
        let lsh_top = cb_sh.label();
        let lsh_done = cb_sh.label();
        cb_sh.bind(lsh_top);
        cb_sh.emit(Instruction::Iload_1);
        cb_sh.branch(Instruction::Ifle(0), lsh_done);
        cb_sh.emit(Instruction::Iinc(1, -1));
        cb_sh.emit(Instruction::Aload_0);
        cb_sh.emit(Instruction::Invokespecial(m_big_shadow_callee));
        cb_sh.emit(Instruction::Aload_0);
        cb_sh.emit(Instruction::Invokevirtual(m_big_shadow_callee));
        cb_sh.branch(Instruction::Goto(0), lsh_top);
        cb_sh.bind(lsh_done);
        cb_sh.emit(Instruction::Return);
        let caller_shadow_budget = make_method_with_locals(
            &mut pool,
            "callerShadowBudget",
            "(I)V",
            MethodAccessFlags::PUBLIC,
            cb_sh.finish(),
            Vec::new(),
            Some(1900),
        )?;

        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![
                root_chain,           // 0
                c1,                   // 1
                c2,                   // 2
                c3,                   // 3
                c4,                   // 4
                spec_leaf,            // 5
                big_loop20,           // 6
                root_bundled,         // 7
                bundled_hot,          // 8
                non_tiny,             // 9
                spec_box_ok,          // 10
                sync_box,             // 11
                box_ctor,             // 12
                bad_cp_callee,        // 13
                caller_bad_spec,      // 14
                caller_bad_dir,       // 15
                big_shadow_callee,    // 16
                caller_shadow_budget, // 17
            ],
            ..Default::default()
        };

        struct EdgeInl<'a> {
            cf: &'a ClassFile<'static>,
            box_class: u16,
            box_init: u16,
            m_c1: u16,
            m_c2: u16,
            m_c3: u16,
            m_c4: u16,
            m_spec_leaf: u16,
            m_big_loop20: u16,
            m_bundled_hot: u16,
            m_non_tiny: u16,
            m_pruned_spec: u16,
            m_sync_box: u16,
            m_bad_cp_callee: u16,
            m_big_shadow_callee: u16,
        }
        impl InlineProvider for EdgeInl<'_> {
            fn is_tier2(&self) -> bool {
                true
            }
            fn resolve_alloc_info(&self, _: usize, cp: u16) -> Option<ResolvedAllocInfo> {
                (cp == self.box_class).then_some(ResolvedAllocInfo {
                    type_id: 95,
                    alloc_size: 16,
                    is_initialized: true,
                    is_finalizable: false,
                    is_reference_subclass: false,
                    fields: Vec::new(),
                    owner: None,
                })
            }
            fn with_inline_callee(
                &self,
                _: usize,
                invoke_kind: u32,
                cp_index: u16,
                f: &mut InlineCalleeCallback<'_>,
            ) -> bool {
                let midx = if cp_index == self.m_c1 {
                    1
                } else if cp_index == self.m_c2 {
                    2
                } else if cp_index == self.m_c3 {
                    3
                } else if cp_index == self.m_c4 {
                    4
                } else if cp_index == self.m_big_loop20 {
                    6
                } else if cp_index == self.m_bundled_hot {
                    8
                } else if cp_index == self.box_init {
                    12
                } else if cp_index == self.m_bad_cp_callee && invoke_kind == 1 {
                    13
                } else if cp_index == self.m_big_shadow_callee && invoke_kind == 1 {
                    16
                } else {
                    return false;
                };
                f(
                    self.cf,
                    &self.cf.methods[midx],
                    0x1000,
                    0x2C00 + midx,
                    InlineCalleeKind::Direct,
                    None,
                );
                true
            }
            fn with_speculative_callees(
                &self,
                _: usize,
                _: usize,
                _: usize,
                _: u32,
                cp_index: u16,
                f: &mut SpeculativeCalleeCallback<'_>,
            ) -> usize {
                if cp_index == self.m_pruned_spec {
                    f(95, self.cf, &self.cf.methods[10], 0x1000, 0x2C0A, None);
                    f(96, self.cf, &self.cf.methods[11], 0x1000, 0x2C0B, None);
                    return 2;
                }
                let (tid, midx) = if cp_index == self.m_spec_leaf {
                    (50, 5)
                } else if cp_index == self.m_non_tiny {
                    (51, 9)
                } else if cp_index == self.m_sync_box {
                    (95, 11)
                } else if cp_index == self.m_bad_cp_callee {
                    (52, 13)
                } else if cp_index == self.m_big_shadow_callee {
                    (53, 16)
                } else {
                    return 0;
                };
                f(
                    tid,
                    self.cf,
                    &self.cf.methods[midx],
                    0x1000,
                    0x2C00 + midx,
                    None,
                );
                1
            }
            fn with_bundled_callee(
                &self,
                _: usize,
                method_ptr: usize,
                f: &mut BundledCalleeCallback<'_>,
            ) -> bool {
                if let Some(midx) = method_ptr.checked_sub(0x2C00)
                    && let Some(m) = self.cf.methods.get(midx)
                {
                    f(self.cf, m);
                    return true;
                }
                false
            }
        }

        let inl = EdgeInl {
            cf: &cf,
            box_class,
            box_init,
            m_c1,
            m_c2,
            m_c3,
            m_c4,
            m_spec_leaf,
            m_big_loop20,
            m_bundled_hot,
            m_non_tiny,
            m_pruned_spec,
            m_sync_box,
            m_bad_cp_callee,
            m_big_shadow_callee,
        };

        // Depth 2..4 wasm32 speculative + depth>=2 looping callee >=12 hot insns!
        let w0 = FastCompiler::compile_wasm_bytes_with_inliner(
            &cf,
            &cf.methods[0],
            0x1000,
            0x2C00,
            TEST_HEAP,
            &wasm_helper_slots(),
            &inl,
            true,
        )?;
        assert_ne!(w0.wasm_bytes, [] as [u8; 0]);

        // Bundled hot_call_count>=4 + prunedSpec (`wasm_bundle.rs:515-519`) + `ea.rs:485-488`!
        let w7 = FastCompiler::compile_wasm_bytes_with_inliner(
            &cf,
            &cf.methods[7],
            0x1000,
            0x2C07,
            TEST_HEAP,
            &wasm_helper_slots(),
            &inl,
            true,
        )?;
        assert_ne!(w7.wasm_bytes, [] as [u8; 0]);

        // Precount Err rollback on speculative (`564-568, 591-595`) and direct (`1819-1821`)!
        assert!(
            FastCompiler::compile_wasm_bytes_with_inliner(
                &cf,
                &cf.methods[14],
                0x1000,
                0x2C0E,
                TEST_HEAP,
                &wasm_helper_slots(),
                &inl,
                true,
            )
            .is_err()
        );
        assert!(
            FastCompiler::compile_wasm_bytes_with_inliner(
                &cf,
                &cf.methods[15],
                0x1000,
                0x2C0F,
                TEST_HEAP,
                &wasm_helper_slots(),
                &inl,
                true,
            )
            .is_err()
        );

        // Shadow budget rollback on native (`559-561`) and wasm32 (`1814-1816`)!
        let f_sh = compiler.compile_with_inliner(
            &cf,
            &cf.methods[17],
            0x1000,
            0x2C11,
            TEST_HEAP,
            &syms,
            &inl,
        )?;
        assert!(f_sh.code_bytes() > 0);
        let w_sh = FastCompiler::compile_wasm_bytes_with_inliner(
            &cf,
            &cf.methods[17],
            0x1000,
            0x2C11,
            TEST_HEAP,
            &wasm_helper_slots(),
            &inl,
            true,
        )?;
        assert_ne!(w_sh.wasm_bytes, [] as [u8; 0]);
    }
    Ok(())
}

/// 12. Two-handler Wasm32 `try { ... } catch (IOException) ... catch (Exception)` so
///     `direct_npe_handler`/`direct_aioobe_handler` return `None` while `outer_caught_builtins == 0b111`
///     and `child_lazy_caught == 0` -> hits `pipeline.rs:1704-1725` (+20), `emit_ctx.rs:770-776, 800-806`
///     (+10), `calls.rs:1072-1079` (+8), and `array_alloc.rs:448-455` (+8)!
///     Also covers scalar-replaced indy `Construct` with Long/Float/Double (`calls.rs:808-811`)
///     and zero-root leaf shadow frame linking (`shadow.rs:234-238, 284-288, 348-352`)!
#[test]
fn wasm_two_handler_lazy_npe_aioobe_scalar_indy_and_zero_root_leaf_shadow() -> Result<()> {
    let compiler = FastCompiler::new()?;
    let syms = stub_symbols();

    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("TwoHandlerLazy")?;
    let io_exc = pool.add_class("java/io/IOException")?;
    let exc_class = pool.add_class("java/lang/Exception")?;
    let box_class = pool.add_class("WideBox2")?;
    let f_arr = pool.add_field_ref(box_class, "arr", "[I")?;
    let f_val = pool.add_field_ref(box_class, "val", "I")?;
    let f_j = pool.add_field_ref(box_class, "fj", "J")?;
    let f_f = pool.add_field_ref(box_class, "ff", "F")?;
    let f_d = pool.add_field_ref(box_class, "fd", "D")?;
    let m_helper = pool.add_method_ref(this_class, "helper", "(LWideBox2;[II)I")?;
    let m_cold_sink = pool.add_method_ref(this_class, "coldSink", "(I)I")?;
    let indy_ctor_cp = pool.add_invoke_dynamic(0, "mk", "(LWideBox2;[II)LWideBox2;")?;
    let indy_dir_cp = pool.add_invoke_dynamic(1, "go", "(LWideBox2;[II)I")?;
    let indy_scalar_cp = pool.add_invoke_dynamic(2, "mkScalar", "()LWideBox2;")?;

    let helper = make_method(
        &mut pool,
        "helper",
        "(LWideBox2;[II)I",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        vec![
            Instruction::Aload_0,
            Instruction::Getfield(f_val),
            Instruction::Aload_1,
            Instruction::Iload_2,
            Instruction::Iaload,
            Instruction::Iadd,
            Instruction::Ireturn,
        ],
        Vec::new(),
    )?;

    // Indy constructor doing `getfield` (NPE) AND `iastore` (AIOOBE -> `array_alloc.rs:448-455`!)
    let ctor_m = make_method(
        &mut pool,
        "<init>",
        "(LWideBox2;[II)V",
        MethodAccessFlags::PUBLIC,
        vec![
            Instruction::Aload_0,
            Instruction::Aload_2,
            Instruction::Putfield(f_arr),
            Instruction::Aload_1,
            Instruction::Getfield(f_val),
            Instruction::Pop,
            Instruction::Aload_2,
            Instruction::Iload_3,
            Instruction::Iconst_5,
            Instruction::Iastore,
            Instruction::Return,
        ],
        Vec::new(),
    )?;

    let dir_m = make_method(
        &mut pool,
        "goDirect",
        "(LWideBox2;[II)I",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        vec![
            Instruction::Aload_0,
            Instruction::Getfield(f_val),
            Instruction::Aload_1,
            Instruction::Iload_2,
            Instruction::Iaload,
            Instruction::Iadd,
            Instruction::Ireturn,
        ],
        Vec::new(),
    )?;

    let ctor_noop = make_method(
        &mut pool,
        "<init>",
        "()V",
        MethodAccessFlags::PUBLIC,
        vec![Instruction::Return],
        Vec::new(),
    )?;

    // Two-handler root: `catch (IOException)` FIRST, then `catch (Exception)` SECOND!
    let root_code = vec![
        Instruction::Aload_0,
        Instruction::Aload_1,
        Instruction::Iload_2,
        Instruction::Invokestatic(m_helper),
        Instruction::Pop,
        Instruction::Aload_0,
        Instruction::Aload_1,
        Instruction::Iload_2,
        Instruction::Invokedynamic(indy_ctor_cp),
        Instruction::Pop,
        Instruction::Aload_0,
        Instruction::Aload_1,
        Instruction::Iload_2,
        Instruction::Invokedynamic(indy_dir_cp),
        Instruction::Ireturn,
        // handler 1 (IOException)
        Instruction::Pop,
        Instruction::Iconst_m1,
        Instruction::Ireturn,
        // handler 2 (Exception)
        Instruction::Pop,
        Instruction::Iconst_0,
        Instruction::Ireturn,
    ];
    let pcs: Vec<usize> = Instruction::with_offsets(&root_code)
        .map(|(p, _)| p)
        .collect();
    let h1_pc = u16::try_from(pcs[root_code.len() - 6])?;
    let h2_pc = u16::try_from(pcs[root_code.len() - 3])?;
    let ctor_bci = pcs[8];
    let dir_bci = pcs[13];
    let root_two_h = make_method(
        &mut pool,
        "driveTwoHandlers",
        "(LWideBox2;[II)I",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        root_code,
        vec![
            ExceptionTableEntry {
                range_pc: 0..h1_pc,
                handler_pc: h1_pc,
                catch_type: io_exc,
            },
            ExceptionTableEntry {
                range_pc: 0..h1_pc,
                handler_pc: h2_pc,
                catch_type: exc_class,
            },
        ],
    )?;

    // No-try scalar-replaced indy Construct with Long/Float/Double fields -> hits `calls.rs:808-811`!
    let scalar_indy = make_method(
        &mut pool,
        "scalarIndyWide",
        "()I",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        vec![
            Instruction::Invokedynamic(indy_scalar_cp),
            Instruction::Dup,
            Instruction::Getfield(f_j),
            Instruction::L2i,
            Instruction::Istore_0,
            Instruction::Getfield(f_f),
            Instruction::F2i,
            Instruction::Iload_0,
            Instruction::Iadd,
            Instruction::Ireturn,
        ],
        Vec::new(),
    )?;

    // Zero-root leaf static `(II)I`: NO object args/locals (`shadow_capacity == 0`), NO loops,
    // `idiv` (spill_and_link on native + link_if_leaf on wasm32 shared_throws!) + cold call
    // in a throw-only cold branch (`spill_and_link_for_call`!) -> hits `shadow.rs:234-238, 284-288, 348-352`!
    let mut cb_zr = CodeBuilder::new();
    let l_ok = cb_zr.label();
    cb_zr.emit(Instruction::Iload_0);
    cb_zr.emit(Instruction::Iload_1);
    cb_zr.emit(Instruction::Idiv);
    cb_zr.emit(Instruction::Istore_0);
    cb_zr.emit(Instruction::Iload_1);
    cb_zr.branch(Instruction::Ifge(0), l_ok);
    cb_zr.emit(Instruction::Iload_0);
    cb_zr.emit(Instruction::Invokestatic(m_cold_sink));
    cb_zr.emit(Instruction::Pop);
    cb_zr.emit(Instruction::Iload_0);
    cb_zr.emit(Instruction::Iconst_0);
    cb_zr.emit(Instruction::Idiv);
    cb_zr.emit(Instruction::Ireturn);
    cb_zr.bind(l_ok);
    cb_zr.emit(Instruction::Iload_0);
    cb_zr.emit(Instruction::Ireturn);
    let zero_root_leaf = make_method(
        &mut pool,
        "zeroRootLeaf",
        "(II)I",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        cb_zr.finish(),
        Vec::new(),
    )?;

    let cf = ClassFile {
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: pool,
        this_class,
        methods: vec![
            root_two_h,     // 0
            helper,         // 1
            ctor_m,         // 2
            dir_m,          // 3
            ctor_noop,      // 4
            scalar_indy,    // 5
            zero_root_leaf, // 6
        ],
        ..Default::default()
    };

    struct TwoHInl<'a> {
        cf: &'a ClassFile<'static>,
        m_helper: u16,
        f_arr: u16,
        f_val: u16,
        f_j: u16,
        f_f: u16,
        f_d: u16,
        ctor_bci: usize,
        dir_bci: usize,
    }
    impl InlineProvider for TwoHInl<'_> {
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
            if cp_index == self.m_helper {
                f(
                    self.cf,
                    &self.cf.methods[1],
                    0x1000,
                    0x2D01,
                    InlineCalleeKind::Direct,
                    None,
                );
                true
            } else {
                false
            }
        }
        fn resolve_indy_site(
            &self,
            _: usize,
            method_ptr: usize,
            bci: usize,
        ) -> Option<ResolvedIndyTarget> {
            let fields = vec![
                ResolvedFieldLayout {
                    byte_offset: 16,
                    kind: FastFieldKind::Reference,
                    is_volatile: false,
                },
                ResolvedFieldLayout {
                    byte_offset: 24,
                    kind: FastFieldKind::Int,
                    is_volatile: false,
                },
                ResolvedFieldLayout {
                    byte_offset: 32,
                    kind: FastFieldKind::Long,
                    is_volatile: false,
                },
                ResolvedFieldLayout {
                    byte_offset: 40,
                    kind: FastFieldKind::Float,
                    is_volatile: false,
                },
                ResolvedFieldLayout {
                    byte_offset: 48,
                    kind: FastFieldKind::Double,
                    is_volatile: false,
                },
            ];
            if method_ptr == 0x2D00 && bci == self.ctor_bci {
                Some(ResolvedIndyTarget::Construct {
                    alloc_info: ResolvedAllocInfo {
                        type_id: 98,
                        alloc_size: 56,
                        is_initialized: true,
                        is_finalizable: false,
                        is_reference_subclass: false,
                        fields,
                        owner: None,
                    },
                    ctor_class_ptr: 0x1000,
                    ctor_method_ptr: 0x2D02,
                    owner: None,
                })
            } else if method_ptr == 0x2D00 && bci == self.dir_bci {
                Some(ResolvedIndyTarget::DirectCall {
                    target_class_ptr: 0x1000,
                    target_method_ptr: 0x2D03,
                    has_receiver_null_check: false,
                    owner: None,
                })
            } else if method_ptr == 0x2D05 && bci == 0 {
                Some(ResolvedIndyTarget::Construct {
                    alloc_info: ResolvedAllocInfo {
                        type_id: 98,
                        alloc_size: 56,
                        is_initialized: true,
                        is_finalizable: false,
                        is_reference_subclass: false,
                        fields,
                        owner: None,
                    },
                    ctor_class_ptr: 0x1000,
                    ctor_method_ptr: 0x2D04,
                    owner: None,
                })
            } else {
                None
            }
        }
        fn with_indy_ctor(
            &self,
            _: usize,
            method_ptr: usize,
            f: &mut InlineCalleeCallback<'_>,
        ) -> bool {
            let midx = if method_ptr == 0x2D02 {
                2
            } else if method_ptr == 0x2D04 {
                4
            } else {
                return false;
            };
            f(
                self.cf,
                &self.cf.methods[midx],
                0x1000,
                method_ptr,
                InlineCalleeKind::Direct,
                None,
            );
            true
        }
        fn with_indy_direct(
            &self,
            _: usize,
            method_ptr: usize,
            f: &mut InlineCalleeCallback<'_>,
        ) -> bool {
            if method_ptr == 0x2D03 {
                f(
                    self.cf,
                    &self.cf.methods[3],
                    0x1000,
                    0x2D03,
                    InlineCalleeKind::Direct,
                    None,
                );
                true
            } else {
                false
            }
        }
        fn resolve_instance_field(&self, _: usize, cp: u16) -> Option<ResolvedInstanceField> {
            let (off, kind) = if cp == self.f_arr {
                (16, FastFieldKind::Reference)
            } else if cp == self.f_val {
                (24, FastFieldKind::Int)
            } else if cp == self.f_j {
                (32, FastFieldKind::Long)
            } else if cp == self.f_f {
                (40, FastFieldKind::Float)
            } else if cp == self.f_d {
                (48, FastFieldKind::Double)
            } else {
                return None;
            };
            Some(ResolvedInstanceField {
                byte_offset: off,
                field_kind: kind,
                is_volatile: false,
                is_final: false,
                trust_final: false,
                in_arena: false,
                declaring_class_ptr: 0x1000,
                owner: None,
            })
        }
    }

    let inl = TwoHInl {
        cf: &cf,
        m_helper,
        f_arr,
        f_val,
        f_j,
        f_f,
        f_d,
        ctor_bci,
        dir_bci,
    };
    let w_two = FastCompiler::compile_wasm_bytes_with_inliner(
        &cf,
        &cf.methods[0],
        0x1000,
        0x2D00,
        TEST_HEAP,
        &wasm_helper_slots(),
        &inl,
        true,
    )?;
    assert_ne!(w_two.wasm_bytes, [] as [u8; 0]);

    let f_scalar = compiler.compile_with_inliner(
        &cf,
        &cf.methods[5],
        0x1000,
        0x2D05,
        TEST_HEAP,
        &syms,
        &inl,
    )?;
    assert!(f_scalar.code_bytes() > 0);

    // Zero-root leaf on BOTH native and wasm32 (Tier-1 and Tier-2!)
    for tier2 in [false, true] {
        struct SimpleTier(bool);
        impl InlineProvider for SimpleTier {
            fn is_tier2(&self) -> bool {
                self.0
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
        let fn_zr = compiler.compile_with_inliner(
            &cf,
            &cf.methods[6],
            0x1000,
            0x2D06,
            TEST_HEAP,
            &syms,
            &SimpleTier(tier2),
        )?;
        assert!(fn_zr.code_bytes() > 0);
        let w_zr = FastCompiler::compile_wasm_bytes_with_inliner(
            &cf,
            &cf.methods[6],
            0x1000,
            0x2D06,
            TEST_HEAP,
            &wasm_helper_slots(),
            &SimpleTier(tier2),
            true,
        )?;
        assert_ne!(w_zr.wasm_bytes, [] as [u8; 0]);
    }
    Ok(())
}

/// 13. `ir_builder.rs:1003-1007` (Wasm32 entry `CoopYield` growing existing `deopt_vals_slot`),
///     `loop_opt.rs:840-842` (`[Z` parameter SIMD fill with non-const value),
///     and `clif_opt.rs:312-314` (Wasm32 CLIF `Bor`/`Bxor` constant folding).
#[test]
fn wasm_coop_yield_grow_slot_bool_param_simd_and_clif_opt_fold() -> Result<()> {
    let compiler = FastCompiler::new()?;
    let syms = stub_symbols();
    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("CoopAndBoolSimd")?;
    let m_cha = pool.add_method_ref(this_class, "chaTiny", "()I")?;
    let m_fold_callee = pool.add_method_ref(this_class, "foldHelper", "(II)I")?;

    let cha_tiny = make_method(
        &mut pool,
        "chaTiny",
        "()I",
        MethodAccessFlags::PUBLIC,
        vec![Instruction::Iconst_1, Instruction::Ireturn],
        Vec::new(),
    )?;

    // 7 parameters `(IIIIII)I` on instance method (this + 6 ints = 7 entry values = 56 bytes!)
    // where only `this` is used before CHA call -> body deopt creates small slot, entry CoopYield grows it!
    let mut cb_coop = CodeBuilder::new();
    let lc_top = cb_coop.label();
    let lc_done = cb_coop.label();
    cb_coop.emit(Instruction::Aload_0);
    cb_coop.emit(Instruction::Invokevirtual(m_cha));
    cb_coop.emit(Instruction::Istore(7));
    cb_coop.bind(lc_top);
    cb_coop.emit(Instruction::Iload(7));
    cb_coop.branch(Instruction::Ifle(0), lc_done);
    cb_coop.emit(Instruction::Iinc(7, -1));
    cb_coop.branch(Instruction::Goto(0), lc_top);
    cb_coop.bind(lc_done);
    cb_coop.emit(Instruction::Iload(7));
    cb_coop.emit(Instruction::Ireturn);
    let m_coop = make_method(
        &mut pool,
        "coopGrow",
        "(IIIIII)I",
        MethodAccessFlags::PUBLIC,
        cb_coop.finish(),
        Vec::new(),
    )?;

    // `[Z` parameter SIMD fill loop with non-const `val` (`Iload_1`) and `Arraylength` bound -> hits `loop_opt.rs:840-842`!
    let mut cb_bs = CodeBuilder::new();
    let lbs_top = cb_bs.label();
    let lbs_done = cb_bs.label();
    cb_bs.emit(Instruction::Iconst_0);
    cb_bs.emit(Instruction::Istore_2);
    cb_bs.bind(lbs_top);
    cb_bs.emit(Instruction::Iload_2);
    cb_bs.emit(Instruction::Aload_0);
    cb_bs.emit(Instruction::Arraylength);
    cb_bs.branch(Instruction::If_icmpge(0), lbs_done);
    cb_bs.emit(Instruction::Aload_0);
    cb_bs.emit(Instruction::Iload_2);
    cb_bs.emit(Instruction::Iload_1);
    cb_bs.emit(Instruction::Bastore);
    cb_bs.emit(Instruction::Iinc(2, 1));
    cb_bs.branch(Instruction::Goto(0), lbs_top);
    cb_bs.bind(lbs_done);
    cb_bs.emit(Instruction::Return);
    let m_bool_param_fill = make_method(
        &mut pool,
        "boolParamFill",
        "([ZI)V",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        cb_bs.finish(),
        Vec::new(),
    )?;

    // Wasm32 CLIF constant folding for `Bor` and `Bxor` (`clif_opt.rs:312-314`)
    let fold_helper = make_method(
        &mut pool,
        "foldHelper",
        "(II)I",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        vec![
            Instruction::Iload_0,
            Instruction::Iload_1,
            Instruction::Ior,
            Instruction::Iload_1,
            Instruction::Ixor,
            Instruction::Ireturn,
        ],
        Vec::new(),
    )?;
    let fold_caller = make_method(
        &mut pool,
        "foldCaller",
        "()I",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        vec![
            Instruction::Bipush(12),
            Instruction::Bipush(5),
            Instruction::Invokestatic(m_fold_callee),
            Instruction::Ireturn,
        ],
        Vec::new(),
    )?;

    let cf = ClassFile {
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: pool,
        this_class,
        methods: vec![
            m_coop,
            cha_tiny,
            m_bool_param_fill,
            fold_helper,
            fold_caller,
        ],
        ..Default::default()
    };

    struct CoopInl<'a> {
        cf: &'a ClassFile<'static>,
        m_cha: u16,
        m_fold_callee: u16,
    }
    impl InlineProvider for CoopInl<'_> {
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
            if cp_index == self.m_cha {
                f(
                    self.cf,
                    &self.cf.methods[1],
                    0x1000,
                    0x2E01,
                    InlineCalleeKind::ChaSpeculative,
                    None,
                );
                true
            } else if cp_index == self.m_fold_callee {
                f(
                    self.cf,
                    &self.cf.methods[3],
                    0x1000,
                    0x2E03,
                    InlineCalleeKind::Direct,
                    None,
                );
                true
            } else {
                false
            }
        }
    }
    let inl = CoopInl {
        cf: &cf,
        m_cha,
        m_fold_callee,
    };
    let w_coop = FastCompiler::compile_wasm_bytes_with_inliner(
        &cf,
        &cf.methods[0],
        0x1000,
        0x2E00,
        TEST_HEAP,
        &wasm_helper_slots(),
        &inl,
        true,
    )?;
    assert_ne!(w_coop.wasm_bytes, [] as [u8; 0]);

    let f_bf = compiler.compile_with_inliner(
        &cf,
        &cf.methods[2],
        0x1000,
        0x2E02,
        TEST_HEAP,
        &syms,
        &NoInline,
    )?;
    assert!(f_bf.code_bytes() > 0);

    let w_fold = FastCompiler::compile_wasm_bytes_with_inliner(
        &cf,
        &cf.methods[4],
        0x1000,
        0x2E04,
        TEST_HEAP,
        &wasm_helper_slots(),
        &inl,
        true,
    )?;
    assert_ne!(w_fold.wasm_bytes, [] as [u8; 0]);
    Ok(())
}

/// 14. Final targeted polish:
///     - `array_alloc.rs:448-455` (+8 lines: `aastore` with `shared_aioobe_block` on Wasm32 in two-handler try/catch!)
///     - `shadow.rs:284-288, 348-352` (+10 lines: true zero-root leaf `(II)I` with `idiv` on native & Wasm32!)
///     - `ir_builder.rs:1003-1007` (+5 lines: synchronized Wasm32 method with 7 entry args whose entry
///       `CoopYield` trap grows an existing `deopt_vals_slot`!)
#[test]
fn wasm_aastore_shared_aioobe_true_zero_root_leaf_and_sync_coop_slot() -> Result<()> {
    let compiler = FastCompiler::new()?;
    let syms = stub_symbols();
    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("FinalPolish96")?;
    let io_exc = pool.add_class("java/io/IOException")?;
    let exc_class = pool.add_class("java/lang/Exception")?;
    let m_ext = pool.add_method_ref(this_class, "ext", "()V")?;

    // 14a. `aastore` inside two-handler try/catch on Wasm32 (`catch (IOException)` then `catch (Exception)`)
    //      -> `direct_aioobe_handler == None` AND `shared_aioobe_block == Some(...)` -> hits `array_alloc.rs:448-455`!
    let aastore_helper = make_method(
        &mut pool,
        "aastoreHelper",
        "([Ljava/lang/Object;ILjava/lang/Object;)V",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        vec![
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Aload_2,
            Instruction::Aastore,
            Instruction::Return,
        ],
        Vec::new(),
    )?;
    let m_aastore_helper = pool.add_method_ref(
        this_class,
        "aastoreHelper",
        "([Ljava/lang/Object;ILjava/lang/Object;)V",
    )?;
    let aastore_root_code = vec![
        Instruction::Aload_0,
        Instruction::Iload_1,
        Instruction::Aload_2,
        Instruction::Invokestatic(m_aastore_helper),
        Instruction::Return,
        // handler 1 (IOException)
        Instruction::Pop,
        Instruction::Return,
        // handler 2 (Exception)
        Instruction::Pop,
        Instruction::Return,
    ];
    let apcs: Vec<usize> = Instruction::with_offsets(&aastore_root_code)
        .map(|(p, _)| p)
        .collect();
    let ah1 = u16::try_from(apcs[5])?;
    let ah2 = u16::try_from(apcs[7])?;
    let aastore_root = make_method(
        &mut pool,
        "aastoreTwoHandlers",
        "([Ljava/lang/Object;ILjava/lang/Object;)V",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        aastore_root_code,
        vec![
            ExceptionTableEntry {
                range_pc: 0..ah1,
                handler_pc: ah1,
                catch_type: io_exc,
            },
            ExceptionTableEntry {
                range_pc: 0..ah1,
                handler_pc: ah2,
                catch_type: exc_class,
            },
        ],
    )?;

    // 14b. True zero-root leaf `(II)I` with ZERO calls & ZERO loops (`is_leaf_frame == true`, `capacity == 0`)
    //      doing `idiv` -> hits `shadow.rs:348-352` (native) and `shadow.rs:284-288` (wasm32)!
    let pure_div_leaf = make_method(
        &mut pool,
        "pureDivLeaf",
        "(II)I",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        vec![
            Instruction::Iload_0,
            Instruction::Iload_1,
            Instruction::Idiv,
            Instruction::Ireturn,
        ],
        Vec::new(),
    )?;

    // 14c. Synchronized instance Wasm32 method with 7 entry args calling `ext()` (body coop yield creates
    //      small `deopt_vals_slot` for 1 live local, then entry `monitorenter` CoopYield grows it for 7 args!)
    let sync_coop_grow = make_method(
        &mut pool,
        "syncCoopGrow",
        "(IIIIII)I",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::SYNCHRONIZED,
        vec![
            Instruction::Invokestatic(m_ext),
            Instruction::Iload_1,
            Instruction::Ireturn,
        ],
        Vec::new(),
    )?;

    let cf = ClassFile {
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: pool,
        this_class,
        methods: vec![aastore_root, aastore_helper, pure_div_leaf, sync_coop_grow],
        ..Default::default()
    };

    struct FinalInl<'a> {
        cf: &'a ClassFile<'static>,
        m_aastore_helper: u16,
    }
    impl InlineProvider for FinalInl<'_> {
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
            if cp_index == self.m_aastore_helper {
                f(
                    self.cf,
                    &self.cf.methods[1],
                    0x1000,
                    0x2F01,
                    InlineCalleeKind::Direct,
                    None,
                );
                true
            } else {
                false
            }
        }
    }

    let inl = FinalInl {
        cf: &cf,
        m_aastore_helper,
    };
    let w_aa = FastCompiler::compile_wasm_bytes_with_inliner(
        &cf,
        &cf.methods[0],
        0x1000,
        0x2F00,
        TEST_HEAP,
        &wasm_helper_slots(),
        &inl,
        true,
    )?;
    assert_ne!(w_aa.wasm_bytes, [] as [u8; 0]);

    let f_div = compiler.compile_with_inliner(
        &cf,
        &cf.methods[2],
        0x1000,
        0x2F02,
        TEST_HEAP,
        &syms,
        &inl,
    )?;
    assert!(f_div.code_bytes() > 0);
    let w_div = FastCompiler::compile_wasm_bytes_with_inliner(
        &cf,
        &cf.methods[2],
        0x1000,
        0x2F02,
        TEST_HEAP,
        &wasm_helper_slots(),
        &inl,
        true,
    )?;
    assert_ne!(w_div.wasm_bytes, [] as [u8; 0]);

    let w_sync = FastCompiler::compile_wasm_bytes_with_inliner(
        &cf,
        &cf.methods[3],
        0x1000,
        0x2F03,
        TEST_HEAP,
        &wasm_helper_slots(),
        &inl,
        true,
    )?;
    assert_ne!(w_sync.wasm_bytes, [] as [u8; 0]);
    Ok(())
}
