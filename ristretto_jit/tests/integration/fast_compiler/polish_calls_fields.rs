#![expect(
    clippy::items_after_statements,
    clippy::similar_names,
    clippy::too_many_lines,
    reason = "focused coverage integration tests define local InlineProvider fixtures and synthetic bytecode"
)]

use super::{TEST_HEAP_ABI as TEST_HEAP, stub_symbols};
use ristretto_classfile::attributes::{
    ArrayType, Attribute, ExceptionTableEntry, Instruction, MaxLocals, MaxStack,
};
use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, Method, MethodAccessFlags};
use ristretto_jit::Result;
use ristretto_jit::fast::{
    BundledCalleeCallback, FastCompiler, FastFieldKind, InlineCalleeCallback, InlineCalleeKind,
    InlineProvider, ResolvedAllocInfo, ResolvedFieldLayout, ResolvedIndyTarget,
    ResolvedInstanceField, ResolvedStaticField, SpeculativeCalleeCallback, symbols,
};
use std::sync::Arc;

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
fn throw_only_fields_arrays_ea_all_kinds_and_ifnull_scalar() -> Result<()> {
    let compiler = FastCompiler::new()?;
    let syms = stub_symbols();

    // 1. Entry-block throw-only method (bci=0, !reaches_return, Tier-1 -> never cut by ColdThrow!)
    //    Hits in_throw_only_bytecode paths in fields.rs (Getfield, Getstatic) and array_alloc.rs (Newarray)!
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("ThrowOnlyCov")?;
        let f_unres = pool.add_field_ref(this_class, "errField", "Ljava/lang/RuntimeException;")?;
        let fs_unres =
            pool.add_field_ref(this_class, "staticErr", "Ljava/lang/RuntimeException;")?;
        let f_bool_arr = pool.add_field_ref(this_class, "flags", "[Z")?;

        // Throw-only method: unresolved getfield + unresolved getstatic + const & dyn newarray + athrow
        let m_throw = make_method(
            &mut pool,
            "alwaysThrows",
            "(I)V",
            MethodAccessFlags::PUBLIC,
            vec![
                Instruction::Iconst_4,
                Instruction::Newarray(ArrayType::Int),
                Instruction::Pop,
                Instruction::Iload_1,
                Instruction::Newarray(ArrayType::Byte),
                Instruction::Pop,
                Instruction::Aload_0,
                Instruction::Getfield(f_unres),
                Instruction::Pop,
                Instruction::Getstatic(fs_unres),
                Instruction::Athrow,
            ],
            Vec::new(),
        )?;
        // Unresolved `[Z` getfield in returning method (hits fields.rs L517-518!)
        let m_bool = make_method(
            &mut pool,
            "getBoolArr",
            "()[Z",
            MethodAccessFlags::PUBLIC,
            vec![
                Instruction::Aload_0,
                Instruction::Getfield(f_bool_arr),
                Instruction::Areturn,
            ],
            Vec::new(),
        )?;
        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![m_throw, m_bool],
            ..Default::default()
        };
        let f0 = compiler.compile_with_inliner(
            &cf,
            &cf.methods[0],
            0x1000,
            0x2000,
            TEST_HEAP,
            &syms,
            &NoInline,
        )?;
        assert!(f0.code_bytes() > 0);
        let f1 = compiler.compile_with_inliner(
            &cf,
            &cf.methods[1],
            0x1000,
            0x2001,
            TEST_HEAP,
            &syms,
            &NoInline,
        )?;
        assert!(f1.code_bytes() > 0);
    }

    // 2. EA scalar-replaced object with ALL primitive field kinds (Boolean, Byte, Char, Short, Int,
    //    Long, Float, Double, Ref), reading Long/Float/Double from scalar (fields.rs L294-296,
    //    array_alloc.rs L660-663), `ifnull` on scalar object (instructions.rs L402-408), AND
    //    CHA-fallback rematerialization of all narrow/wide kinds (speculative.rs L87-108)!
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("EaAllKinds")?;
        let box_class = pool.add_class("AllKindsBox")?;
        let obj_init = pool.add_method_ref(box_class, "<init>", "()V")?;
        let m_cha = pool.add_method_ref(this_class, "chaTarget", "(LAllKindsBox;)I")?;
        let f_z = pool.add_field_ref(box_class, "fz", "Z")?;
        let f_b = pool.add_field_ref(box_class, "fb", "B")?;
        let f_c = pool.add_field_ref(box_class, "fc", "C")?;
        let f_s = pool.add_field_ref(box_class, "fs", "S")?;
        let f_i = pool.add_field_ref(box_class, "fi", "I")?;
        let f_j = pool.add_field_ref(box_class, "fj", "J")?;
        let f_f = pool.add_field_ref(box_class, "ff", "F")?;
        let f_d = pool.add_field_ref(box_class, "fd", "D")?;
        let f_r = pool.add_field_ref(box_class, "fr", "Ljava/lang/Object;")?;

        // CHA callee reads all fields from arg1 (scalar-replaced when inlined, rematerialized on CHA fallback!)
        let cha_callee = make_method(
            &mut pool,
            "chaTarget",
            "(LAllKindsBox;)I",
            MethodAccessFlags::PUBLIC,
            vec![
                Instruction::Aload_1,
                Instruction::Getfield(f_z),
                Instruction::Aload_1,
                Instruction::Getfield(f_b),
                Instruction::Iadd,
                Instruction::Aload_1,
                Instruction::Getfield(f_c),
                Instruction::Iadd,
                Instruction::Aload_1,
                Instruction::Getfield(f_s),
                Instruction::Iadd,
                Instruction::Aload_1,
                Instruction::Getfield(f_i),
                Instruction::Iadd,
                Instruction::Aload_1,
                Instruction::Getfield(f_j),
                Instruction::L2i,
                Instruction::Iadd,
                Instruction::Aload_1,
                Instruction::Getfield(f_f),
                Instruction::F2i,
                Instruction::Iadd,
                Instruction::Aload_1,
                Instruction::Getfield(f_d),
                Instruction::D2i,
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
        let caller_code = vec![
            Instruction::New(box_class),
            Instruction::Dup,
            Instruction::Invokespecial(obj_init),
            Instruction::Astore_1,
            // Test `ifnull` on provably non-null scalar-replaced object!
            Instruction::Aload_1,
            Instruction::Ifnull(4), // skip 1-byte nop if null (never taken)
            Instruction::Nop,
            // Write all field kinds
            Instruction::Aload_1,
            Instruction::Iconst_1,
            Instruction::Putfield(f_z),
            Instruction::Aload_1,
            Instruction::Bipush(7),
            Instruction::Putfield(f_b),
            Instruction::Aload_1,
            Instruction::Sipush(65),
            Instruction::Putfield(f_c),
            Instruction::Aload_1,
            Instruction::Sipush(123),
            Instruction::Putfield(f_s),
            Instruction::Aload_1,
            Instruction::Iconst_5,
            Instruction::Putfield(f_i),
            Instruction::Aload_1,
            Instruction::Lconst_1,
            Instruction::Putfield(f_j),
            Instruction::Aload_1,
            Instruction::Fconst_1,
            Instruction::Putfield(f_f),
            Instruction::Aload_1,
            Instruction::Dconst_1,
            Instruction::Putfield(f_d),
            Instruction::Aload_1,
            Instruction::Aconst_null,
            Instruction::Putfield(f_r),
            // Pass scalar-replaced box to CHA-speculative virtual call -> triggers rematerialization
            // of ALL field kinds on the CHA invalidated fallback block!
            Instruction::Aload_0,
            Instruction::Aload_1,
            Instruction::Invokevirtual(m_cha),
            Instruction::Ireturn,
        ];
        let caller = make_method(
            &mut pool,
            "run",
            "()I",
            MethodAccessFlags::PUBLIC,
            caller_code,
            Vec::new(),
        )?;
        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![caller, ctor_noop, cha_callee],
            ..Default::default()
        };

        struct AllKindsEaInliner<'a> {
            cf: &'a ClassFile<'static>,
            box_class: u16,
            obj_init: u16,
            m_cha: u16,
            fields: [(u16, u32, FastFieldKind); 9],
        }
        impl InlineProvider for AllKindsEaInliner<'_> {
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
                if cp_index == self.obj_init {
                    f(
                        self.cf,
                        &self.cf.methods[1],
                        0x1000,
                        0x2101,
                        InlineCalleeKind::Direct,
                        None,
                    );
                    true
                } else if cp_index == self.m_cha {
                    f(
                        self.cf,
                        &self.cf.methods[2],
                        0x1000,
                        0x2102,
                        InlineCalleeKind::ChaSpeculative,
                        None,
                    );
                    true
                } else {
                    false
                }
            }
            fn resolve_alloc_info(&self, _: usize, cp: u16) -> Option<ResolvedAllocInfo> {
                if cp != self.box_class {
                    return None;
                }
                Some(ResolvedAllocInfo {
                    type_id: 91,
                    alloc_size: 72,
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
                let &(_, off, kind) = self.fields.iter().find(|&&(c, _, _)| c == cp)?;
                Some(ResolvedInstanceField {
                    byte_offset: off,
                    field_kind: kind,
                    is_volatile: false,
                    is_final: false,
                    trust_final: false,
                    in_arena: true,
                    declaring_class_ptr: 0x1000,
                    owner: None,
                })
            }
        }
        let inliner = AllKindsEaInliner {
            cf: &cf,
            box_class,
            obj_init,
            m_cha,
            fields: [
                (f_z, 16, FastFieldKind::Boolean),
                (f_b, 17, FastFieldKind::Byte),
                (f_c, 18, FastFieldKind::Char),
                (f_s, 20, FastFieldKind::Short),
                (f_i, 24, FastFieldKind::Int),
                (f_j, 32, FastFieldKind::Long),
                (f_f, 40, FastFieldKind::Float),
                (f_d, 48, FastFieldKind::Double),
                (f_r, 56, FastFieldKind::Reference),
            ],
        };
        // Compile on BOTH native and Wasm32 (hits Wasm32 CHA fallback remat + record_all_preexisting_cha_verified!)
        let nat = compiler.compile_with_inliner(
            &cf,
            &cf.methods[0],
            0x1000,
            0x2000,
            TEST_HEAP,
            &syms,
            &inliner,
        )?;
        assert!(nat.code_bytes() > 0);
        let wasm = FastCompiler::compile_wasm_bytes_with_inliner(
            &cf,
            &cf.methods[0],
            0x1000,
            0x2000,
            TEST_HEAP,
            &wasm_helper_slots(),
            &inliner,
            false,
        )?;
        assert_ne!(wasm.wasm_bytes, [] as [u8; 0]);
    }

    Ok(())
}

