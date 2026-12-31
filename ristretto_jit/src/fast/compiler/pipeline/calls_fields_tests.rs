#![expect(
    clippy::items_after_statements,
    clippy::similar_names,
    reason = "unit tests define local InlineProvider helpers and short bytecode fixture bindings"
)]

use super::super::{
    BundledCalleeCallback, InlineCalleeCallback, InlineCalleeKind, InlineProvider,
    ResolvedAllocInfo, ResolvedFieldLayout, ResolvedIndyTarget, ResolvedInstanceField,
    ResolvedStaticField, ResolvedTypeCheck, SpeculativeCalleeCallback, StringLayout,
};
use super::*;
use crate::fast::abi::FastFieldKind;
use ristretto_classfile::attributes::{
    ArrayType, Attribute, ExceptionTableEntry, Instruction, MaxLocals, MaxStack,
};
use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, Method, MethodAccessFlags};
use std::any::Any;
use std::sync::Arc;

const TEST_HEAP: FlatHeapAbi = FlatHeapAbi {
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

fn wasm_helper_slots() -> Vec<(&'static str, u32)> {
    vec![
        (crate::fast::symbols::SAFEPOINT_POLL, 1),
        (crate::fast::symbols::SATB_BARRIER, 2),
        (crate::fast::symbols::CARD_MARK_SLOW, 3),
        (crate::fast::symbols::ALLOC_OBJECT_SLOW, 4),
        (crate::fast::symbols::NEWARRAY_SLOW, 5),
        (crate::fast::symbols::ANEWARRAY_SLOW, 6),
        (crate::fast::symbols::MULTIANEWARRAY_SLOW, 7),
        (crate::fast::symbols::GETFIELD_SLOW, 8),
        (crate::fast::symbols::PUTFIELD_SLOW, 9),
        (crate::fast::symbols::GETSTATIC_SLOW, 10),
        (crate::fast::symbols::PUTSTATIC_SLOW, 11),
        (crate::fast::symbols::AASTORE_SLOW, 12),
        (crate::fast::symbols::CHECKCAST_SLOW, 13),
        (crate::fast::symbols::INSTANCEOF_SLOW, 14),
        (crate::fast::symbols::LDC_SLOW, 15),
        (crate::fast::symbols::INVOKE_SLOW, 16),
        (crate::fast::symbols::INVOKEDYNAMIC_SLOW, 17),
        (crate::fast::symbols::MONITORENTER, 18),
        (crate::fast::symbols::MONITORENTER_STATIC, 19),
        (crate::fast::symbols::MONITOREXIT, 20),
        (crate::fast::symbols::THROW_NPE, 21),
        (crate::fast::symbols::THROW_AIOOBE, 22),
        (crate::fast::symbols::THROW_ARITH, 23),
        (crate::fast::symbols::THROW_STACK_OVERFLOW, 24),
        (crate::fast::symbols::ATHROW, 25),
        (crate::fast::symbols::EXCEPTION_MATCHES, 26),
        (crate::fast::symbols::TAKE_EXCEPTION, 27),
        (crate::fast::symbols::CALL_SYNC_INTRINSIC, 28),
        (crate::fast::symbols::DEOPT_TRAP, 29),
        (crate::fast::symbols::FREM, 30),
        (crate::fast::symbols::DREM, 31),
        (crate::fast::symbols::SIN, 32),
        (crate::fast::symbols::COS, 33),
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

fn aarch64_isa() -> Result<isa::OwnedTargetIsa> {
    let isa_builder = isa::lookup_by_name("aarch64-unknown-linux-gnu")
        .map_err(|e| InternalError(format!("aarch64 target unavailable: {e}")))?;
    let flags = build_isa_flags(false, false)?;
    Ok(isa_builder.finish(flags)?)
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "covers volatile/non-volatile fields, cold-throw fields/arrays, type checks with IC probes, and anewarray"
)]
fn fields_type_checks_cold_throw_and_anewarray_paths() -> Result<()> {
    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("FieldsCov")?;
    let exc_class = pool.add_class("java/lang/RuntimeException")?;
    let obj_class = pool.add_class("java/lang/Object")?;
    let iface_class = pool.add_class("java/lang/Comparable")?;
    let str_class = pool.add_class("java/lang/String")?;

    let fv_b = pool.add_field_ref(this_class, "vb", "B")?;
    let fv_c = pool.add_field_ref(this_class, "vc", "C")?;
    let fv_s = pool.add_field_ref(this_class, "vs", "S")?;
    let fv_f = pool.add_field_ref(this_class, "vf", "F")?;
    let fv_d = pool.add_field_ref(this_class, "vd", "D")?;
    let fn_b = pool.add_field_ref(this_class, "nb", "B")?;
    let fn_c = pool.add_field_ref(this_class, "nc", "C")?;
    let fn_s = pool.add_field_ref(this_class, "ns", "S")?;
    let fn_f = pool.add_field_ref(this_class, "nf", "F")?;
    let fn_d = pool.add_field_ref(this_class, "nd", "D")?;
    let fn_ba = pool.add_field_ref(this_class, "nba", "[Z")?;
    let f_cold = pool.add_field_ref(this_class, "coldExc", "Ljava/lang/RuntimeException;")?;
    let fs_f = pool.add_field_ref(this_class, "sf", "F")?;
    let fs_cold = pool.add_field_ref(this_class, "sColdExc", "Ljava/lang/RuntimeException;")?;

    // Method 0: Volatile + non-volatile fields of all narrow/float/double/boolean[] kinds,
    // plus resolved non-exact Checkcast/Instanceof (triggers TypeCheckIc positive+negative cache loops!),
    // resolved any_object Instanceof, and resolved Anewarray (with owner, zero tid, and huge const len).
    let m0_code = vec![
        // Volatile getfield & putfield for B, C, S, F, D
        Instruction::Aload_0,
        Instruction::Aload_0,
        Instruction::Getfield(fv_b),
        Instruction::Putfield(fv_b),
        Instruction::Aload_0,
        Instruction::Aload_0,
        Instruction::Getfield(fv_c),
        Instruction::Putfield(fv_c),
        Instruction::Aload_0,
        Instruction::Aload_0,
        Instruction::Getfield(fv_s),
        Instruction::Putfield(fv_s),
        Instruction::Aload_0,
        Instruction::Aload_0,
        Instruction::Getfield(fv_f),
        Instruction::Putfield(fv_f),
        Instruction::Aload_0,
        Instruction::Aload_0,
        Instruction::Getfield(fv_d),
        Instruction::Putfield(fv_d),
        // Non-volatile getfield & putfield for B, C, S, F, D, [Z
        Instruction::Aload_0,
        Instruction::Aload_0,
        Instruction::Getfield(fn_b),
        Instruction::Putfield(fn_b),
        Instruction::Aload_0,
        Instruction::Aload_0,
        Instruction::Getfield(fn_c),
        Instruction::Putfield(fn_c),
        Instruction::Aload_0,
        Instruction::Aload_0,
        Instruction::Getfield(fn_s),
        Instruction::Putfield(fn_s),
        Instruction::Aload_0,
        Instruction::Aload_0,
        Instruction::Getfield(fn_f),
        Instruction::Putfield(fn_f),
        Instruction::Aload_0,
        Instruction::Aload_0,
        Instruction::Getfield(fn_d),
        Instruction::Putfield(fn_d),
        Instruction::Aload_0,
        Instruction::Getfield(fn_ba),
        Instruction::Pop,
        // Resolved Float getstatic
        Instruction::Getstatic(fs_f),
        Instruction::Pop,
        // Checkcast & Instanceof against non-exact interface (emits TypeCheckIc pos & neg probes!)
        Instruction::Aload_1,
        Instruction::Checkcast(iface_class),
        Instruction::Instanceof(iface_class),
        Instruction::Pop,
        // Instanceof against java/lang/Object (is_any_object = true: both unknown null & known non-null)
        Instruction::Aload_1,
        Instruction::Instanceof(obj_class),
        Instruction::Pop,
        Instruction::Aload_0,
        Instruction::Instanceof(obj_class),
        Instruction::Pop,
        // Anewarray: resolved with owner, huge const length, and resolved tid==0 fallback
        Instruction::Iconst_4,
        Instruction::Anewarray(str_class),
        Instruction::Pop,
        Instruction::Sipush(4000),
        Instruction::Anewarray(str_class),
        Instruction::Pop,
        Instruction::Iconst_2,
        Instruction::Anewarray(exc_class),
        Instruction::Pop,
        // Branch to cold throw-only tail exercising in_throw_only_bytecode paths for
        // Getfield, Getstatic, Newarray, and Aastore!
        Instruction::Iload_2,
        Instruction::Ifeq(25), // jump to return
        Instruction::Iconst_2,
        Instruction::Newarray(ArrayType::Int),
        Instruction::Pop,
        Instruction::Iconst_2,
        Instruction::Anewarray(obj_class),
        Instruction::Iconst_0,
        Instruction::Aload_0,
        Instruction::Getfield(f_cold),
        Instruction::Aastore,
        Instruction::Getstatic(fs_cold),
        Instruction::Athrow,
        Instruction::Return,
    ];
    // Fix exact branch offset for `Ifeq` dynamically via a quick pass:
    let mut fixed_m0 = m0_code;
    let pcs: Vec<usize> = Instruction::with_offsets(&fixed_m0)
        .map(|(p, _)| p)
        .collect();
    let ifeq_idx = fixed_m0
        .iter()
        .position(|i| matches!(i, Instruction::Ifeq(_)))
        .ok_or_else(|| InternalError("missing ifeq".to_owned()))?;
    let ret_idx = fixed_m0.len() - 1;
    let delta = i16::try_from(pcs[ret_idx] - pcs[ifeq_idx])?;
    fixed_m0[ifeq_idx] = Instruction::Ifeq(delta);

    let m0 = make_method(
        &mut pool,
        "fieldsTest",
        "(Ljava/lang/Object;I)V",
        MethodAccessFlags::PUBLIC,
        fixed_m0,
        Vec::new(),
    )?;
    let cf = ClassFile {
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: pool,
        this_class,
        methods: vec![m0],
        ..Default::default()
    };

    struct FieldsInliner {
        fv_b: u16,
        fv_c: u16,
        fv_s: u16,
        fv_f: u16,
        fv_d: u16,
        fn_b: u16,
        fn_c: u16,
        fn_s: u16,
        fn_f: u16,
        fn_d: u16,
        fn_ba: u16,
        fs_f: u16,
        iface_class: u16,
        obj_class: u16,
        str_class: u16,
        exc_class: u16,
    }
    impl InlineProvider for FieldsInliner {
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
            let (off, kind, vol) = if cp == self.fv_b {
                (16, FastFieldKind::Byte, true)
            } else if cp == self.fv_c {
                (18, FastFieldKind::Char, true)
            } else if cp == self.fv_s {
                (20, FastFieldKind::Short, true)
            } else if cp == self.fv_f {
                (24, FastFieldKind::Float, true)
            } else if cp == self.fv_d {
                (32, FastFieldKind::Double, true)
            } else if cp == self.fn_b {
                (40, FastFieldKind::Byte, false)
            } else if cp == self.fn_c {
                (42, FastFieldKind::Char, false)
            } else if cp == self.fn_s {
                (44, FastFieldKind::Short, false)
            } else if cp == self.fn_f {
                (48, FastFieldKind::Float, false)
            } else if cp == self.fn_d {
                (56, FastFieldKind::Double, false)
            } else if cp == self.fn_ba {
                (64, FastFieldKind::Reference, false)
            } else {
                return None;
            };
            Some(ResolvedInstanceField {
                byte_offset: off,
                field_kind: kind,
                is_volatile: vol,
                is_final: false,
                trust_final: false,
                in_arena: true,
                declaring_class_ptr: 0x1000,
                owner: Some(Arc::new(1u8)),
            })
        }
        fn resolve_static_field(&self, _: usize, cp: u16) -> Option<ResolvedStaticField> {
            if cp != self.fs_f {
                return None;
            }
            Some(ResolvedStaticField {
                cell_ptr: 0x4000,
                is_volatile: false,
                is_final: false,
                constant_bits: None,
                declaring_class_ptr: 0x1000,
                owner: Some(Arc::new(2u8)),
            })
        }
        fn resolve_type_check_target(&self, _: usize, cp: u16) -> Option<ResolvedTypeCheck> {
            if cp == self.iface_class {
                Some(ResolvedTypeCheck {
                    target_type_id: 50,
                    is_exact_iff: false,
                    is_any_object: false,
                    primary_depth: None,
                    owner: Some(Arc::new(3u8)),
                })
            } else if cp == self.obj_class {
                Some(ResolvedTypeCheck {
                    target_type_id: 1,
                    is_exact_iff: false,
                    is_any_object: true,
                    primary_depth: None,
                    owner: Some(Arc::new(4u8)),
                })
            } else {
                None
            }
        }
        fn resolve_anewarray_type_id(
            &self,
            _: usize,
            cp: u16,
        ) -> Option<(u32, Option<Arc<dyn Any + Send + Sync>>)> {
            if cp == self.str_class {
                Some((77, Some(Arc::new(5u8))))
            } else if cp == self.exc_class {
                Some((0, None))
            } else {
                None
            }
        }
    }

    let inliner = FieldsInliner {
        fv_b,
        fv_c,
        fv_s,
        fv_f,
        fv_d,
        fn_b,
        fn_c,
        fn_s,
        fn_f,
        fn_d,
        fn_ba,
        fs_f,
        iface_class,
        obj_class,
        str_class,
        exc_class,
    };
    let compiler = FastCompiler::new()?;
    assert!(format!("{compiler:?}").contains("FastCompiler"));
    let isa = compiler.target_isa.as_ref();
    let helpers = HelperDecls::for_target(CompileTarget::Native(isa))?;
    let compiled = compile_to_ir_and_code(
        isa,
        &helpers,
        &cf,
        &cf.methods[0],
        0x1000,
        0x2000,
        TEST_HEAP,
        &inliner,
        None,
    )?;
    assert!(compiled.code_bytes > 0);
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "covers known intrinsics, Math.fma, Unsafe on wasm32/aarch64, arraycopy, Arrays.equals, SIMD FMA/broadcast/fromArray, and wide self-calls"
)]
fn intrinsics_unsafe_simd_and_wide_self_call_paths() -> Result<()> {
    let a64 = aarch64_isa()?;
    let a64_helpers = HelperDecls::for_target(CompileTarget::Native(a64.as_ref()))?;

    // 1. Known intrinsics on AArch64 (has_native_fma=true, isa != "x64"):
    //    Long.bitCount, Math.min(JJ), Math.abs(J/F), Math.sin/cos/fma, String.equals,
    //    Unsafe.loadFence/storeFence/fullFence, Unsafe.putIntVolatile/putIntRelease/putReferenceRelease,
    //    Unsafe.getReference/getReferenceRelease/compareAndExchangeReference/compareAndExchangeInt/
    //    compareAndExchangeLong/getAndSetInt/getBoolean/putBoolean/getShortUnaligned(le),
    //    Arrays.equals on freshly allocated int[] (cached lengths!).
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("IntrinsicsCov")?;
        let c_long = pool.add_class("java/lang/Long")?;
        let c_math = pool.add_class("java/lang/Math")?;
        let c_str = pool.add_class("java/lang/String")?;
        let c_arrs = pool.add_class("java/util/Arrays")?;
        let c_unsafe = pool.add_class("jdk/internal/misc/Unsafe")?;

        let m_bitcnt = pool.add_method_ref(c_long, "bitCount", "(J)I")?;
        let m_minl = pool.add_method_ref(c_math, "min", "(JJ)J")?;
        let m_absl = pool.add_method_ref(c_math, "abs", "(J)J")?;
        let m_absf = pool.add_method_ref(c_math, "abs", "(F)F")?;
        let m_sin = pool.add_method_ref(c_math, "sin", "(D)D")?;
        let m_cos = pool.add_method_ref(c_math, "cos", "(D)D")?;
        let m_fma = pool.add_method_ref(c_math, "fma", "(DDD)D")?;
        let m_seq = pool.add_method_ref(c_str, "equals", "(Ljava/lang/Object;)Z")?;
        let m_aeq = pool.add_method_ref(c_arrs, "equals", "([I[I)Z")?;
        let m_lf = pool.add_method_ref(c_unsafe, "loadFence", "()V")?;
        let m_sf = pool.add_method_ref(c_unsafe, "storeFence", "()V")?;
        let m_ff = pool.add_method_ref(c_unsafe, "fullFence", "()V")?;
        let m_gref = pool.add_method_ref(
            c_unsafe,
            "getReference",
            "(Ljava/lang/Object;J)Ljava/lang/Object;",
        )?;
        let m_pref_rel = pool.add_method_ref(
            c_unsafe,
            "putReferenceRelease",
            "(Ljava/lang/Object;JLjava/lang/Object;)V",
        )?;
        let m_caer = pool.add_method_ref(
            c_unsafe,
            "compareAndExchangeReference",
            "(Ljava/lang/Object;JLjava/lang/Object;Ljava/lang/Object;)Ljava/lang/Object;",
        )?;
        let m_caei = pool.add_method_ref(
            c_unsafe,
            "compareAndExchangeInt",
            "(Ljava/lang/Object;JII)I",
        )?;
        let m_cael = pool.add_method_ref(
            c_unsafe,
            "compareAndExchangeLong",
            "(Ljava/lang/Object;JJJ)J",
        )?;
        let m_gasi = pool.add_method_ref(c_unsafe, "getAndSetInt", "(Ljava/lang/Object;JI)I")?;
        let m_gbool = pool.add_method_ref(c_unsafe, "getBoolean", "(Ljava/lang/Object;J)Z")?;
        let m_pbool = pool.add_method_ref(c_unsafe, "putBoolean", "(Ljava/lang/Object;JZ)V")?;
        let m_piv = pool.add_method_ref(c_unsafe, "putIntVolatile", "(Ljava/lang/Object;JI)V")?;
        let m_pir = pool.add_method_ref(c_unsafe, "putIntRelease", "(Ljava/lang/Object;JI)V")?;
        let m_gsu =
            pool.add_method_ref(c_unsafe, "getShortUnaligned", "(Ljava/lang/Object;JZ)S")?;
        let m_psu =
            pool.add_method_ref(c_unsafe, "putShortUnaligned", "(Ljava/lang/Object;JSZ)V")?;
        let m_gi_raw = pool.add_method_ref(c_unsafe, "getInt", "(J)I")?;
        let m_pl_obj = pool.add_method_ref(c_unsafe, "putLong", "(Ljava/lang/Object;JJ)V")?;

        // Params: (0:Unsafe u, 1:Object o, 2-3:J j, 4:F f, 5-6:D d, 7:String s)
        let code = vec![
            Instruction::Lload_2,
            Instruction::Invokestatic(m_bitcnt),
            Instruction::Pop,
            Instruction::Lload_2,
            Instruction::Lload_2,
            Instruction::Invokestatic(m_minl),
            Instruction::Invokestatic(m_absl),
            Instruction::Pop2,
            Instruction::Fload(4),
            Instruction::Invokestatic(m_absf),
            Instruction::Pop,
            Instruction::Dload(5),
            Instruction::Invokestatic(m_sin),
            Instruction::Invokestatic(m_cos),
            Instruction::Dload(5),
            Instruction::Dload(5),
            Instruction::Invokestatic(m_fma),
            Instruction::Pop2,
            Instruction::Aload(7),
            Instruction::Aload_1,
            Instruction::Invokevirtual(m_seq),
            Instruction::Pop,
            // Arrays.equals on two fresh int[] (known cached lengths)
            Instruction::Iconst_4,
            Instruction::Newarray(ArrayType::Int),
            Instruction::Iconst_4,
            Instruction::Newarray(ArrayType::Int),
            Instruction::Invokestatic(m_aeq),
            Instruction::Pop,
            // Unsafe fences & operations
            Instruction::Aload_0,
            Instruction::Invokevirtual(m_lf),
            Instruction::Aload_0,
            Instruction::Invokevirtual(m_sf),
            Instruction::Aload_0,
            Instruction::Invokevirtual(m_ff),
            Instruction::Aload_0,
            Instruction::Aload_1,
            Instruction::Lload_2,
            Instruction::Invokevirtual(m_gref),
            Instruction::Pop,
            Instruction::Aload_0,
            Instruction::Aload_1,
            Instruction::Lload_2,
            Instruction::Aload_1,
            Instruction::Invokevirtual(m_pref_rel),
            Instruction::Aload_0,
            Instruction::Aload_1,
            Instruction::Lload_2,
            Instruction::Aload_1,
            Instruction::Aload_1,
            Instruction::Invokevirtual(m_caer),
            Instruction::Pop,
            Instruction::Aload_0,
            Instruction::Aload_1,
            Instruction::Lload_2,
            Instruction::Iconst_1,
            Instruction::Iconst_2,
            Instruction::Invokevirtual(m_caei),
            Instruction::Pop,
            Instruction::Aload_0,
            Instruction::Aload_1,
            Instruction::Lload_2,
            Instruction::Lconst_0,
            Instruction::Lconst_1,
            Instruction::Invokevirtual(m_cael),
            Instruction::Pop2,
            Instruction::Aload_0,
            Instruction::Aload_1,
            Instruction::Lload_2,
            Instruction::Iconst_3,
            Instruction::Invokevirtual(m_gasi),
            Instruction::Pop,
            Instruction::Aload_0,
            Instruction::Aload_1,
            Instruction::Lload_2,
            Instruction::Invokevirtual(m_gbool),
            Instruction::Pop,
            Instruction::Aload_0,
            Instruction::Aload_1,
            Instruction::Lload_2,
            Instruction::Iconst_1,
            Instruction::Invokevirtual(m_pbool),
            Instruction::Aload_0,
            Instruction::Aload_1,
            Instruction::Lload_2,
            Instruction::Iconst_1,
            Instruction::Invokevirtual(m_piv),
            Instruction::Aload_0,
            Instruction::Aload_1,
            Instruction::Lload_2,
            Instruction::Iconst_2,
            Instruction::Invokevirtual(m_pir),
            Instruction::Aload_0,
            Instruction::Aload_1,
            Instruction::Lload_2,
            Instruction::Iconst_0,
            Instruction::Invokevirtual(m_gsu),
            Instruction::Pop,
            Instruction::Aload_0,
            Instruction::Aload_1,
            Instruction::Lload_2,
            Instruction::Iconst_5,
            Instruction::Iconst_0,
            Instruction::Invokevirtual(m_psu),
            Instruction::Aload_0,
            Instruction::Lload_2,
            Instruction::Invokevirtual(m_gi_raw),
            Instruction::Pop,
            Instruction::Aload_0,
            Instruction::Aload_1,
            Instruction::Lload_2,
            Instruction::Lload_2,
            Instruction::Invokevirtual(m_pl_obj),
            Instruction::Return,
        ];
        let m = make_method(
            &mut pool,
            "intrinsics",
            "(Ljdk/internal/misc/Unsafe;Ljava/lang/Object;JFDLjava/lang/String;)V",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            code,
            Vec::new(),
        )?;
        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![m],
            ..Default::default()
        };

        struct StrLayoutInliner;
        impl InlineProvider for StrLayoutInliner {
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
            fn resolve_string_layout(&self) -> Option<StringLayout> {
                Some(StringLayout {
                    type_id: 30,
                    alloc_size: 32,
                    value_offset: 16,
                    coder_offset: 24,
                    hash_offset: 28,
                    hash_is_zero_offset: 25,
                    compact_strings: true,
                })
            }
        }

        // Compile for AArch64 (hits native FMA, non-x64 fences, non-x64 Unsafe atomic_store)
        let compiled_a64 = compile_to_ir_and_code(
            a64.as_ref(),
            &a64_helpers,
            &cf,
            &cf.methods[0],
            0x1000,
            0x2000,
            TEST_HEAP,
            &StrLayoutInliner,
            None,
        )?;
        assert!(compiled_a64.code_bytes > 0);

        // Compile for Wasm32 (hits wasm32 Unsafe no-base jump, base check, 3-word 8-byte write overlap!)
        let wasm_mod = FastCompiler::compile_wasm_bytes_with_inliner(
            &cf,
            &cf.methods[0],
            0x1000,
            0x2000,
            TEST_HEAP,
            &wasm_helper_slots(),
            &StrLayoutInliner,
            false,
        )?;
        assert_ne!(wasm_mod.wasm_bytes, [] as [u8; 0]);
    }

    // 2. System.arraycopy on Object[] compiled for Wasm32 (scalar ref copy loop + fresh-young dst!).
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("ArrayCopyWasm")?;
        let c_sys = pool.add_class("java/lang/System")?;
        let c_obj = pool.add_class("java/lang/Object")?;
        let m_ac = pool.add_method_ref(
            c_sys,
            "arraycopy",
            "(Ljava/lang/Object;ILjava/lang/Object;II)V",
        )?;
        let code = vec![
            // Copy into fresh young Object[] (dst_fresh_young = true)
            Instruction::Aload_0,
            Instruction::Iconst_0,
            Instruction::Iconst_4,
            Instruction::Anewarray(c_obj),
            Instruction::Iconst_0,
            Instruction::Iconst_4,
            Instruction::Invokestatic(m_ac),
            // Copy into passed Object[] (dst_fresh_young = false)
            Instruction::Aload_0,
            Instruction::Iconst_0,
            Instruction::Aload_1,
            Instruction::Iconst_0,
            Instruction::Iload_2,
            Instruction::Invokestatic(m_ac),
            Instruction::Return,
        ];
        let m = make_method(
            &mut pool,
            "copyRefs",
            "([Ljava/lang/Object;[Ljava/lang/Object;I)V",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            code,
            Vec::new(),
        )?;
        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![m],
            ..Default::default()
        };
        let wasm_mod = FastCompiler::compile_wasm_bytes_with_inliner(
            &cf,
            &cf.methods[0],
            0x1000,
            0x2000,
            TEST_HEAP,
            &wasm_helper_slots(),
            &NoInline,
            false,
        )?;
        assert_ne!(wasm_mod.wasm_bytes, [] as [u8; 0]);
    }

    // 3. SIMD Vector inline fast paths on AArch64: FMA (FloatVector/DoubleVector), ByteVector fromArray/intoArray,
    //    Broadcast across Byte/Short/Long/Float/Double, IntVector and/or/xor, FloatVector/DoubleVector sqrt!
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("SimdFastCov")?;
        let c_bv = pool.add_class("jdk/incubator/vector/ByteVector")?;
        let c_sv = pool.add_class("jdk/incubator/vector/ShortVector")?;
        let c_iv = pool.add_class("jdk/incubator/vector/IntVector")?;
        let c_lv = pool.add_class("jdk/incubator/vector/LongVector")?;
        let c_fv = pool.add_class("jdk/incubator/vector/FloatVector")?;
        let c_dv = pool.add_class("jdk/incubator/vector/DoubleVector")?;

        let m_b_from = pool.add_method_ref(
            c_bv,
            "fromArray",
            "(Ljdk/incubator/vector/VectorSpecies;[BI)Ljdk/incubator/vector/ByteVector;",
        )?;
        let m_b_into = pool.add_method_ref(c_bv, "intoArray", "([BI)V")?;
        let m_b_bc = pool.add_method_ref(
            c_bv,
            "broadcast",
            "(Ljdk/incubator/vector/VectorSpecies;B)Ljdk/incubator/vector/ByteVector;",
        )?;
        let m_s_bc = pool.add_method_ref(
            c_sv,
            "broadcast",
            "(Ljdk/incubator/vector/VectorSpecies;S)Ljdk/incubator/vector/ShortVector;",
        )?;
        let m_l_bc = pool.add_method_ref(
            c_lv,
            "broadcast",
            "(Ljdk/incubator/vector/VectorSpecies;J)Ljdk/incubator/vector/LongVector;",
        )?;
        let m_f_bc = pool.add_method_ref(
            c_fv,
            "broadcast",
            "(Ljdk/incubator/vector/VectorSpecies;F)Ljdk/incubator/vector/FloatVector;",
        )?;
        let m_d_bc = pool.add_method_ref(
            c_dv,
            "broadcast",
            "(Ljdk/incubator/vector/VectorSpecies;D)Ljdk/incubator/vector/DoubleVector;",
        )?;
        let m_f_fma = pool.add_method_ref(
            c_fv,
            "fma",
            "(Ljdk/incubator/vector/Vector;Ljdk/incubator/vector/Vector;)Ljdk/incubator/vector/FloatVector;",
        )?;
        let m_d_fma = pool.add_method_ref(
            c_dv,
            "fma",
            "(Ljdk/incubator/vector/Vector;Ljdk/incubator/vector/Vector;)Ljdk/incubator/vector/DoubleVector;",
        )?;
        let m_f_sqrt = pool.add_method_ref(c_fv, "sqrt", "()Ljdk/incubator/vector/FloatVector;")?;
        let m_i_and = pool.add_method_ref(
            c_iv,
            "and",
            "(Ljdk/incubator/vector/Vector;)Ljdk/incubator/vector/IntVector;",
        )?;
        let m_i_or = pool.add_method_ref(
            c_iv,
            "or",
            "(Ljdk/incubator/vector/Vector;)Ljdk/incubator/vector/IntVector;",
        )?;
        let m_i_xor = pool.add_method_ref(
            c_iv,
            "xor",
            "(Ljdk/incubator/vector/Vector;)Ljdk/incubator/vector/IntVector;",
        )?;

        // Params: (0:species, 1:[B, 2:IntVector, 3:FloatVector, 4:DoubleVector)
        let code = vec![
            Instruction::Aload_0,
            Instruction::Aload_1,
            Instruction::Iconst_0,
            Instruction::Invokestatic(m_b_from),
            Instruction::Aload_1,
            Instruction::Iconst_0,
            Instruction::Invokevirtual(m_b_into),
            Instruction::Aload_0,
            Instruction::Iconst_1,
            Instruction::Invokestatic(m_b_bc),
            Instruction::Pop,
            Instruction::Aload_0,
            Instruction::Iconst_1,
            Instruction::Invokestatic(m_s_bc),
            Instruction::Pop,
            Instruction::Aload_0,
            Instruction::Lconst_1,
            Instruction::Invokestatic(m_l_bc),
            Instruction::Pop,
            Instruction::Aload_0,
            Instruction::Fconst_1,
            Instruction::Invokestatic(m_f_bc),
            Instruction::Pop,
            Instruction::Aload_0,
            Instruction::Dconst_1,
            Instruction::Invokestatic(m_d_bc),
            Instruction::Pop,
            Instruction::Aload_3,
            Instruction::Aload_3,
            Instruction::Aload_3,
            Instruction::Invokevirtual(m_f_fma),
            Instruction::Invokevirtual(m_f_sqrt),
            Instruction::Pop,
            Instruction::Aload(4),
            Instruction::Aload(4),
            Instruction::Aload(4),
            Instruction::Invokevirtual(m_d_fma),
            Instruction::Pop,
            Instruction::Aload_2,
            Instruction::Aload_2,
            Instruction::Invokevirtual(m_i_and),
            Instruction::Aload_2,
            Instruction::Invokevirtual(m_i_or),
            Instruction::Aload_2,
            Instruction::Invokevirtual(m_i_xor),
            Instruction::Pop,
            Instruction::Return,
        ];
        let m = make_method(
            &mut pool,
            "simdOps",
            "(Ljdk/incubator/vector/VectorSpecies;[BLjdk/incubator/vector/IntVector;Ljdk/incubator/vector/FloatVector;Ljdk/incubator/vector/DoubleVector;)V",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            code,
            Vec::new(),
        )?;
        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![m],
            ..Default::default()
        };
        let compiled_a64 = compile_to_ir_and_code(
            a64.as_ref(),
            &a64_helpers,
            &cf,
            &cf.methods[0],
            0x1000,
            0x2000,
            TEST_HEAP,
            &NoInline,
            None,
        )?;
        assert!(compiled_a64.code_bytes > 0);
    }

    // 4. Tail-recursive method on Wasm32 (hits calls.rs wasm32 coop budget loop!) +
    //    Wide-arity (7 args > MAX_REG_ARGS) statically-bound self-recursive call (hits calls.rs 1737-1748!).
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("RecCov")?;
        let m_tail = pool.add_method_ref(this_class, "tailRec", "(II)I")?;
        let m_wide = pool.add_method_ref(this_class, "wideRec", "(IIIIIII)I")?;

        let tail_code = vec![
            Instruction::Iload_0,
            Instruction::Ifgt(5), // pc 1 + 5 = pc 6
            Instruction::Iload_1, // pc 4
            Instruction::Ireturn, // pc 5
            Instruction::Iload_0, // pc 6
            Instruction::Iconst_1,
            Instruction::Isub,
            Instruction::Iload_1,
            Instruction::Iload_0,
            Instruction::Iadd,
            Instruction::Invokestatic(m_tail),
            Instruction::Ireturn,
        ];
        let wide_code = vec![
            Instruction::Iload_0,
            Instruction::Ifgt(5),
            Instruction::Iload_1,
            Instruction::Ireturn,
            Instruction::Iload_0,
            Instruction::Iconst_1,
            Instruction::Isub,
            Instruction::Iload_1,
            Instruction::Iload_2,
            Instruction::Iload_3,
            Instruction::Iload(4),
            Instruction::Iload(5),
            Instruction::Iload(6),
            Instruction::Invokestatic(m_wide),
            Instruction::Iconst_1,
            Instruction::Iadd,
            Instruction::Ireturn,
        ];
        let mt = make_method(
            &mut pool,
            "tailRec",
            "(II)I",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            tail_code,
            Vec::new(),
        )?;
        let mw = make_method(
            &mut pool,
            "wideRec",
            "(IIIIIII)I",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            wide_code,
            Vec::new(),
        )?;
        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![mt, mw],
            ..Default::default()
        };
        struct SelfRecInliner;
        impl InlineProvider for SelfRecInliner {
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
            fn is_statically_bound_self_call(&self, _: usize, _: u32, _: u16) -> bool {
                true
            }
        }
        let wasm_tail = FastCompiler::compile_wasm_bytes_with_inliner(
            &cf,
            &cf.methods[0],
            0x1000,
            0x2000,
            TEST_HEAP,
            &wasm_helper_slots(),
            &SelfRecInliner,
            false,
        )?;
        assert_ne!(wasm_tail.wasm_bytes, [] as [u8; 0]);

        let compiler = FastCompiler::new()?;
        let isa = compiler.target_isa.as_ref();
        let helpers = HelperDecls::for_target(CompileTarget::Native(isa))?;
        let wide_compiled = compile_to_ir_and_code(
            isa,
            &helpers,
            &cf,
            &cf.methods[1],
            0x1000,
            0x2001,
            TEST_HEAP,
            &SelfRecInliner,
            None,
        )?;
        assert!(wide_compiled.code_bytes > 0);
    }

    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "covers indy Construct/ConstantObject/DirectCall, partial early-return inlining, EA guard-miss rematerialization, and Wasm bundled calls"
)]
fn indy_partial_inline_speculative_remat_and_wasm_bundled_calls() -> Result<()> {
    // 1. Invokedynamic: Construct (with all field types + inlined <init>), ConstantObject (with args),
    //    and DirectCall (returning Void/Int/Long/Float/Double/Object + receiver null check + inside try/catch).
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("IndyCov")?;
        let exc_class = pool.add_class("java/lang/Exception")?;
        let fi = pool.add_field_ref(this_class, "fi", "I")?;
        let indy_ctor = pool.add_invoke_dynamic(0, "make", "(I)LIndyCov;")?;
        let indy_const = pool.add_invoke_dynamic(1, "singleton", "(I)Ljava/lang/Object;")?;
        let indy_void = pool.add_invoke_dynamic(2, "dVoid", "(Ljava/lang/Object;)V")?;
        let indy_int = pool.add_invoke_dynamic(3, "dInt", "(Ljava/lang/Object;I)I")?;
        let indy_long = pool.add_invoke_dynamic(4, "dLong", "(Ljava/lang/Object;J)J")?;
        let indy_flt = pool.add_invoke_dynamic(5, "dFlt", "(Ljava/lang/Object;F)F")?;
        let indy_dbl = pool.add_invoke_dynamic(6, "dDbl", "(Ljava/lang/Object;D)D")?;
        let indy_obj =
            pool.add_invoke_dynamic(7, "dObj", "(Ljava/lang/Object;)Ljava/lang/Object;")?;

        let m_ctor = make_method(
            &mut pool,
            "<init>",
            "(I)V",
            MethodAccessFlags::PUBLIC,
            vec![
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Putfield(fi),
                Instruction::Return,
            ],
            Vec::new(),
        )?;
        let m_void = make_method(
            &mut pool,
            "tVoid",
            "(Ljava/lang/Object;)V",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            vec![Instruction::Return],
            Vec::new(),
        )?;
        let m_int = make_method(
            &mut pool,
            "tInt",
            "(Ljava/lang/Object;I)I",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            vec![Instruction::Iload_1, Instruction::Ireturn],
            Vec::new(),
        )?;
        let m_long = make_method(
            &mut pool,
            "tLong",
            "(Ljava/lang/Object;J)J",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            vec![Instruction::Lload_1, Instruction::Lreturn],
            Vec::new(),
        )?;
        let m_flt = make_method(
            &mut pool,
            "tFlt",
            "(Ljava/lang/Object;F)F",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            vec![Instruction::Fload_1, Instruction::Freturn],
            Vec::new(),
        )?;
        let m_dbl = make_method(
            &mut pool,
            "tDbl",
            "(Ljava/lang/Object;D)D",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            vec![Instruction::Dload_1, Instruction::Dreturn],
            Vec::new(),
        )?;
        let m_obj = make_method(
            &mut pool,
            "tObj",
            "(Ljava/lang/Object;)Ljava/lang/Object;",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            vec![Instruction::Aload_0, Instruction::Areturn],
            Vec::new(),
        )?;

        let main_code = vec![
            Instruction::Iload_1,
            Instruction::Invokedynamic(indy_ctor),
            Instruction::Pop,
            Instruction::Iload_1,
            Instruction::Invokedynamic(indy_const),
            Instruction::Pop,
            Instruction::Aload_0,
            Instruction::Invokedynamic(indy_void),
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Invokedynamic(indy_int),
            Instruction::Pop,
            Instruction::Aload_0,
            Instruction::Lload_2,
            Instruction::Invokedynamic(indy_long),
            Instruction::Pop2,
            Instruction::Aload_0,
            Instruction::Fload(4),
            Instruction::Invokedynamic(indy_flt),
            Instruction::Pop,
            Instruction::Aload_0,
            Instruction::Dload(5),
            Instruction::Invokedynamic(indy_dbl),
            Instruction::Pop2,
            Instruction::Aload_0,
            Instruction::Invokedynamic(indy_obj),
            Instruction::Areturn,
            // Catch handler at end
            Instruction::Pop,
            Instruction::Aconst_null,
            Instruction::Areturn,
        ];
        let bci_list: Vec<(usize, &Instruction)> = Instruction::with_offsets(&main_code).collect();
        let indy_bcis: Vec<usize> = bci_list
            .iter()
            .filter_map(|&(pc, ins)| matches!(ins, Instruction::Invokedynamic(_)).then_some(pc))
            .collect();
        let handler_pc = u16::try_from(bci_list[main_code.len() - 3].0)?;
        let m_main = make_method(
            &mut pool,
            "indyMain",
            "(Ljava/lang/Object;IJFD)Ljava/lang/Object;",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            main_code,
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
            methods: vec![m_main, m_ctor, m_void, m_int, m_long, m_flt, m_dbl, m_obj],
            ..Default::default()
        };

        struct IndyInliner<'a> {
            cf: &'a ClassFile<'static>,
            indy_bcis: Vec<usize>,
        }
        impl InlineProvider for IndyInliner<'_> {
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
            fn resolve_instance_field(&self, _: usize, _: u16) -> Option<ResolvedInstanceField> {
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
            }
            fn resolve_indy_site(
                &self,
                _: usize,
                _: usize,
                bci: usize,
            ) -> Option<ResolvedIndyTarget> {
                let pos = self.indy_bcis.iter().position(|&p| p == bci)?;
                match pos {
                    0 => Some(ResolvedIndyTarget::Construct {
                        alloc_info: ResolvedAllocInfo {
                            type_id: 88,
                            alloc_size: 48,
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
                                    kind: FastFieldKind::Float,
                                    is_volatile: false,
                                },
                                ResolvedFieldLayout {
                                    byte_offset: 24,
                                    kind: FastFieldKind::Double,
                                    is_volatile: false,
                                },
                                ResolvedFieldLayout {
                                    byte_offset: 32,
                                    kind: FastFieldKind::Long,
                                    is_volatile: false,
                                },
                            ],
                            owner: Some(Arc::new(10u8)),
                        },
                        ctor_class_ptr: 0x1000,
                        ctor_method_ptr: 0x2001,
                        owner: Some(Arc::new(11u8)),
                    }),
                    1 => Some(ResolvedIndyTarget::ConstantObject {
                        type_id: 99,
                        encoded_ptr: 0x5555_0000,
                        owner: Some(Arc::new(12u8)),
                    }),
                    2..=7 => Some(ResolvedIndyTarget::DirectCall {
                        target_class_ptr: 0x1000,
                        target_method_ptr: 0x2000 + pos,
                        has_receiver_null_check: true,
                        owner: Some(Arc::new(13u8)),
                    }),
                    _ => None,
                }
            }
            fn with_indy_ctor(
                &self,
                _: usize,
                ctor_method_ptr: usize,
                f: &mut InlineCalleeCallback<'_>,
            ) -> bool {
                let idx = ctor_method_ptr.saturating_sub(0x2000);
                if let Some(m) = self.cf.methods.get(idx) {
                    f(
                        self.cf,
                        m,
                        0x1000,
                        ctor_method_ptr,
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
                target_method_ptr: usize,
                f: &mut InlineCalleeCallback<'_>,
            ) -> bool {
                let idx = target_method_ptr.saturating_sub(0x2000);
                if let Some(m) = self.cf.methods.get(idx) {
                    f(
                        self.cf,
                        m,
                        0x1000,
                        target_method_ptr,
                        InlineCalleeKind::Direct,
                        None,
                    );
                    true
                } else {
                    false
                }
            }
        }

        let inliner = IndyInliner { cf: &cf, indy_bcis };
        let compiler = FastCompiler::new()?;
        let isa = compiler.target_isa.as_ref();
        let helpers = HelperDecls::for_target(CompileTarget::Native(isa))?;
        let compiled = compile_to_ir_and_code(
            isa,
            &helpers,
            &cf,
            &cf.methods[0],
            0x1000,
            0x2000,
            TEST_HEAP,
            &inliner,
            None,
        )?;
        assert!(compiled.code_bytes > 0);
        // Also compile for Wasm32 (hits wasm32 lazy throws in indy!).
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

    // 2. Partial early-return inlining (ThisField Byte/Char/Int + StaticField primitive/ref + Arg guard!)
    //    + EA scalar-replaced object passed to speculative call (rematerializes all field kinds on guard miss!)
    //    + CHA dominant target + 36 dense tids (max_dense_span = 2048!).
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("SpecCov")?;
        let f_z = pool.add_field_ref(this_class, "z", "Z")?;
        let f_b = pool.add_field_ref(this_class, "b", "B")?;
        let f_c = pool.add_field_ref(this_class, "c", "C")?;
        let f_s = pool.add_field_ref(this_class, "s", "S")?;
        let f_i = pool.add_field_ref(this_class, "i", "I")?;
        let f_j = pool.add_field_ref(this_class, "j", "J")?;
        let f_f = pool.add_field_ref(this_class, "f", "F")?;
        let f_d = pool.add_field_ref(this_class, "d", "D")?;
        let fs_i = pool.add_field_ref(this_class, "SI", "I")?;
        let fs_r = pool.add_field_ref(this_class, "SR", "Ljava/lang/Object;")?;
        let m_init = pool.add_method_ref(this_class, "<init>", "()V")?;
        let m_early = pool.add_method_ref(this_class, "bigEarlyReturn", "(I)V")?;
        let m_virt_remat = pool.add_method_ref(this_class, "virtRemat", "(LSpecCov;)I")?;
        let m_virt_dom = pool.add_method_ref(this_class, "virtDom", "(I)I")?;
        let m_virt_many = pool.add_method_ref(this_class, "virtMany", "(I)I")?;

        // Large method (> inline limit) with 4 early-return guards at entry:
        //   if (this.c == 0) return;
        //   if (this.b == 0) return;
        //   if (SI == 0) return;
        //   if (SR == null) return;
        //   if (arg1 == 0) return;
        //   <120 nops + return>
        let mut early_code = vec![
            Instruction::Aload_0,
            Instruction::Getfield(f_c),
            Instruction::Ifne(4),
            Instruction::Return,
            Instruction::Aload_0,
            Instruction::Getfield(f_b),
            Instruction::Ifne(4),
            Instruction::Return,
            Instruction::Getstatic(fs_i),
            Instruction::Ifne(4),
            Instruction::Return,
            Instruction::Getstatic(fs_r),
            Instruction::Ifnonnull(4),
            Instruction::Return,
            Instruction::Iload_1,
            Instruction::Ifne(4),
            Instruction::Return,
        ];
        for _ in 0..160 {
            early_code.push(Instruction::Iconst_1);
            early_code.push(Instruction::Pop);
        }
        early_code.push(Instruction::Return);

        let m_early_def = make_method(
            &mut pool,
            "bigEarlyReturn",
            "(I)V",
            MethodAccessFlags::PUBLIC,
            early_code,
            Vec::new(),
        )?;
        let m_init_def = make_method(
            &mut pool,
            "<init>",
            "()V",
            MethodAccessFlags::PUBLIC,
            vec![Instruction::Return],
            Vec::new(),
        )?;
        let m_remat_def = make_method(
            &mut pool,
            "virtRemat",
            "(LSpecCov;)I",
            MethodAccessFlags::PUBLIC,
            vec![
                Instruction::Aload_1,
                Instruction::Getfield(f_i),
                Instruction::Ireturn,
            ],
            Vec::new(),
        )?;
        let m_dom_def1 = make_method(
            &mut pool,
            "virtDom",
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
        let m_dom_def2 = make_method(
            &mut pool,
            "virtDom2",
            "(I)I",
            MethodAccessFlags::PUBLIC,
            vec![
                Instruction::Iload_1,
                Instruction::Iconst_2,
                Instruction::Iadd,
                Instruction::Ireturn,
            ],
            Vec::new(),
        )?;

        let caller_code = vec![
            // Call bigEarlyReturn (triggers PartialEarlyReturn!)
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Invokevirtual(m_early),
            // Allocate virtual object with Z/B/C/S/I/J/F/D fields and pass to speculative call (remat on miss!)
            Instruction::New(this_class),
            Instruction::Dup,
            Instruction::Invokespecial(m_init),
            Instruction::Astore_2,
            Instruction::Aload_2,
            Instruction::Iconst_1,
            Instruction::Putfield(f_z),
            Instruction::Aload_2,
            Instruction::Iconst_2,
            Instruction::Putfield(f_b),
            Instruction::Aload_2,
            Instruction::Iconst_3,
            Instruction::Putfield(f_c),
            Instruction::Aload_2,
            Instruction::Iconst_4,
            Instruction::Putfield(f_s),
            Instruction::Aload_2,
            Instruction::Iconst_5,
            Instruction::Putfield(f_i),
            Instruction::Aload_2,
            Instruction::Lconst_1,
            Instruction::Putfield(f_j),
            Instruction::Aload_2,
            Instruction::Fconst_1,
            Instruction::Putfield(f_f),
            Instruction::Aload_2,
            Instruction::Dconst_1,
            Instruction::Putfield(f_d),
            Instruction::Aload_0,
            Instruction::Aload_2,
            Instruction::Invokevirtual(m_virt_remat),
            Instruction::Pop,
            // CHA dominant target virtual call
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Invokevirtual(m_virt_dom),
            Instruction::Pop,
            // 36 dense tids virtual call (hits max_dense_span = 2048!)
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Invokevirtual(m_virt_many),
            Instruction::Ireturn,
        ];
        let m_caller = make_method(
            &mut pool,
            "specCaller",
            "(I)I",
            MethodAccessFlags::PUBLIC,
            caller_code,
            Vec::new(),
        )?;
        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![
                m_caller,
                m_early_def,
                m_init_def,
                m_remat_def,
                m_dom_def1,
                m_dom_def2,
            ],
            ..Default::default()
        };

        struct SpecInliner<'a> {
            cf: &'a ClassFile<'static>,
            f_z: u16,
            f_b: u16,
            f_c: u16,
            f_s: u16,
            f_i: u16,
            f_j: u16,
            f_f: u16,
            f_d: u16,
            fs_i: u16,
            fs_r: u16,
            m_init: u16,
            m_early: u16,
            m_virt_remat: u16,
            m_virt_dom: u16,
            m_virt_many: u16,
        }
        impl InlineProvider for SpecInliner<'_> {
            fn is_tier2(&self) -> bool {
                true
            }
            fn is_mega_specialized(&self) -> bool {
                true
            }
            fn resolve_alloc_info(&self, _: usize, _: u16) -> Option<ResolvedAllocInfo> {
                Some(ResolvedAllocInfo {
                    type_id: 55,
                    alloc_size: 64,
                    is_initialized: true,
                    is_finalizable: false,
                    is_reference_subclass: false,
                    fields: vec![
                        ResolvedFieldLayout {
                            byte_offset: 16,
                            kind: FastFieldKind::Boolean,
                            is_volatile: false,
                        },
                        ResolvedFieldLayout {
                            byte_offset: 17,
                            kind: FastFieldKind::Byte,
                            is_volatile: false,
                        },
                        ResolvedFieldLayout {
                            byte_offset: 18,
                            kind: FastFieldKind::Char,
                            is_volatile: false,
                        },
                        ResolvedFieldLayout {
                            byte_offset: 20,
                            kind: FastFieldKind::Short,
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
                })
            }
            fn resolve_instance_field(&self, _: usize, cp: u16) -> Option<ResolvedInstanceField> {
                let (off, kind) = if cp == self.f_z {
                    (16, FastFieldKind::Boolean)
                } else if cp == self.f_b {
                    (17, FastFieldKind::Byte)
                } else if cp == self.f_c {
                    (18, FastFieldKind::Char)
                } else if cp == self.f_s {
                    (20, FastFieldKind::Short)
                } else if cp == self.f_i {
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
                    in_arena: true,
                    declaring_class_ptr: 0x1000,
                    owner: None,
                })
            }
            fn resolve_static_field(&self, _: usize, cp: u16) -> Option<ResolvedStaticField> {
                let cell = if cp == self.fs_i {
                    0x5000
                } else if cp == self.fs_r {
                    0x5008
                } else {
                    return None;
                };
                Some(ResolvedStaticField {
                    cell_ptr: cell,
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
                _: u32,
                cp_index: u16,
                f: &mut InlineCalleeCallback<'_>,
            ) -> bool {
                if cp_index == self.m_init {
                    f(
                        self.cf,
                        &self.cf.methods[2],
                        0x1000,
                        0x2002,
                        InlineCalleeKind::Direct,
                        None,
                    );
                    true
                } else if cp_index == self.m_early {
                    f(
                        self.cf,
                        &self.cf.methods[1],
                        0x1000,
                        0x2001,
                        InlineCalleeKind::ChaSpeculative,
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
                if cp == self.m_virt_remat {
                    f(10, self.cf, &self.cf.methods[3], 0x1000, 0x2003, None);
                    1
                } else if cp == self.m_virt_dom {
                    f(10, self.cf, &self.cf.methods[4], 0x1000, 0x2004, None);
                    f(11, self.cf, &self.cf.methods[5], 0x1000, 0x2005, None);
                    2
                } else if cp == self.m_virt_many {
                    for tid in 100..136u32 {
                        let m_idx = if tid % 2 == 0 { 4 } else { 5 };
                        f(
                            tid,
                            self.cf,
                            &self.cf.methods[m_idx],
                            0x1000,
                            0x2000 + m_idx,
                            None,
                        );
                    }
                    36
                } else {
                    0
                }
            }
            fn cha_dominant_target(
                &self,
                _: usize,
                _: u32,
                cp: u16,
                _: &[(usize, usize, usize)],
            ) -> Option<(usize, usize, Vec<u32>)> {
                (cp == self.m_virt_dom).then(|| (0x1000, 0x2004, vec![11]))
            }
        }

        let inliner = SpecInliner {
            cf: &cf,
            f_z,
            f_b,
            f_c,
            f_s,
            f_i,
            f_j,
            f_f,
            f_d,
            fs_i,
            fs_r,
            m_init,
            m_early,
            m_virt_remat,
            m_virt_dom,
            m_virt_many,
        };
        let compiler = FastCompiler::new()?;
        let isa = compiler.target_isa.as_ref();
        let helpers = HelperDecls::for_target(CompileTarget::Native(isa))?;
        let compiled = compile_to_ir_and_code(
            isa,
            &helpers,
            &cf,
            &cf.methods[0],
            0x1000,
            0x2000,
            TEST_HEAP,
            &inliner,
            None,
        )?;
        assert!(compiled.code_bytes > 0);
    }

    // 3. Wasm multi-function bundle covering:
    //    - recursive bundled self-call (`wasm_func_idx == 0`) with normal and wide (> MAX_REG_ARGS) arity,
    //    - bundled non-leaf callees (>160 insns) returning Long, Float, Double, Object (hits stack-overflow
    //      return arms in ir_builder.rs + native-ABI return kinds in inlining.rs!),
    //    - bundled ChaSpeculative callee (>160 insns) hitting `used_cha_flag` deopt trap in speculative.rs!,
    //    - rebuild queue in wasm_bundle.rs when a second caller weakens non-null entry facts!,
    //    - inlined synchronized callee on wasm32 (coop yield in sync throw block!),
    //    - guarded non-pure bundled calls with `shared_bundled_exc_blk` + `hoisted_bundled_spill`,
    //    - `is_partial_megamorphic_site` + `has_bundled_mega_callee` + `mega_profile_threshold`.
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("WasmBundleCov")?;
        let f_any = pool.add_field_ref(this_class, "any", "I")?;
        let m_ext_call = pool.add_method_ref(this_class, "extCall", "()V")?;
        let m_self_wide = pool.add_method_ref(this_class, "rootWide", "(IIIIIII)I")?;
        let m_ret_l = pool.add_method_ref(this_class, "retLong", "(J)J")?;
        let m_ret_f = pool.add_method_ref(this_class, "retFloat", "(F)F")?;
        let m_ret_d = pool.add_method_ref(this_class, "retDouble", "(D)D")?;
        let m_ret_o = pool.add_method_ref(
            this_class,
            "retObj",
            "(Ljava/lang/Object;)Ljava/lang/Object;",
        )?;
        let m_cha_big = pool.add_method_ref(this_class, "chaBig", "(I)I")?;
        let m_mid_weak = pool.add_method_ref(this_class, "midWeak", "(Ljava/lang/Object;)V")?;
        let m_shared_nn = pool.add_method_ref(this_class, "sharedNn", "(Ljava/lang/Object;)V")?;
        let m_sync_in = pool.add_method_ref(this_class, "syncIn", "()V")?;
        let m_poly_bund = pool.add_method_ref(this_class, "polyBund", "(I)I")?;
        let m_poly_reg = pool.add_method_ref(this_class, "polyReg", "(I)I")?;
        let m_mega = pool.add_method_ref(this_class, "megaSite", "(I)I")?;
        let m_leaf_int = pool.add_method_ref(this_class, "leafInt", "(I)I")?;
        let m_leaf_void = pool.add_method_ref(this_class, "leafVoid", "(I)V")?;

        let make_big_body = |ret_ins: Instruction, load_ins: Instruction| -> Vec<Instruction> {
            let mut v = vec![Instruction::Invokestatic(m_ext_call), load_ins];
            for _ in 0..85 {
                v.push(Instruction::Iconst_1);
                v.push(Instruction::Pop);
            }
            v.push(ret_ins);
            v
        };
        let mut big_poly1 = vec![Instruction::Invokestatic(m_ext_call), Instruction::Iload_1];
        for _ in 0..85 {
            big_poly1.push(Instruction::Iconst_1);
            big_poly1.push(Instruction::Iadd);
        }
        big_poly1.push(Instruction::Ireturn);
        let mut big_poly2 = vec![Instruction::Invokestatic(m_ext_call), Instruction::Iload_1];
        for _ in 0..85 {
            big_poly2.push(Instruction::Iconst_2);
            big_poly2.push(Instruction::Iadd);
        }
        big_poly2.push(Instruction::Ireturn);
        let mut big_shared_nn = vec![
            Instruction::Invokestatic(m_ext_call),
            Instruction::Aload_0,
            Instruction::Getfield(f_any),
            Instruction::Pop,
        ];
        for _ in 0..85 {
            big_shared_nn.push(Instruction::Iconst_1);
            big_shared_nn.push(Instruction::Pop);
        }
        big_shared_nn.push(Instruction::Return);
        let mut big_mid_weak = vec![
            Instruction::Invokestatic(m_ext_call),
            Instruction::Aload_0,
            Instruction::Invokestatic(m_shared_nn),
            Instruction::Iconst_1,
            Instruction::Invokestatic(m_leaf_int),
            Instruction::Invokestatic(m_leaf_void),
        ];
        for _ in 0..85 {
            big_mid_weak.push(Instruction::Iconst_1);
            big_mid_weak.push(Instruction::Pop);
        }
        big_mid_weak.push(Instruction::Return);
        // Leaf bundled callees (non-entry cold bailout call -> is_leaf_frame == true -> triggers
        // try_derive_fast_leaf_clif + fast_leaf_map rebuild + emit_bundled_wasm_call fast_leaf_idx!).
        let mut leaf_int_code = vec![
            Instruction::Iload_0,                  // 0
            Instruction::Ifne(8),                  // 1 -> 9
            Instruction::Invokestatic(m_ext_call), // 4 (cold bailout!)
            Instruction::Iconst_0,                 // 7
            Instruction::Ireturn,                  // 8
        ];
        for _ in 0..80 {
            leaf_int_code.push(Instruction::Iconst_1);
            leaf_int_code.push(Instruction::Pop);
        }
        leaf_int_code.push(Instruction::Iload_0);
        leaf_int_code.push(Instruction::Ireturn);
        let mut leaf_void_code = vec![
            Instruction::Iload_0,                  // 0
            Instruction::Ifne(7),                  // 1 -> 8
            Instruction::Invokestatic(m_ext_call), // 4 (cold bailout!)
            Instruction::Return,                   // 7
        ];
        for _ in 0..80 {
            leaf_void_code.push(Instruction::Iconst_1);
            leaf_void_code.push(Instruction::Pop);
        }
        leaf_void_code.push(Instruction::Return);

        let m_sync = make_method(
            &mut pool,
            "syncIn",
            "()V",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::SYNCHRONIZED,
            vec![Instruction::Return],
            Vec::new(),
        )?;
        let m_rl = make_method(
            &mut pool,
            "retLong",
            "(J)J",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            make_big_body(Instruction::Lreturn, Instruction::Lload_0),
            Vec::new(),
        )?;
        let m_rf = make_method(
            &mut pool,
            "retFloat",
            "(F)F",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            make_big_body(Instruction::Freturn, Instruction::Fload_0),
            Vec::new(),
        )?;
        let m_rd = make_method(
            &mut pool,
            "retDouble",
            "(D)D",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            make_big_body(Instruction::Dreturn, Instruction::Dload_0),
            Vec::new(),
        )?;
        let m_ro = make_method(
            &mut pool,
            "retObj",
            "(Ljava/lang/Object;)Ljava/lang/Object;",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            make_big_body(Instruction::Areturn, Instruction::Aload_0),
            Vec::new(),
        )?;
        let m_pb1 = make_method(
            &mut pool,
            "polyBund",
            "(I)I",
            MethodAccessFlags::PUBLIC,
            big_poly1.clone(),
            Vec::new(),
        )?;
        let m_pb2 = make_method(
            &mut pool,
            "polyBund2",
            "(I)I",
            MethodAccessFlags::PUBLIC,
            big_poly2,
            Vec::new(),
        )?;
        let m_cha = make_method(
            &mut pool,
            "chaBig",
            "(I)I",
            MethodAccessFlags::PUBLIC,
            big_poly1,
            Vec::new(),
        )?;
        let m_snn = make_method(
            &mut pool,
            "sharedNn",
            "(Ljava/lang/Object;)V",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            big_shared_nn,
            Vec::new(),
        )?;
        let m_mw = make_method(
            &mut pool,
            "midWeak",
            "(Ljava/lang/Object;)V",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            big_mid_weak,
            Vec::new(),
        )?;
        let m_li = make_method(
            &mut pool,
            "leafInt",
            "(I)I",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            leaf_int_code,
            Vec::new(),
        )?;
        let m_lv = make_method(
            &mut pool,
            "leafVoid",
            "(I)V",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            leaf_void_code,
            Vec::new(),
        )?;

        // Wide recursive root calling itself (`wasm_func_idx == 0` wide arity!) with a loop
        // (`root_has_loop == true`) and one bundled callee (`m_ret_l`) so bundling is enabled.
        let root_wide_code = vec![
            Instruction::Iload_0,                   // 0
            Instruction::Ifgt(5),                   // 1 -> 6
            Instruction::Iload_1,                   // 4
            Instruction::Ireturn,                   // 5
            Instruction::Iload_0,                   // 6
            Instruction::Iconst_1,                  // 7
            Instruction::Isub,                      // 8
            Instruction::Iload_1,                   // 9
            Instruction::Iload_2,                   // 10
            Instruction::Iload_3,                   // 11
            Instruction::Iload(4),                  // 12
            Instruction::Iload(5),                  // 14
            Instruction::Iload(6),                  // 16
            Instruction::Invokestatic(m_self_wide), // 18
            Instruction::Istore_1,                  // 21
            Instruction::Lconst_1,                  // 22
            Instruction::Invokestatic(m_ret_l),     // 23
            Instruction::Pop2,                      // 26
            Instruction::Iinc(0, -1),               // 27
            Instruction::Iload_0,                   // 30
            Instruction::Ifgt(-31),                 // 31 -> 0
            Instruction::Iload_1,                   // 34
            Instruction::Ireturn,                   // 35
        ];
        let m_root_wide = make_method(
            &mut pool,
            "rootWide",
            "(IIIIIII)I",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            root_wide_code,
            Vec::new(),
        )?;

        // Main bundled root (has loop so `enable_bundling == true`, no monitors!) calling chaBig
        // (CHA deopt bundled call!), sharedNn with non-null `this`, midWeak passing unknown-null
        // arg2 (triggers rebuild queue + fast-leaf H_fast derivation for leafInt & leafVoid!),
        // syncIn (bundled synchronized callee!), retLong/Float/Double/Obj, polyBund (partial mega),
        // polyReg (non-mega guarded bundled arms), and megaSite.
        let root_main_code = vec![
            Instruction::Iload_1,     // 0
            Instruction::Ifle(9),     // 1 -> 10
            Instruction::Iinc(1, -1), // 4
            Instruction::Goto(-7),    // 7 -> 0
            Instruction::Aload_0,     // 10
            Instruction::Iload_1,
            Instruction::Invokevirtual(m_cha_big),
            Instruction::Pop,
            Instruction::Aload_0,
            Instruction::Invokestatic(m_shared_nn),
            Instruction::Aload_2,
            Instruction::Invokestatic(m_mid_weak),
            Instruction::Aload_0,
            Instruction::Invokevirtual(m_sync_in),
            Instruction::Lconst_1,
            Instruction::Invokestatic(m_ret_l),
            Instruction::Pop2,
            Instruction::Fconst_1,
            Instruction::Invokestatic(m_ret_f),
            Instruction::Pop,
            Instruction::Dconst_1,
            Instruction::Invokestatic(m_ret_d),
            Instruction::Pop2,
            Instruction::Aload_0,
            Instruction::Invokestatic(m_ret_o),
            Instruction::Pop,
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Invokevirtual(m_poly_bund),
            Instruction::Pop,
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Invokevirtual(m_poly_reg),
            Instruction::Pop,
            Instruction::Aload_0,
            Instruction::Iload_1,
            Instruction::Invokevirtual(m_mega),
            Instruction::Ireturn,
        ];
        let poly_bund_bci = Instruction::with_offsets(&root_main_code)
            .find_map(|(pc, ins)| {
                matches!(ins, Instruction::Invokevirtual(cp) if *cp == m_poly_bund).then_some(pc)
            })
            .unwrap_or(0);
        let m_root_main = make_method(
            &mut pool,
            "rootMain",
            "(ILjava/lang/Object;)I",
            MethodAccessFlags::PUBLIC,
            root_main_code,
            Vec::new(),
        )?;
        // Separate loop-free root that inlines `syncIn` on wasm32 (covers inlining.rs 644-666!).
        let m_root_sync = make_method(
            &mut pool,
            "rootSync",
            "()V",
            MethodAccessFlags::PUBLIC,
            vec![
                Instruction::Aload_0,
                Instruction::Invokevirtual(m_sync_in),
                Instruction::Return,
            ],
            Vec::new(),
        )?;
        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![
                m_root_main, // 0
                m_root_wide, // 1
                m_sync,      // 2
                m_rl,        // 3
                m_rf,        // 4
                m_rd,        // 5
                m_ro,        // 6
                m_pb1,       // 7
                m_pb2,       // 8
                m_cha,       // 9
                m_snn,       // 10
                m_mw,        // 11
                m_root_sync, // 12
                m_li,        // 13
                m_lv,        // 14
            ],
            ..Default::default()
        };

        struct WasmBundleInliner<'a> {
            cf: &'a ClassFile<'static>,
            m_sync_in: u16,
            m_ret_l: u16,
            m_ret_f: u16,
            m_ret_d: u16,
            m_ret_o: u16,
            m_poly_bund: u16,
            m_poly_reg: u16,
            m_cha_big: u16,
            m_shared_nn: u16,
            m_mid_weak: u16,
            m_self_wide: u16,
            m_leaf_int: u16,
            m_leaf_void: u16,
            poly_bund_bci: usize,
        }
        impl InlineProvider for WasmBundleInliner<'_> {
            fn is_tier2(&self) -> bool {
                true
            }
            fn is_mega_specialized(&self) -> bool {
                true
            }
            fn has_bundled_mega_callee(&self) -> bool {
                true
            }
            fn mega_profile_threshold(&self) -> Option<u32> {
                Some(16)
            }
            fn is_partial_megamorphic_site(&self, _: usize, _: usize, bci: usize) -> bool {
                bci == self.poly_bund_bci
            }
            fn is_statically_bound_self_call(&self, _: usize, _: u32, cp: u16) -> bool {
                cp == self.m_self_wide
            }
            fn resolve_instance_field(&self, _: usize, _: u16) -> Option<ResolvedInstanceField> {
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
            }
            fn with_inline_callee(
                &self,
                _: usize,
                _: u32,
                cp_index: u16,
                f: &mut InlineCalleeCallback<'_>,
            ) -> bool {
                let (idx, kind) = if cp_index == self.m_sync_in {
                    (2, InlineCalleeKind::Direct)
                } else if cp_index == self.m_ret_l {
                    (3, InlineCalleeKind::Direct)
                } else if cp_index == self.m_ret_f {
                    (4, InlineCalleeKind::Direct)
                } else if cp_index == self.m_ret_d {
                    (5, InlineCalleeKind::Direct)
                } else if cp_index == self.m_ret_o {
                    (6, InlineCalleeKind::Direct)
                } else if cp_index == self.m_cha_big {
                    (9, InlineCalleeKind::ChaSpeculative)
                } else if cp_index == self.m_shared_nn {
                    (10, InlineCalleeKind::Direct)
                } else if cp_index == self.m_mid_weak {
                    (11, InlineCalleeKind::Direct)
                } else if cp_index == self.m_leaf_int {
                    (13, InlineCalleeKind::Direct)
                } else if cp_index == self.m_leaf_void {
                    (14, InlineCalleeKind::Direct)
                } else {
                    return false;
                };
                f(
                    self.cf,
                    &self.cf.methods[idx],
                    0x1000,
                    0x2000 + idx,
                    kind,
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
                cp: u16,
                f: &mut SpeculativeCalleeCallback<'_>,
            ) -> usize {
                if cp != self.m_poly_bund && cp != self.m_poly_reg {
                    return 0;
                }
                f(10, self.cf, &self.cf.methods[7], 0x1000, 0x2007, None);
                f(20, self.cf, &self.cf.methods[8], 0x1000, 0x2008, None);
                2
            }
            fn with_bundled_callee(
                &self,
                _: usize,
                method_ptr: usize,
                f: &mut BundledCalleeCallback<'_>,
            ) -> bool {
                let idx = method_ptr.saturating_sub(0x2000);
                if let Some(m) = self.cf.methods.get(idx) {
                    f(self.cf, m);
                    true
                } else {
                    false
                }
            }
        }

        let inliner = WasmBundleInliner {
            cf: &cf,
            m_sync_in,
            m_ret_l,
            m_ret_f,
            m_ret_d,
            m_ret_o,
            m_poly_bund,
            m_poly_reg,
            m_cha_big,
            m_shared_nn,
            m_mid_weak,
            m_self_wide,
            m_leaf_int,
            m_leaf_void,
            poly_bund_bci,
        };
        for root_idx in [0usize, 1, 12] {
            let wasm = FastCompiler::compile_wasm_bytes_with_inliner(
                &cf,
                &cf.methods[root_idx],
                0x1000,
                0x2000 + root_idx,
                TEST_HEAP,
                &wasm_helper_slots(),
                &inliner,
                false,
            )?;
            assert_ne!(wasm.wasm_bytes, [] as [u8; 0]);
        }
    }

    Ok(())
}

#[test]
fn inline_provider_default_methods_and_debug_impls() {
    struct MinProvider;
    impl InlineProvider for MinProvider {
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
    let p = MinProvider;
    assert!(!p.is_class_resolved_non_interface(0, 0));
    assert!(p.resolve_static_field(0, 0).is_none());
    assert!(p.resolve_anewarray_type_id(0, 0).is_none());
    assert!(p.resolve_final_array_component_type_id(0).is_none());
    assert!(!p.is_object_array_type_id(0));
    assert!(!p.is_reference_refers_to0_owner(0, b""));
    assert!(p.resolve_interned_string("x").is_none());
    assert!(!p.has_constant_pool_patch(0, 0));
    assert!(!p.is_array_store_compatible(0, 0));
    assert!(p.resolve_type_check_target(0, 0).is_none());
    assert!(!p.with_bundled_callee(0, 0, &mut |_, _| {}));
    assert!(!p.is_stabilized_loop_callee(0, 0));
    assert!(!p.has_bundled_mega_callee());

    let alloc = ResolvedAllocInfo {
        type_id: 1,
        alloc_size: 16,
        is_initialized: true,
        is_finalizable: false,
        is_reference_subclass: false,
        fields: Vec::new(),
        owner: None,
    };
    assert!(format!("{alloc:?}").contains("ResolvedAllocInfo"));
    let indy1 = ResolvedIndyTarget::Construct {
        alloc_info: alloc,
        ctor_class_ptr: 1,
        ctor_method_ptr: 2,
        owner: None,
    };
    let indy2 = ResolvedIndyTarget::ConstantObject {
        type_id: 3,
        encoded_ptr: 4,
        owner: None,
    };
    let indy3 = ResolvedIndyTarget::DirectCall {
        target_class_ptr: 5,
        target_method_ptr: 6,
        has_receiver_null_check: true,
        owner: None,
    };
    assert!(format!("{indy1:?}").contains("Construct"));
    assert!(format!("{indy2:?}").contains("ConstantObject"));
    assert!(format!("{indy3:?}").contains("DirectCall"));
}

#[test]
fn fence_intrinsics_invalidate_cached_fields_and_emit_fence_on_x64() -> Result<()> {
    let x64_builder = isa::lookup_by_name("x86_64-unknown-linux-gnu")
        .map_err(|e| InternalError(format!("x86_64 target unavailable: {e}")))?;
    let x64_isa = x64_builder.finish(build_isa_flags(false, false)?)?;
    let x64_helpers = HelperDecls::for_target(CompileTarget::Native(x64_isa.as_ref()))?;

    struct PlainFieldInliner {
        field_cp: u16,
    }
    impl InlineProvider for PlainFieldInliner {
        fn with_inline_callee(
            &self,
            _: usize,
            _: u32,
            _: u16,
            _: &mut InlineCalleeCallback<'_>,
        ) -> bool {
            false
        }
        fn resolve_instance_field(&self, _: usize, cp_idx: u16) -> Option<ResolvedInstanceField> {
            (cp_idx == self.field_cp).then_some(ResolvedInstanceField {
                byte_offset: 24,
                field_kind: FastFieldKind::Int,
                is_volatile: false,
                is_final: false,
                trust_final: false,
                in_arena: true,
                declaring_class_ptr: 0x1000,
                owner: None,
            })
        }
    }

    let cases: [(&str, &str, bool); 8] = [
        ("java/lang/invoke/VarHandle", "acquireFence", true),
        ("java/lang/invoke/VarHandle", "releaseFence", true),
        ("java/lang/invoke/VarHandle", "loadLoadFence", true),
        ("java/lang/invoke/VarHandle", "storeStoreFence", true),
        ("java/lang/invoke/VarHandle", "fullFence", true),
        ("jdk/internal/misc/Unsafe", "loadFence", false),
        ("jdk/internal/misc/Unsafe", "storeFence", false),
        ("jdk/internal/misc/Unsafe", "fullFence", false),
    ];

    for (owner_name, fence_name, is_static) in cases {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("FenceCseTest")?;
        let field_cp = pool.add_field_ref(this_class, "val", "I")?;
        let fence_class = pool.add_class(owner_name)?;
        let fence_mref = pool.add_method_ref(fence_class, fence_name, "()V")?;

        let mut code = vec![Instruction::Aload_0, Instruction::Getfield(field_cp)];
        if is_static {
            code.push(Instruction::Invokestatic(fence_mref));
        } else {
            code.push(Instruction::Aload_1);
            code.push(Instruction::Invokevirtual(fence_mref));
        }
        code.extend([
            Instruction::Aload_0,
            Instruction::Getfield(field_cp),
            Instruction::Iadd,
            Instruction::Ireturn,
        ]);

        let desc = if is_static {
            "(LFenceCseTest;)I"
        } else {
            "(LFenceCseTest;Ljdk/internal/misc/Unsafe;)I"
        };
        let method = make_method(
            &mut pool,
            "readAroundFence",
            desc,
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            code,
            Vec::new(),
        )?;
        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![method],
            ..Default::default()
        };
        let inliner = PlainFieldInliner { field_cp };
        let built = build_fast_ir(
            CompileTarget::Native(x64_isa.as_ref()),
            &x64_helpers,
            &cf,
            &cf.methods[0],
            0x1000,
            0x2000,
            TEST_HEAP,
            &inliner,
            None,
            None,
            BundleEntryFacts::default(),
        )?;
        let ir = format!("{}", built.module_ctx.func);
        assert!(
            ir.lines().any(|line| line.trim() == "fence"),
            "{owner_name}.{fence_name} must emit a Cranelift fence on x64:\n{ir}"
        );
        let load_count = ir.matches("load.i32").count();
        assert!(
            load_count >= 2,
            "{owner_name}.{fence_name} must invalidate cached plain fields across the fence (found {load_count} load.i32):\n{ir}"
        );
    }
    Ok(())
}