#[test]
fn partial_inline_cha_wasm_sync_callee_recursive_self_bundle_and_try_indy() -> Result<()> {
    let compiler = FastCompiler::new()?;
    let syms = stub_symbols();

    // 1. Partial-inline with CHA guard on Wasm32 (hits speculative.rs L694-735 + L794-800!)
    //    plus inlined `synchronized` callee on Wasm32 (hits inlining.rs L644-666!)
    //    plus inlined callee called with non-empty caller operand stack (hits inlining.rs L318-319!)
    //    plus synchronized caller with ColdThrow deopt (hits emit_ctx.rs L437-438, L504-508!).
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("PartialSyncCov")?;
        let m_pf = pool.add_method_ref(this_class, "partFloat", "(I)F")?;
        let m_pd = pool.add_method_ref(this_class, "partDouble", "(I)D")?;
        let m_pl = pool.add_method_ref(this_class, "partLong", "(I)J")?;
        let m_sync = pool.add_method_ref(this_class, "syncHelper", "(I)I")?;
        let m_slow = pool.add_method_ref(this_class, "bigFallback", "(I)I")?;
        let f_exc = pool.add_field_ref(this_class, "exc", "Ljava/lang/RuntimeException;")?;

        // Helper for big fallback (makes partial-inline trigger on fast early return!)
        let mut part_float_code = vec![
            Instruction::Iload_1,
            Instruction::Ifne(5),
            Instruction::Fconst_1,
            Instruction::Freturn,
        ];
        // Pad slow tail so full inline exceeds trivial threshold -> triggers partial early-return inline!
        for _ in 0..80 {
            part_float_code.push(Instruction::Iload_1);
            part_float_code.push(Instruction::Invokestatic(m_slow));
            part_float_code.push(Instruction::Pop);
        }
        part_float_code.push(Instruction::Fconst_2);
        part_float_code.push(Instruction::Freturn);
        let m_part_f = make_method(
            &mut pool,
            "partFloat",
            "(I)F",
            MethodAccessFlags::PUBLIC,
            part_float_code,
            Vec::new(),
        )?;

        let mut part_double_code = vec![
            Instruction::Iload_1,
            Instruction::Ifne(5),
            Instruction::Dconst_1,
            Instruction::Dreturn,
        ];
        for _ in 0..80 {
            part_double_code.push(Instruction::Iload_1);
            part_double_code.push(Instruction::Invokestatic(m_slow));
            part_double_code.push(Instruction::Pop);
        }
        part_double_code.push(Instruction::Dconst_0);
        part_double_code.push(Instruction::Dreturn);
        let m_part_d = make_method(
            &mut pool,
            "partDouble",
            "(I)D",
            MethodAccessFlags::PUBLIC,
            part_double_code,
            Vec::new(),
        )?;

        let mut part_long_code = vec![
            Instruction::Iload_1,
            Instruction::Ifne(5),
            Instruction::Lconst_1,
            Instruction::Lreturn,
        ];
        for _ in 0..80 {
            part_long_code.push(Instruction::Iload_1);
            part_long_code.push(Instruction::Invokestatic(m_slow));
            part_long_code.push(Instruction::Pop);
        }
        part_long_code.push(Instruction::Lconst_0);
        part_long_code.push(Instruction::Lreturn);
        let m_part_l = make_method(
            &mut pool,
            "partLong",
            "(I)J",
            MethodAccessFlags::PUBLIC,
            part_long_code,
            Vec::new(),
        )?;

        // Synchronized callee that does a division (can throw / unwind inside sync callee on wasm32!)
        let m_sync_callee = make_method(
            &mut pool,
            "syncHelper",
            "(I)I",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::SYNCHRONIZED,
            vec![
                Instruction::Bipush(100),
                Instruction::Iload_1,
                Instruction::Idiv,
                Instruction::Ireturn,
            ],
            Vec::new(),
        )?;

        // Caller: invokes all three partial-inline CHA callees + synchronized callee with live value on stack!
        let caller = make_method(
            &mut pool,
            "drive",
            "(I)I",
            MethodAccessFlags::PUBLIC,
            vec![
                Instruction::Iload_1, // keep extra value on caller operand stack across inlined call!
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Invokevirtual(m_pf),
                Instruction::F2i,
                Instruction::Iadd,
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Invokevirtual(m_pd),
                Instruction::D2i,
                Instruction::Iadd,
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Invokevirtual(m_pl),
                Instruction::L2i,
                Instruction::Iadd,
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Invokevirtual(m_sync),
                Instruction::Iadd,
                Instruction::Ireturn,
            ],
            Vec::new(),
        )?;

        // Synchronized caller with ColdThrow deopt (saves sync_monitor_obj on deopt!)
        let sync_deopt_caller = make_method(
            &mut pool,
            "syncColdThrow",
            "(I)I",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::SYNCHRONIZED,
            vec![
                Instruction::Iload_1,
                Instruction::Ifne(5),
                Instruction::Iconst_1,
                Instruction::Ireturn,
                Instruction::Aload_0,
                Instruction::Getfield(f_exc),
                Instruction::Athrow,
            ],
            Vec::new(),
        )?;

        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![
                caller,            // 0
                m_part_f,          // 1
                m_part_d,          // 2
                m_part_l,          // 3
                m_sync_callee,     // 4
                sync_deopt_caller, // 5
            ],
            ..Default::default()
        };

        struct PartialSyncInliner<'a> {
            cf: &'a ClassFile<'static>,
            m_pf: u16,
            m_pd: u16,
            m_pl: u16,
            m_sync: u16,
        }
        impl InlineProvider for PartialSyncInliner<'_> {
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
                let (idx, kind) = if cp_index == self.m_pf {
                    (1, InlineCalleeKind::ChaSpeculative)
                } else if cp_index == self.m_pd {
                    (2, InlineCalleeKind::ChaSpeculative)
                } else if cp_index == self.m_pl {
                    (3, InlineCalleeKind::ChaSpeculative)
                } else if cp_index == self.m_sync {
                    (4, InlineCalleeKind::Direct)
                } else {
                    return false;
                };
                f(
                    self.cf,
                    &self.cf.methods[idx],
                    0x1000,
                    0x2200 + idx,
                    kind,
                    None,
                );
                true
            }
        }
        let inliner = PartialSyncInliner {
            cf: &cf,
            m_pf,
            m_pd,
            m_pl,
            m_sync,
        };
        // Wasm32 compilation hits partial-inline CallIc::INLINED guard + inlined sync callee coop check!
        let w = FastCompiler::compile_wasm_bytes_with_inliner(
            &cf,
            &cf.methods[0],
            0x1000,
            0x2000,
            TEST_HEAP,
            &wasm_helper_slots(),
            &inliner,
            false,
        )?;
        assert_ne!(w.wasm_bytes, [] as [u8; 0]);
        // Native compilation of both drive and syncColdThrow (also covers Tier-2 deopt on sync method!)
        let n0 = compiler.compile_with_inliner(
            &cf,
            &cf.methods[0],
            0x1000,
            0x2000,
            TEST_HEAP,
            &syms,
            &inliner,
        )?;
        assert!(n0.code_bytes() > 0);
        let n5 = compiler.compile_with_inliner(
            &cf,
            &cf.methods[5],
            0x1000,
            0x2005,
            TEST_HEAP,
            &syms,
            &inliner,
        )?;
        assert!(n5.code_bytes() > 0);
    }

    // 2. Wasm32 recursive bundled self-call (wasm_func_idx == 0 -> use_native_abi == false!)
    //    both <= MAX_REG_ARGS with (Object, Int, Long, Float, Double) AND > MAX_REG_ARGS (8 args)!
    //    Hits inlining.rs L848-854 & L884-917 (~40 lines!).
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("WasmSelfBundle")?;
        let m_reg = pool.add_method_ref(this_class, "recReg", "(IJFD)I")?;
        let m_wide = pool.add_method_ref(this_class, "recWide", "(IIIIIIII)I")?;

        let rec_reg = make_method(
            &mut pool,
            "recReg",
            "(IJFD)I",
            MethodAccessFlags::PUBLIC,
            vec![
                Instruction::Iload_1,
                Instruction::Ifgt(5),
                Instruction::Iconst_0,
                Instruction::Ireturn,
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Iconst_1,
                Instruction::Isub,
                Instruction::Lload_2,
                Instruction::Fload(4),
                Instruction::Dload(5),
                Instruction::Invokevirtual(m_reg),
                Instruction::Ireturn,
            ],
            Vec::new(),
        )?;
        let rec_wide = make_method(
            &mut pool,
            "recWide",
            "(IIIIIIII)I",
            MethodAccessFlags::PUBLIC,
            vec![
                Instruction::Iload_1,
                Instruction::Ifgt(5),
                Instruction::Iconst_0,
                Instruction::Ireturn,
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Iconst_1,
                Instruction::Isub,
                Instruction::Iload_2,
                Instruction::Iload_3,
                Instruction::Iload(4),
                Instruction::Iload(5),
                Instruction::Iload(6),
                Instruction::Iload(7),
                Instruction::Iload(8),
                Instruction::Invokevirtual(m_wide),
                Instruction::Ireturn,
            ],
            Vec::new(),
        )?;
        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![rec_reg, rec_wide],
            ..Default::default()
        };
        struct SelfBundleInliner<'a> {
            cf: &'a ClassFile<'static>,
            method_idx: usize,
            method_ptr: usize,
        }
        impl InlineProvider for SelfBundleInliner<'_> {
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
                // Speculative target is SELF (class_ptr=0x1000, method_ptr=self.method_ptr) ->
                // recursive -> cannot inline -> bundles to wasm_func_idx == 0!
                f(
                    100,
                    self.cf,
                    &self.cf.methods[self.method_idx],
                    0x1000,
                    self.method_ptr,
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
                if method_ptr == self.method_ptr {
                    f(self.cf, &self.cf.methods[self.method_idx]);
                    true
                } else {
                    false
                }
            }
        }
        for (idx, mptr) in [(0usize, 0x2000usize), (1, 0x2001)] {
            let inl = SelfBundleInliner {
                cf: &cf,
                method_idx: idx,
                method_ptr: mptr,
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

    // 3. Indy Construct & DirectCall inside try/catch catching NPE/AIOOBE -> hits
    //    calls.rs (L259-262, L1072-1079, L1188-1191, L1341-1348, L1393-1395),
    //    pipeline.rs (L1706-1727 lazy_npe/lazy_aioobe!), emit_ctx.rs (L770-776, L800-806),
    //    and array_alloc.rs (L448-455 shared AIOOBE on array store!).
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("IndyTryCov")?;
        let exc_class = pool.add_class("java/lang/Exception")?;
        let box_class = pool.add_class("IndyBox")?;
        let f_arr = pool.add_field_ref(box_class, "arr", "[I")?;
        let indy_ctor_cp = pool.add_invoke_dynamic(0, "make", "([II)LIndyBox;")?;
        let indy_dir_cp = pool.add_invoke_dynamic(1, "apply", "([II)Ljava/lang/Object;")?;

        // Indy constructor writes into array (can throw NPE + AIOOBE!)
        let ctor_m = make_method(
            &mut pool,
            "<init>",
            "([II)V",
            MethodAccessFlags::PUBLIC,
            vec![
                Instruction::Aload_0,
                Instruction::Aload_1,
                Instruction::Putfield(f_arr),
                Instruction::Aload_1,
                Instruction::Iload_2,
                Instruction::Iconst_5,
                Instruction::Iastore, // triggers shared AIOOBE & NPE inside try!
                Instruction::Return,
            ],
            Vec::new(),
        )?;
        // Indy direct target reads array & returns non-null object (applies VobjRefFact!)
        let dir_m = make_method(
            &mut pool,
            "applyDirect",
            "([II)Ljava/lang/Object;",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            vec![
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Iaload,
                Instruction::Pop,
                Instruction::Aload_0,
                Instruction::Areturn,
            ],
            Vec::new(),
        )?;

        let try_caller_code = vec![
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Invokedynamic(indy_ctor_cp),
            Instruction::Pop,
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Invokedynamic(indy_dir_cp),
            Instruction::Areturn,
            // Catch handler
            Instruction::Pop,
            Instruction::Aconst_null,
            Instruction::Areturn,
        ];
        let pcs: Vec<usize> = Instruction::with_offsets(&try_caller_code)
            .map(|(p, _)| p)
            .collect();
        let h_pc = u16::try_from(pcs[try_caller_code.len() - 3])?;
        let try_caller = make_method(
            &mut pool,
            "callBoth",
            "([II)Ljava/lang/Object;",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            try_caller_code,
            vec![ExceptionTableEntry {
                range_pc: 0..h_pc,
                handler_pc: h_pc,
                catch_type: exc_class,
            }],
        )?;
        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![try_caller, ctor_m, dir_m],
            ..Default::default()
        };

        struct IndyTryInliner<'a> {
            cf: &'a ClassFile<'static>,
            f_arr: u16,
            tier4: bool,
        }
        impl InlineProvider for IndyTryInliner<'_> {
            fn is_tier2(&self) -> bool {
                true
            }
            fn is_mega_specialized(&self) -> bool {
                self.tier4
            }
            fn mega_profile_threshold(&self) -> Option<u32> {
                if self.tier4 { None } else { Some(500) }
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
                if bci == 2 {
                    Some(ResolvedIndyTarget::Construct {
                        alloc_info: ResolvedAllocInfo {
                            type_id: 66,
                            alloc_size: 24,
                            is_initialized: true,
                            is_finalizable: false,
                            is_reference_subclass: false,
                            fields: vec![ResolvedFieldLayout {
                                byte_offset: 16,
                                kind: FastFieldKind::Reference,
                                is_volatile: false,
                            }],
                            owner: None,
                        },
                        ctor_class_ptr: 0x1000,
                        ctor_method_ptr: 0x2301,
                        owner: None,
                    })
                } else if bci == 10 {
                    Some(ResolvedIndyTarget::DirectCall {
                        target_class_ptr: 0x1000,
                        target_method_ptr: 0x2302,
                        has_receiver_null_check: true,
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
                if method_ptr == 0x2301 {
                    f(
                        self.cf,
                        &self.cf.methods[1],
                        0x1000,
                        0x2301,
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
                if method_ptr == 0x2302 {
                    f(
                        self.cf,
                        &self.cf.methods[2],
                        0x1000,
                        0x2302,
                        InlineCalleeKind::Direct,
                        None,
                    );
                    true
                } else {
                    false
                }
            }
            fn resolve_instance_field(&self, _: usize, cp: u16) -> Option<ResolvedInstanceField> {
                (cp == self.f_arr).then_some(ResolvedInstanceField {
                    byte_offset: 16,
                    field_kind: FastFieldKind::Reference,
                    is_volatile: false,
                    is_final: false,
                    trust_final: false,
                    in_arena: true,
                    declaring_class_ptr: 0x1000,
                    owner: None,
                })
            }
        }
        // Compile both Tier-2/3 and Tier-4 (mega_specialized with threshold=None!) on native + wasm32!
        for tier4 in [false, true] {
            let inl = IndyTryInliner {
                cf: &cf,
                f_arr,
                tier4,
            };
            let nat = compiler.compile_with_inliner(
                &cf,
                &cf.methods[0],
                0x1000,
                0x2000,
                TEST_HEAP,
                &syms,
                &inl,
            )?;
            assert!(nat.code_bytes() > 0);
            let wasm = FastCompiler::compile_wasm_bytes_with_inliner(
                &cf,
                &cf.methods[0],
                0x1000,
                0x2000,
                TEST_HEAP,
                &wasm_helper_slots(),
                &inl,
                false,
            )?;
            assert_ne!(wasm.wasm_bytes, [] as [u8; 0]);
        }
    }

    Ok(())
}

#[test]
fn precount_wasm_bundle_fast_leaf_analysis_and_rollback_paths() -> Result<()> {
    // Covers:
    // - analysis.rs L89-90 (folded Ifge, Ifgt) & L1461-1551 (is_fast_leaf_wasm_callee: Ldc, Ldc_w,
    //   Ldc2_w, Getstatic primitive/ref/unresolved, Goto!)
    // - precount.rs L66-69 (depth 1..4), L261-264 (sync bundled), L271-272 (wasm T1 exc),
    //   L298-312 (bundled callee calling try/catch with loop), L341-344, L366-369, L397-399,
    //   L515-519, L551-568 (precount Err rollback!)
    // - plan_types.rs L203-211 (WasmBundleCollector::rollback), L450, L468, L479!
    // - wasm_bundle.rs L515-519, L621-622, L705!
    // - shadow.rs L234-238, L284-288, L348-352 (zero-root shadow frame with loop + call + try/catch)!
    let compiler = FastCompiler::new()?;
    let syms = stub_symbols();

    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("PrecountBundleCov")?;
    let exc_class = pool.add_class("java/lang/Exception")?;
    let int_cp = pool.add_integer(42)?;
    let flt_cp = pool.add_float(1.5)?;
    let str_cp = pool.add_string("hello")?;
    let lng_cp = pool.add_long(123_456_789)?;
    let dbl_cp = pool.add_double(2.5)?;
    let fs_int = pool.add_field_ref(this_class, "sInt", "I")?;
    let fs_ref = pool.add_field_ref(this_class, "sObj", "Ljava/lang/Object;")?;
    let fs_unres = pool.add_field_ref(this_class, "sUnres", "I")?;

    let m_bundle_a = pool.add_method_ref(this_class, "bundleA", "(I)I")?;
    let m_leaf_ok = pool.add_method_ref(this_class, "leafOk", "(I)I")?;
    let m_leaf_str = pool.add_method_ref(this_class, "leafStr", "(I)I")?;
    let m_leaf_ref = pool.add_method_ref(this_class, "leafRef", "(I)I")?;
    let m_leaf_unres = pool.add_method_ref(this_class, "leafUnres", "(I)I")?;
    let m_sync_sub = pool.add_method_ref(this_class, "syncSub", "(I)I")?;
    let m_try_loop = pool.add_method_ref(this_class, "tryLoop", "(I)I")?;
    let m_bad_jsr = pool.add_method_ref(this_class, "badJsr", "(I)I")?;
    let m_depth1 = pool.add_method_ref(this_class, "depth1", "(I)I")?;
    let m_depth2 = pool.add_method_ref(this_class, "depth2", "(I)I")?;
    let m_depth3 = pool.add_method_ref(this_class, "depth3", "(I)I")?;
    let m_depth4 = pool.add_method_ref(this_class, "depth4", "(I)I")?;

    // Fast-leaf callee using Ldc(int), Ldc_w(float), Ldc2_w(long & double), Getstatic(resolved int), Goto, folded Ifge & Ifgt!
    let leaf_ok = make_method(
        &mut pool,
        "leafOk",
        "(I)I",
        MethodAccessFlags::PUBLIC,
        vec![
            Instruction::Iconst_1,
            Instruction::Ifge(4),
            Instruction::Nop,
            Instruction::Iconst_1,
            Instruction::Ifgt(4),
            Instruction::Nop,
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
            Instruction::Goto(3),
            Instruction::Ireturn,
        ],
        Vec::new(),
    )?;
    // Callees rejected by is_fast_leaf_wasm_callee: Ldc(String), Getstatic(Object), Getstatic(unresolved)
    let leaf_str = make_method(
        &mut pool,
        "leafStr",
        "(I)I",
        MethodAccessFlags::PUBLIC,
        vec![
            Instruction::Ldc(u8::try_from(str_cp)?),
            Instruction::Pop,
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
    let sync_sub = make_method(
        &mut pool,
        "syncSub",
        "(I)I",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::SYNCHRONIZED,
        vec![
            Instruction::Iload_1,
            Instruction::Iconst_1,
            Instruction::Iadd,
            Instruction::Ireturn,
        ],
        Vec::new(),
    )?;
    let try_loop = make_method(
        &mut pool,
        "tryLoop",
        "(I)I",
        MethodAccessFlags::PUBLIC,
        vec![
            Instruction::Iload_1,
            Instruction::Ifle(9),
            Instruction::Iinc(1, -1),
            Instruction::Goto(-7),
            Instruction::Iload_1,
            Instruction::Ireturn,
            Instruction::Pop,
            Instruction::Iconst_0,
            Instruction::Ireturn,
        ],
        vec![ExceptionTableEntry {
            range_pc: 0..10,
            handler_pc: 11,
            catch_type: exc_class,
        }],
    )?;
    let bad_jsr = Method {
        access_flags: MethodAccessFlags::PUBLIC,
        name_index: pool.add_utf8("badJsr")?,
        descriptor_index: pool.add_utf8("(I)I")?,
        attributes: vec![Attribute::Code {
            name_index: pool.add_utf8("Code")?,
            max_stack: 2,
            max_locals: 3,
            code: vec![
                Instruction::Jsr(3),
                Instruction::Astore_1,
                Instruction::Ret(1),
                Instruction::Iconst_0,
                Instruction::Ireturn,
            ],
            exception_table: Vec::new(),
            attributes: Vec::new(),
        }],
    };

    // Bundled callee A makes speculative calls to syncSub, tryLoop, leafOk, leafStr, leafRef, leafUnres, badJsr
    let bundle_a = make_method(
        &mut pool,
        "bundleA",
        "(I)I",
        MethodAccessFlags::PUBLIC,
        vec![
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Invokevirtual(m_leaf_ok),
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Invokevirtual(m_leaf_str),
            Instruction::Iadd,
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Invokevirtual(m_leaf_ref),
            Instruction::Iadd,
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Invokevirtual(m_leaf_unres),
            Instruction::Iadd,
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Invokevirtual(m_sync_sub),
            Instruction::Iadd,
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Invokevirtual(m_try_loop),
            Instruction::Iadd,
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Invokevirtual(m_bad_jsr),
            Instruction::Iadd,
            Instruction::Ireturn,
        ],
        Vec::new(),
    )?;

    // Deep chain depth1 -> depth2 -> depth3 -> depth4 (hits inline depth 1, 2, 3, 4 in precount.rs L66-69!)
    let d4 = make_method(
        &mut pool,
        "depth4",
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
    let d3 = make_method(
        &mut pool,
        "depth3",
        "(I)I",
        MethodAccessFlags::PUBLIC,
        vec![
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Invokevirtual(m_depth4),
            Instruction::Ireturn,
        ],
        Vec::new(),
    )?;
    let d2 = make_method(
        &mut pool,
        "depth2",
        "(I)I",
        MethodAccessFlags::PUBLIC,
        vec![
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Invokevirtual(m_depth3),
            Instruction::Ireturn,
        ],
        Vec::new(),
    )?;
    let d1 = make_method(
        &mut pool,
        "depth1",
        "(I)I",
        MethodAccessFlags::PUBLIC,
        vec![
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Invokevirtual(m_depth2),
            Instruction::Ireturn,
        ],
        Vec::new(),
    )?;

    // Root method calls bundleA (via speculative sync/bundled) and depth1
    let root = make_method(
        &mut pool,
        "root",
        "(I)I",
        MethodAccessFlags::PUBLIC,
        vec![
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Invokevirtual(m_bundle_a),
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Invokevirtual(m_depth1),
            Instruction::Iadd,
            Instruction::Ireturn,
        ],
        Vec::new(),
    )?;

    // Zero-root primitive method with loop + call + try/catch -> hits ALL 3 `else` arms of shadow.rs
    // (roots_slot == None during spill, spill_and_link, and emit_prologue)!
    let m_ext = pool.add_method_ref(this_class, "extPrim", "(I)I")?;
    // Byte offsets:
    // 0: iload_0 (1)
    // 1: ifle +12 -> 13 (3)
    // 4: iload_0 (1)
    // 5: invokestatic (3)
    // 8: pop (1)
    // 9: iinc 0, -1 (3)
    // 12: goto -12 -> 0 (3) -- wait: goto is at pc 12, 3 bytes -> next pc = 15!
    let mut zr_code = vec![
        Instruction::Iload_0,
        Instruction::Ifle(14),
        Instruction::Iload_0,
        Instruction::Invokestatic(m_ext),
        Instruction::Pop,
        Instruction::Iinc(0, -1),
        Instruction::Goto(-12),
        Instruction::Iload_0,
        Instruction::Ireturn,
        // handler
        Instruction::Pop,
        Instruction::Iconst_m1,
        Instruction::Ireturn,
    ];
    let zr_pcs: Vec<usize> = Instruction::with_offsets(&zr_code)
        .map(|(p, _)| p)
        .collect();
    let zr_exit_pc = zr_pcs[7];
    let zr_handler_pc = zr_pcs[9];
    zr_code[1] = Instruction::Ifle(i16::try_from(zr_exit_pc - zr_pcs[1])?);
    zr_code[6] = Instruction::Goto(-i16::try_from(zr_pcs[6])?);
    let zero_root_loop_try = make_method(
        &mut pool,
        "zeroRootLoopTry",
        "(I)I",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        zr_code,
        vec![ExceptionTableEntry {
            range_pc: 0..u16::try_from(zr_exit_pc)?,
            handler_pc: u16::try_from(zr_handler_pc)?,
            catch_type: exc_class,
        }],
    )?;

    let cf = ClassFile {
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: pool,
        this_class,
        methods: vec![
            root,               // 0
            bundle_a,           // 1
            leaf_ok,            // 2
            leaf_str,           // 3
            leaf_ref,           // 4
            leaf_unres,         // 5
            sync_sub,           // 6
            try_loop,           // 7
            bad_jsr,            // 8
            d1,                 // 9
            d2,                 // 10
            d3,                 // 11
            d4,                 // 12
            zero_root_loop_try, // 13
        ],
        ..Default::default()
    };

    struct BundleCovInliner<'a> {
        cf: &'a ClassFile<'static>,
        is_t2: bool,
        fs_int: u16,
        fs_ref: u16,
        cps: [u16; 12],
    }
    impl InlineProvider for BundleCovInliner<'_> {
        fn is_tier2(&self) -> bool {
            self.is_t2
        }
        fn is_mega_specialized(&self) -> bool {
            self.is_t2
        }
        fn has_bundled_mega_callee(&self) -> bool {
            self.is_t2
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
            cp: u16,
            f: &mut SpeculativeCalleeCallback<'_>,
        ) -> usize {
            if let Some(pos) = self.cps.iter().position(|&c| c == cp) {
                let midx = pos + 1;
                let owner: Option<Arc<dyn std::any::Any + Send + Sync>> = Some(Arc::new(midx));
                f(
                    100 + u32::try_from(midx).unwrap_or(0),
                    self.cf,
                    &self.cf.methods[midx],
                    0x1000,
                    0x2400 + midx,
                    owner,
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
            if let Some(midx) = method_ptr.checked_sub(0x2400)
                && let Some(m) = self.cf.methods.get(midx)
            {
                f(self.cf, m);
                return true;
            }
            false
        }
        fn resolve_static_field(&self, _: usize, cp: u16) -> Option<ResolvedStaticField> {
            (cp == self.fs_int || cp == self.fs_ref).then_some(ResolvedStaticField {
                cell_ptr: 0x5000,
                is_volatile: false,
                is_final: false,
                constant_bits: None,
                declaring_class_ptr: 0x1000,
                owner: None,
            })
        }
    }
    let cps = [
        m_bundle_a,
        m_leaf_ok,
        m_leaf_str,
        m_leaf_ref,
        m_leaf_unres,
        m_sync_sub,
        m_try_loop,
        m_bad_jsr,
        m_depth1,
        m_depth2,
        m_depth3,
        m_depth4,
    ];
    for is_t2 in [false, true] {
        let inl = BundleCovInliner {
            cf: &cf,
            is_t2,
            fs_int,
            fs_ref,
            cps,
        };
        let w = FastCompiler::compile_wasm_bytes_with_inliner(
            &cf,
            &cf.methods[0],
            0x1000,
            0x2000,
            TEST_HEAP,
            &wasm_helper_slots(),
            &inl,
            true,
        )?;
        assert_ne!(w.wasm_bytes, [] as [u8; 0]);
        let n = compiler.compile_with_inliner(
            &cf,
            &cf.methods[0],
            0x1000,
            0x2000,
            TEST_HEAP,
            &syms,
            &inl,
        )?;
        assert!(n.code_bytes() > 0);
    }

    // Zero-root primitive method with loop + call + try/catch (native + wasm32)
    let zr_n = compiler.compile_with_inliner(
        &cf,
        &cf.methods[13],
        0x1000,
        0x2013,
        TEST_HEAP,
        &syms,
        &NoInline,
    )?;
    assert!(zr_n.code_bytes() > 0);
    let zr_w = FastCompiler::compile_wasm_bytes_with_inliner(
        &cf,
        &cf.methods[13],
        0x1000,
        0x2013,
        TEST_HEAP,
        &wasm_helper_slots(),
        &NoInline,
        false,
    )?;
    assert_ne!(zr_w.wasm_bytes, [] as [u8; 0]);

    Ok(())
}

#[test]
fn ea_field_conflicts_bundled_target_escape_guarded_dec_and_upper_bound() -> Result<()> {
    // Covers:
    // - ea.rs L321-322 (conflicting field offset/kind on merged allocs -> mark_not_scalar)
    // - ea.rs L351-352 (conflicting checkcast target_tid on merged allocs -> mark_not_scalar)
    // - ea.rs L485-488 & ea/invariants.rs L306 (EA alloc passed to GuardedTargetBody::Bundled!)
    // - ea/invariants.rs L96 (scalar_int_upper_bound from `x & 7` stored in EA field!)
    // - ea/invariants.rs L586-590 (GuardedDec: `if (box.count > 0) box.count--;`)
    // - ea/invariants.rs L520/L548/L554/L561/L577 (IntWriteKind::Unknown guards)
    let compiler = FastCompiler::new()?;
    let syms = stub_symbols();

    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("EaConflictsCov")?;
    let box_a = pool.add_class("BoxA")?;
    let box_b = pool.add_class("BoxB")?;
    let ctor_a = pool.add_method_ref(box_a, "<init>", "()V")?;
    let ctor_b = pool.add_method_ref(box_b, "<init>", "()V")?;
    let f_a_int = pool.add_field_ref(box_a, "x", "I")?;
    let f_b_long = pool.add_field_ref(box_b, "y", "J")?;
    let m_bundled_sink = pool.add_method_ref(this_class, "syncSink", "(LBoxA;)I")?;

    let ctor_noop = make_method(
        &mut pool,
        "<init>",
        "()V",
        MethodAccessFlags::PUBLIC,
        vec![Instruction::Return],
        Vec::new(),
    )?;
    // Synchronized callee -> bundled (not inlined!) on wasm32 when called speculatively!
    let sync_sink = make_method(
        &mut pool,
        "syncSink",
        "(LBoxA;)I",
        MethodAccessFlags::PUBLIC | MethodAccessFlags::SYNCHRONIZED,
        vec![Instruction::Iconst_1, Instruction::Ireturn],
        Vec::new(),
    )?;

    // Method 0: Merged BoxA/BoxB with conflicting field offsets & checkcasts + GuardedDec + upper_bound!
    let m0_code = vec![
        // Allocate BoxA, store bounded int `arg0 & 7` -> scalar_int_upper_bound!
        Instruction::New(box_a),
        Instruction::Dup,
        Instruction::Invokespecial(ctor_a),
        Instruction::Astore_2,
        Instruction::Aload_2,
        Instruction::Iload_1,
        Instruction::Bipush(7),
        Instruction::Iand,
        Instruction::Putfield(f_a_int),
        // GuardedDec: if (box.x > 0) { box.x = box.x - 1; }
        Instruction::Aload_2,
        Instruction::Getfield(f_a_int),
        Instruction::Ifle(13),
        Instruction::Aload_2,
        Instruction::Aload_2,
        Instruction::Getfield(f_a_int),
        Instruction::Iconst_1,
        Instruction::Isub,
        Instruction::Putfield(f_a_int),
        // Allocate BoxA vs BoxB across branch -> merged in local 3 -> checkcast both -> field conflict!
        Instruction::Iload_1,
        Instruction::Ifeq(11),
        Instruction::New(box_a),
        Instruction::Dup,
        Instruction::Invokespecial(ctor_a),
        Instruction::Goto(8),
        Instruction::New(box_b),
        Instruction::Dup,
        Instruction::Invokespecial(ctor_b),
        Instruction::Astore_3,
        // Conflicting checkcasts on merged local 3
        Instruction::Aload_3,
        Instruction::Checkcast(box_a),
        Instruction::Checkcast(box_b),
        Instruction::Pop,
        // Pass local 2 to speculative bundled callee on wasm32 -> GuardedTargetBody::Bundled!
        Instruction::Aload_0,
        Instruction::Aload_2,
        Instruction::Invokevirtual(m_bundled_sink),
        Instruction::Aload_2,
        Instruction::Getfield(f_a_int),
        Instruction::Iadd,
        Instruction::Ireturn,
    ];
    // Fix branch offsets cleanly via Instruction::with_offsets!
    let mut fixed = m0_code;
    let pcs: Vec<usize> = Instruction::with_offsets(&fixed).map(|(p, _)| p).collect();
    // Ifle at index 11 -> jumps to index 18 (Iload_1)
    fixed[11] = Instruction::Ifle(i16::try_from(pcs[18] - pcs[11])?);
    // Ifeq at index 19 -> jumps to index 24 (New(box_b))
    fixed[19] = Instruction::Ifeq(i16::try_from(pcs[24] - pcs[19])?);
    // Goto at index 23 -> jumps to index 27 (Astore_3)
    fixed[23] = Instruction::Goto(i16::try_from(pcs[27] - pcs[23])?);

    let m0 = make_method(
        &mut pool,
        "eaConflicts",
        "(I)I",
        MethodAccessFlags::PUBLIC,
        fixed,
        Vec::new(),
    )?;

    // Method 1: Pure non-escaping BoxA with GuardedDec & upper_bound (stays scalar-replaced!)
    let mut m1_code = vec![
        Instruction::New(box_a),
        Instruction::Dup,
        Instruction::Invokespecial(ctor_a),
        Instruction::Astore_2,
        Instruction::Aload_2,
        Instruction::Iload_1,
        Instruction::Bipush(7),
        Instruction::Iand,
        Instruction::Putfield(f_a_int),
        // GuardedDec: `if (box.x > 0) box.x = box.x - 1;`
        Instruction::Aload_2,
        Instruction::Getfield(f_a_int),
        Instruction::Ifle(13),
        Instruction::Aload_2,
        Instruction::Aload_2,
        Instruction::Getfield(f_a_int),
        Instruction::Iconst_1,
        Instruction::Isub,
        Instruction::Putfield(f_a_int),
        // Read scalar field & return
        Instruction::Aload_2,
        Instruction::Getfield(f_a_int),
        Instruction::Ireturn,
    ];
    let pcs1: Vec<usize> = Instruction::with_offsets(&m1_code)
        .map(|(p, _)| p)
        .collect();
    m1_code[11] = Instruction::Ifle(i16::try_from(pcs1[18] - pcs1[11])?);
    let m1 = make_method(
        &mut pool,
        "eaGuardedDec",
        "(I)I",
        MethodAccessFlags::PUBLIC,
        m1_code,
        Vec::new(),
    )?;

    // Method 2: Merged BoxA/BoxB where BOTH flow into a single `Getfield(f_b_long)` site
    // (offset 24 on BoxB, absent on BoxA) -> hits ea.rs conflicting-field `mark_not_scalar` cleanly!
    let mut m2_code = vec![
        Instruction::Iload_1,
        Instruction::Ifeq(11),
        Instruction::New(box_a),
        Instruction::Dup,
        Instruction::Invokespecial(ctor_a),
        Instruction::Goto(8),
        Instruction::New(box_b),
        Instruction::Dup,
        Instruction::Invokespecial(ctor_b),
        Instruction::Astore_2,
        Instruction::Aload_2,
        Instruction::Lconst_1,
        Instruction::Putfield(f_b_long),
        Instruction::Aload_2,
        Instruction::Getfield(f_b_long),
        Instruction::L2i,
        Instruction::Ireturn,
    ];
    let pcs2: Vec<usize> = Instruction::with_offsets(&m2_code)
        .map(|(p, _)| p)
        .collect();
    m2_code[1] = Instruction::Ifeq(i16::try_from(pcs2[6] - pcs2[1])?);
    m2_code[5] = Instruction::Goto(i16::try_from(pcs2[9] - pcs2[5])?);
    let m2 = make_method(
        &mut pool,
        "fieldKindConflict",
        "(I)I",
        MethodAccessFlags::PUBLIC,
        m2_code,
        Vec::new(),
    )?;

    let cf = ClassFile {
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: pool,
        this_class,
        methods: vec![m0, m1, m2, ctor_noop, sync_sink],
        ..Default::default()
    };

    struct EaConflictInliner<'a> {
        cf: &'a ClassFile<'static>,
        box_a: u16,
        box_b: u16,
        ctor_a: u16,
        ctor_b: u16,
        f_a_int: u16,
        f_b_long: u16,
        m_bundled_sink: u16,
    }
    impl InlineProvider for EaConflictInliner<'_> {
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
            if cp_index == self.ctor_a || cp_index == self.ctor_b {
                f(
                    self.cf,
                    &self.cf.methods[3],
                    0x1000,
                    0x2503,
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
            cp: u16,
            f: &mut SpeculativeCalleeCallback<'_>,
        ) -> usize {
            if cp == self.m_bundled_sink {
                f(55, self.cf, &self.cf.methods[4], 0x1000, 0x2504, None);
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
            if method_ptr == 0x2504 {
                f(self.cf, &self.cf.methods[4]);
                true
            } else {
                false
            }
        }
        fn resolve_alloc_info(&self, _: usize, cp: u16) -> Option<ResolvedAllocInfo> {
            if cp == self.box_a {
                Some(ResolvedAllocInfo {
                    type_id: 71,
                    alloc_size: 24,
                    is_initialized: true,
                    is_finalizable: false,
                    is_reference_subclass: false,
                    fields: vec![ResolvedFieldLayout {
                        byte_offset: 16,
                        kind: FastFieldKind::Int,
                        is_volatile: false,
                    }],
                    owner: None,
                })
            } else if cp == self.box_b {
                Some(ResolvedAllocInfo {
                    type_id: 72,
                    alloc_size: 32,
                    is_initialized: true,
                    is_finalizable: false,
                    is_reference_subclass: false,
                    fields: vec![ResolvedFieldLayout {
                        byte_offset: 24,
                        kind: FastFieldKind::Long,
                        is_volatile: false,
                    }],
                    owner: None,
                })
            } else {
                None
            }
        }
        fn resolve_instance_field(&self, _: usize, cp: u16) -> Option<ResolvedInstanceField> {
            if cp == self.f_a_int {
                Some(ResolvedInstanceField {
                    byte_offset: 16,
                    field_kind: FastFieldKind::Int,
                    is_volatile: false,
                    is_final: false,
                    trust_final: false,
                    in_arena: true,
                    declaring_class_ptr: 0x1000,
                    owner: None,
                })
            } else if cp == self.f_b_long {
                Some(ResolvedInstanceField {
                    byte_offset: 24,
                    field_kind: FastFieldKind::Long,
                    is_volatile: false,
                    is_final: false,
                    trust_final: false,
                    in_arena: true,
                    declaring_class_ptr: 0x1000,
                    owner: None,
                })
            } else {
                None
            }
        }
        fn resolve_type_check_target(
            &self,
            _: usize,
            cp: u16,
        ) -> Option<ristretto_jit::fast::ResolvedTypeCheck> {
            let tid = if cp == self.box_a {
                71
            } else if cp == self.box_b {
                72
            } else {
                return None;
            };
            Some(ristretto_jit::fast::ResolvedTypeCheck {
                target_type_id: tid,
                is_exact_iff: true,
                is_any_object: false,
                primary_depth: None,
                owner: None,
            })
        }
    }

    let inl = EaConflictInliner {
        cf: &cf,
        box_a,
        box_b,
        ctor_a,
        ctor_b,
        f_a_int,
        f_b_long,
        m_bundled_sink,
    };
    for idx in 0..3 {
        let nat = compiler.compile_with_inliner(
            &cf,
            &cf.methods[idx],
            0x1000,
            0x2600 + idx,
            TEST_HEAP,
            &syms,
            &inl,
        )?;
        assert!(nat.code_bytes() > 0);
        let wasm = FastCompiler::compile_wasm_bytes_with_inliner(
            &cf,
            &cf.methods[idx],
            0x1000,
            0x2600 + idx,
            TEST_HEAP,
            &wasm_helper_slots(),
            &inl,
            true,
        )?;
        assert_ne!(wasm.wasm_bytes, [] as [u8; 0]);
    }
    Ok(())
}