#[test]
fn nested_instance_field_loop_bound_requires_trusted_final_outer_outside_init() -> Result<()> {
    use super::super::cfg_analysis::{BytecodeCfg, LoopBound, detect_versioned_counted_loops};
    use super::super::ea::EaPlan;

    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("InnerLoop")?;
    let outer_class = pool.add_class("OuterClass")?;
    let f_outer = pool.add_field_ref(this_class, "this$0", "LOuterClass;")?;
    let f_dim = pool.add_field_ref(outer_class, "dim", "I")?;

    // int sum(InnerLoop this, int[] arr) { int s = 0; for (int i = 0; i < this.outer.dim; i++) s += arr[i]; return s; }
    // locals: 0 = this, 1 = arr, 2 = s, 3 = i
    let code = vec![
        Instruction::Iconst_0, // pc 0
        Instruction::Istore_2, // pc 1
        Instruction::Iconst_0, // pc 2
        Instruction::Istore_3, // pc 3
        // loop header (pc 4):
        Instruction::Iload_3,           // pc 4
        Instruction::Aload_0,           // pc 5
        Instruction::Getfield(f_outer), // pc 6 (3 bytes)
        Instruction::Getfield(f_dim),   // pc 9 (3 bytes)
        Instruction::If_icmpge(15),     // pc 12 (3 bytes) -> exit pc 27
        // loop body (pc 15):
        Instruction::Iload_2,    // pc 15
        Instruction::Aload_1,    // pc 16
        Instruction::Iload_3,    // pc 17
        Instruction::Iaload,     // pc 18
        Instruction::Iadd,       // pc 19
        Instruction::Istore_2,   // pc 20
        Instruction::Iinc(3, 1), // pc 21 (3 bytes)
        Instruction::Goto(-20),  // pc 24 (3 bytes) -> header pc 4
        // exit (pc 27):
        Instruction::Iload_2, // pc 27
        Instruction::Ireturn, // pc 28
    ];

    let mut blocks = AHashMap::default();
    let mut stack_params = AHashMap::default();
    for pc in [0usize, 4, 15, 27] {
        blocks.insert(
            pc,
            Block::from_u32(u32::try_from(pc).map_err(|e| InternalError(e.to_string()))?),
        );
        stack_params.insert(pc, Vec::new());
    }
    let cfg = BytecodeCfg::analyze(&code, &blocks, &[], 0)?;
    let empty_inline = AHashMap::default();
    let empty_analyses = AHashMap::default();
    let ea_plan = EaPlan::default();

    struct OuterFieldInliner {
        f_outer: u16,
        f_dim: u16,
        outer_final: bool,
        outer_trust_final: bool,
    }
    impl InlineProvider for OuterFieldInliner {
        fn with_inline_callee(
            &self,
            _: usize,
            _: u32,
            _: u16,
            _: &mut InlineCalleeCallback<'_>,
        ) -> bool {
            false
        }
        fn resolve_instance_field(&self, _: usize, cp_idx: u16) -> Option<ResolvedInstanceField> {
            if cp_idx == self.f_outer {
                Some(ResolvedInstanceField {
                    byte_offset: 16,
                    field_kind: FastFieldKind::Reference,
                    is_volatile: false,
                    is_final: self.outer_final,
                    trust_final: self.outer_trust_final,
                    in_arena: true,
                    declaring_class_ptr: 0x1000,
                    owner: None,
                })
            } else if cp_idx == self.f_dim {
                Some(ResolvedInstanceField {
                    byte_offset: 24,
                    field_kind: FastFieldKind::Int,
                    is_volatile: false,
                    is_final: false,
                    trust_final: false,
                    in_arena: true,
                    declaring_class_ptr: 0x2000,
                    owner: None,
                })
            } else {
                None
            }
        }
    }

    // 1. Trusted-final outer field outside `<init>` -> eligible for NestedInstanceField bound.
    let trusted = OuterFieldInliner {
        f_outer,
        f_dim,
        outer_final: true,
        outer_trust_final: true,
    };
    let loops = detect_versioned_counted_loops(
        &cfg,
        &code,
        &[],
        &stack_params,
        &pool,
        &trusted,
        0x1000,
        0,
        false,
        0,
        &empty_inline,
        &empty_analyses,
        &ea_plan,
    );
    assert_eq!(loops.len(), 1);
    assert!(matches!(
        loops[0].bound,
        LoopBound::NestedInstanceField {
            obj_local: 0,
            outer_offset: 16,
            inner_offset: 24,
        }
    ));

    // 2. Same trusted-final field inside `<init>` -> rejected.
    let init_loops = detect_versioned_counted_loops(
        &cfg,
        &code,
        &[],
        &stack_params,
        &pool,
        &trusted,
        0x1000,
        1 << 30,
        true,
        0,
        &empty_inline,
        &empty_analyses,
        &ea_plan,
    );
    assert!(init_loops.is_empty());

    // 3. Non-final outer field -> rejected (would cache unrooted mutable ref across safepoints).
    let mutable = OuterFieldInliner {
        f_outer,
        f_dim,
        outer_final: false,
        outer_trust_final: false,
    };
    let mutable_loops = detect_versioned_counted_loops(
        &cfg,
        &code,
        &[],
        &stack_params,
        &pool,
        &mutable,
        0x1000,
        0,
        false,
        0,
        &empty_inline,
        &empty_analyses,
        &ea_plan,
    );
    assert!(mutable_loops.is_empty());

    // 4. Untrusted final outer field (reflectively mutable) -> rejected.
    let untrusted = OuterFieldInliner {
        f_outer,
        f_dim,
        outer_final: true,
        outer_trust_final: false,
    };
    let untrusted_loops = detect_versioned_counted_loops(
        &cfg,
        &code,
        &[],
        &stack_params,
        &pool,
        &untrusted,
        0x1000,
        0,
        false,
        0,
        &empty_inline,
        &empty_analyses,
        &ea_plan,
    );
    assert!(untrusted_loops.is_empty());

    Ok(())
}
