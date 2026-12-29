#![expect(
    clippy::items_after_statements,
    clippy::similar_names,
    reason = "unit tests define local InlineProvider helpers and short bytecode fixture bindings"
)]

use super::{TEST_HEAP_ABI as TEST_HEAP, stub_symbols};
use ristretto_jit::Result;
use ristretto_jit::fast::{
    FastCompiler, FastFieldKind, FastFunction, InlineCalleeCallback, InlineCalleeKind,
    InlineProvider, ResolvedAllocInfo, ResolvedFieldLayout, ResolvedInstanceField,
    ResolvedStaticField, ResolvedTypeCheck, SpeculativeCalleeCallback,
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
    ArrayType, Attribute, ExceptionTableEntry, Instruction, MaxLocals, MaxStack,
};
use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, Method, MethodAccessFlags};

/// Minimal label-aware JVM bytecode builder so synthetic tests never miscalculate branch offsets.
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
        clippy::cast_possible_truncation,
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
            let from_pc = pcs[ins_idx] as i64;
            let to_pc = pcs[target_idx] as i64;
            let diff = to_pc - from_pc;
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

fn compile_method_with_inliner(
    pool: ConstantPool<'static>,
    this_class: u16,
    descriptor: &str,
    access_flags: MethodAccessFlags,
    code: Vec<Instruction>,
    exception_table: Vec<ExceptionTableEntry>,
    inliner: &dyn InlineProvider,
) -> Result<FastFunction> {
    let mut pool = pool;
    let code_idx = pool.add_utf8("Code")?;
    let name_idx = pool.add_utf8("testMethod")?;
    let desc_idx = pool.add_utf8(descriptor)?;
    let max_stack = code.max_stack(&pool)?;
    let mut method = Method {
        access_flags,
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
        exception_table,
        attributes: Vec::new(),
    });
    let cf = ClassFile {
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: pool,
        this_class,
        methods: vec![method],
        ..Default::default()
    };
    let compiler = FastCompiler::new()?;
    let syms = stub_symbols();
    compiler.compile_with_inliner(
        &cf,
        &cf.methods[0],
        0x1000,
        0x2000,
        TEST_HEAP,
        &syms,
        inliner,
    )
}

fn compile_static(descriptor: &str, code: Vec<Instruction>) -> Result<FastFunction> {
    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("LoopIfTest")?;
    compile_method_with_inliner(
        pool,
        this_class,
        descriptor,
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        code,
        Vec::new(),
        &NoInline,
    )
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "exercises SIMD auto-vectorization for F64X2, F32X4, I32X4, I8X16 and 4x/2x scalar unrolling"
)]
fn loop_opt_simd_all_element_types_and_scalar_unrolling() -> Result<()> {
    // 1. F64X2 SIMD loop with Dconst_0, Dconst_1, Ldc2_w(Double), Dload_*, Daload/Dastore,
    //    Dadd/Dsub/Dmul/Ddiv/Dneg, Dup2 (cat2), and `i = i + 1` store fallback in strip_trailing_iv_inc1.
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("SimdDouble")?;
        let d_const = pool.add_double(3.5)?;
        let mut cb = CodeBuilder::new();
        let hdr = cb.label();
        let exit = cb.label();
        // Params: (0:[D dst, 1:[D a, 2:[D b, 3-4:D inv, 5:I n), local 6:I i
        cb.emit(Instruction::Iconst_0);
        cb.emit(Instruction::Istore(6));
        cb.bind(hdr);
        cb.emit(Instruction::Iload(6));
        cb.emit(Instruction::Iload(5));
        cb.branch(Instruction::If_icmpge(0), exit);
        cb.emit(Instruction::Aload_0);
        cb.emit(Instruction::Iload(6));
        cb.emit(Instruction::Aload_1);
        cb.emit(Instruction::Iload(6));
        cb.emit(Instruction::Daload);
        cb.emit(Instruction::Dup2);
        cb.emit(Instruction::Dneg);
        cb.emit(Instruction::Dadd);
        cb.emit(Instruction::Aload_2);
        cb.emit(Instruction::Iload(6));
        cb.emit(Instruction::Daload);
        cb.emit(Instruction::Dsub);
        cb.emit(Instruction::Dload_3);
        cb.emit(Instruction::Dmul);
        cb.emit(Instruction::Ldc2_w(d_const));
        cb.emit(Instruction::Ddiv);
        cb.emit(Instruction::Dconst_0);
        cb.emit(Instruction::Dadd);
        cb.emit(Instruction::Dconst_1);
        cb.emit(Instruction::Dadd);
        cb.emit(Instruction::Dastore);
        cb.emit(Instruction::Iload(6));
        cb.emit(Instruction::Iconst_1);
        cb.emit(Instruction::Iadd);
        cb.emit(Instruction::Istore(6));
        cb.branch(Instruction::Goto(0), hdr);
        cb.bind(exit);
        cb.emit(Instruction::Return);
        let compiled = compile_method_with_inliner(
            pool,
            this_class,
            "([D[D[DDI)V",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            cb.finish(),
            Vec::new(),
            &NoInline,
        )?;
        assert!(compiled.code_bytes() > 0);
    }

    // 2. F32X4 SIMD loop with Fconst_0/1/2, Ldc(Float), Ldc_w(Float), Fload_*, Faload/Fastore,
    //    Fadd/Fsub/Fmul/Fdiv/Fneg, Dup, Swap, Pop, Dup2 (2x cat1).
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("SimdFloat")?;
        let f1 = pool.add_float(1.5)?;
        let f2 = pool.add_float(2.5)?;
        let mut cb = CodeBuilder::new();
        let hdr = cb.label();
        let exit = cb.label();
        // Params: (0:[F dst, 1:[F a, 2:F inv, 3:I n), local 4:I i
        cb.emit(Instruction::Iconst_0);
        cb.emit(Instruction::Istore(4));
        cb.bind(hdr);
        cb.emit(Instruction::Iload(4));
        cb.emit(Instruction::Iload_3);
        cb.branch(Instruction::If_icmpge(0), exit);
        cb.emit(Instruction::Nop);
        cb.emit(Instruction::Aload_0);
        cb.emit(Instruction::Iload(4));
        cb.emit(Instruction::Aload_1);
        cb.emit(Instruction::Iload(4));
        cb.emit(Instruction::Faload);
        cb.emit(Instruction::Dup);
        cb.emit(Instruction::Fneg);
        cb.emit(Instruction::Fadd);
        cb.emit(Instruction::Fload_2);
        cb.emit(Instruction::Swap);
        cb.emit(Instruction::Fsub);
        cb.emit(Instruction::Fconst_0);
        cb.emit(Instruction::Pop);
        cb.emit(Instruction::Fconst_1);
        cb.emit(Instruction::Fconst_2);
        cb.emit(Instruction::Dup2);
        cb.emit(Instruction::Fmul);
        cb.emit(Instruction::Fadd);
        cb.emit(Instruction::Fadd);
        cb.emit(Instruction::Fadd);
        cb.emit(Instruction::Ldc(u8::try_from(f1)?));
        cb.emit(Instruction::Fdiv);
        cb.emit(Instruction::Ldc_w(f2));
        cb.emit(Instruction::Fmul);
        cb.emit(Instruction::Fastore);
        cb.emit(Instruction::Iinc(4, 1));
        cb.branch(Instruction::Goto(0), hdr);
        cb.bind(exit);
        cb.emit(Instruction::Return);
        let compiled = compile_method_with_inliner(
            pool,
            this_class,
            "([F[FFI)V",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            cb.finish(),
            Vec::new(),
            &NoInline,
        )?;
        assert!(compiled.code_bytes() > 0);
    }

    // 3. I32X4 SIMD loop with TWO stores, shifted offsets (i+1, i-1) triggering alias checks,
    //    Iadd/Isub/Imul/Iand/Ior/Ixor/Ineg, Bipush/Sipush/Ldc/Ldc_w(Int), invariant int local, Iinc_w.
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("SimdInt")?;
        let i1 = pool.add_integer(12345)?;
        let i2 = pool.add_integer(67890)?;
        let mut cb = CodeBuilder::new();
        let hdr = cb.label();
        let exit = cb.label();
        // Params: (0:[I out1, 1:[I out2, 2:[I src, 3:I inv, 4:I n), local 5:I i
        cb.emit(Instruction::Iconst_1);
        cb.emit(Instruction::Istore(5));
        cb.bind(hdr);
        cb.emit(Instruction::Iload(5));
        cb.emit(Instruction::Iload(4));
        cb.branch(Instruction::If_icmpge(0), exit);
        // out1[i] = (-(src[i+1] + src[i-1]) * inv & ldc1) | (bipush(7) ^ ldc_w2)
        cb.emit(Instruction::Aload_0);
        cb.emit(Instruction::Iload(5));
        cb.emit(Instruction::Aload_2);
        cb.emit(Instruction::Iload(5));
        cb.emit(Instruction::Iconst_1);
        cb.emit(Instruction::Iadd);
        cb.emit(Instruction::Iaload);
        cb.emit(Instruction::Aload_2);
        cb.emit(Instruction::Iload(5));
        cb.emit(Instruction::Iconst_1);
        cb.emit(Instruction::Isub);
        cb.emit(Instruction::Iaload);
        cb.emit(Instruction::Iadd);
        cb.emit(Instruction::Ineg);
        cb.emit(Instruction::Iload_3);
        cb.emit(Instruction::Imul);
        cb.emit(Instruction::Ldc(u8::try_from(i1)?));
        cb.emit(Instruction::Iand);
        cb.emit(Instruction::Bipush(7));
        cb.emit(Instruction::Ldc_w(i2));
        cb.emit(Instruction::Ixor);
        cb.emit(Instruction::Ior);
        cb.emit(Instruction::Iastore);
        // out2[i] = src[i] - sipush(300)
        cb.emit(Instruction::Aload_1);
        cb.emit(Instruction::Iload(5));
        cb.emit(Instruction::Aload_2);
        cb.emit(Instruction::Iload(5));
        cb.emit(Instruction::Iaload);
        cb.emit(Instruction::Sipush(300));
        cb.emit(Instruction::Isub);
        cb.emit(Instruction::Iastore);
        cb.emit(Instruction::Iinc_w(5, 1));
        cb.branch(Instruction::Goto(0), hdr);
        cb.bind(exit);
        cb.emit(Instruction::Return);
        let compiled = compile_method_with_inliner(
            pool,
            this_class,
            "([I[I[III)V",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            cb.finish(),
            Vec::new(),
            &NoInline,
        )?;
        assert!(compiled.code_bytes() > 0);
    }

    // 4. I8X16 SIMD loops covering all 4 bastore mask paths:
    //    (a) unknown byte[] param (runtime type_id check),
    //    (b) known Newarray(Byte) (no mask),
    //    (c) known Newarray(Boolean) (const 1 mask),
    //    (d) constant 1 store (ConstI32(0|1) elides mask) + invariant int local store.
    for variant in 0..4u8 {
        let mut cb = CodeBuilder::new();
        let hdr = cb.label();
        let exit = cb.label();
        match variant {
            0 => {
                // (0:[B dst, 1:[B src, 2:I inv, 3:I n), local 4:I i
                cb.emit(Instruction::Iconst_0);
                cb.emit(Instruction::Istore(4));
                cb.bind(hdr);
                cb.emit(Instruction::Iload(4));
                cb.emit(Instruction::Iload_3);
                cb.branch(Instruction::If_icmpge(0), exit);
                cb.emit(Instruction::Aload_0);
                cb.emit(Instruction::Iload(4));
                cb.emit(Instruction::Aload_1);
                cb.emit(Instruction::Iload(4));
                cb.emit(Instruction::Baload);
                cb.emit(Instruction::Bastore);
                cb.emit(Instruction::Iinc(4, 1));
                cb.branch(Instruction::Goto(0), hdr);
                cb.bind(exit);
                cb.emit(Instruction::Return);
                let compiled = compile_static("([B[BII)V", cb.finish())?;
                assert!(compiled.code_bytes() > 0);
            }
            1 => {
                // Known byte[] allocated via Newarray(Byte), storing invariant local
                cb.emit(Instruction::Iload_0);
                cb.emit(Instruction::Newarray(ArrayType::Byte));
                cb.emit(Instruction::Astore_2);
                cb.emit(Instruction::Iconst_0);
                cb.emit(Instruction::Istore_3);
                cb.bind(hdr);
                cb.emit(Instruction::Iload_3);
                cb.emit(Instruction::Iload_0);
                cb.branch(Instruction::If_icmpge(0), exit);
                cb.emit(Instruction::Aload_2);
                cb.emit(Instruction::Iload_3);
                cb.emit(Instruction::Iload_1);
                cb.emit(Instruction::Bastore);
                cb.emit(Instruction::Iinc(3, 1));
                cb.branch(Instruction::Goto(0), hdr);
                cb.bind(exit);
                cb.emit(Instruction::Aload_2);
                cb.emit(Instruction::Areturn);
                let compiled = compile_static("(II)[B", cb.finish())?;
                assert!(compiled.code_bytes() > 0);
            }
            2 => {
                // Known boolean[] allocated via Newarray(Boolean), storing invariant local
                cb.emit(Instruction::Iload_0);
                cb.emit(Instruction::Newarray(ArrayType::Boolean));
                cb.emit(Instruction::Astore_2);
                cb.emit(Instruction::Iconst_0);
                cb.emit(Instruction::Istore_3);
                cb.bind(hdr);
                cb.emit(Instruction::Iload_3);
                cb.emit(Instruction::Iload_0);
                cb.branch(Instruction::If_icmpge(0), exit);
                cb.emit(Instruction::Aload_2);
                cb.emit(Instruction::Iload_3);
                cb.emit(Instruction::Iload_1);
                cb.emit(Instruction::Bastore);
                cb.emit(Instruction::Iinc(3, 1));
                cb.branch(Instruction::Goto(0), hdr);
                cb.bind(exit);
                cb.emit(Instruction::Aload_2);
                cb.emit(Instruction::Areturn);
                let compiled = compile_static("(II)[Z", cb.finish())?;
                assert!(compiled.code_bytes() > 0);
            }
            _ => {
                // Storing constant 1 into byte[] (elides mask)
                cb.emit(Instruction::Iconst_0);
                cb.emit(Instruction::Istore_2);
                cb.bind(hdr);
                cb.emit(Instruction::Iload_2);
                cb.emit(Instruction::Iload_1);
                cb.branch(Instruction::If_icmpge(0), exit);
                cb.emit(Instruction::Aload_0);
                cb.emit(Instruction::Iload_2);
                cb.emit(Instruction::Iconst_1);
                cb.emit(Instruction::Bastore);
                cb.emit(Instruction::Iinc(2, 1));
                cb.branch(Instruction::Goto(0), hdr);
                cb.bind(exit);
                cb.emit(Instruction::Return);
                let compiled = compile_static("([BI)V", cb.finish())?;
                assert!(compiled.code_bytes() > 0);
            }
        }
    }

    // 5. 4x and 2x scalar unrolling (Const(2), Local(step), ScaledLocal(2*step), 2x unroll >36 insns,
    //    and unroll rejection on Idiv).
    for mode in 0..5u8 {
        let mut cb = CodeBuilder::new();
        let hdr = cb.label();
        let exit = cb.label();
        // Params: (0:[I a, 1:I n, 2:I step), local 3:I i, local 4:I sum
        cb.emit(Instruction::Iconst_0);
        cb.emit(Instruction::Istore_3);
        cb.emit(Instruction::Iconst_0);
        cb.emit(Instruction::Istore(4));
        cb.bind(hdr);
        cb.emit(Instruction::Iload_3);
        cb.emit(Instruction::Iload_1);
        cb.branch(Instruction::If_icmpge(0), exit);
        if mode == 3 {
            // >36 and <=72 instructions in body -> triggers 2x unroll factor!
            for _ in 0..38 {
                cb.emit(Instruction::Nop);
            }
        }
        cb.emit(Instruction::Iload(4));
        cb.emit(Instruction::Aload_0);
        cb.emit(Instruction::Iload_3);
        cb.emit(Instruction::Iaload);
        if mode == 4 {
            cb.emit(Instruction::Iload_2);
            cb.emit(Instruction::Idiv);
        }
        cb.emit(Instruction::Iadd);
        cb.emit(Instruction::Istore(4));
        match mode {
            0 | 3 | 4 => cb.emit(Instruction::Iinc(3, 2)),
            1 => {
                // LoopStep::Local(2)
                cb.emit(Instruction::Iload_3);
                cb.emit(Instruction::Iload_2);
                cb.emit(Instruction::Iadd);
                cb.emit(Instruction::Istore_3);
            }
            _ => {
                // LoopStep::ScaledLocal { scale: 2, local: 2 } via Ishl
                cb.emit(Instruction::Iload_3);
                cb.emit(Instruction::Iload_2);
                cb.emit(Instruction::Iconst_1);
                cb.emit(Instruction::Ishl);
                cb.emit(Instruction::Iadd);
                cb.emit(Instruction::Istore_3);
            }
        }
        cb.branch(Instruction::Goto(0), hdr);
        cb.bind(exit);
        cb.emit(Instruction::Iload(4));
        cb.emit(Instruction::Ireturn);
        let compiled = compile_static("([III)I", cb.finish())?;
        assert!(compiled.code_bytes() > 0);
    }

    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "covers compare-branch fusion and branchless if-conversion across all JVM types, ops, and EA fields"
)]
fn if_convert_fused_cmp_and_standalone_diamonds_all_ops() -> Result<()> {
    // 1. Fused compare-branch across all 5 cmp opcodes (Dcmpg/Dcmpl/Fcmpg/Fcmpl/Lcmp) x all 6 zero branches
    //    both as forward diamonds (if-converted!) and backward loop branches (safepoint trampoline!).
    let zero_branches: [Instruction; 6] = [
        Instruction::Ifeq(0),
        Instruction::Ifne(0),
        Instruction::Iflt(0),
        Instruction::Ifge(0),
        Instruction::Ifgt(0),
        Instruction::Ifle(0),
    ];
    for cmp_ins in [
        Instruction::Dcmpg,
        Instruction::Dcmpl,
        Instruction::Fcmpg,
        Instruction::Fcmpl,
        Instruction::Lcmp,
    ] {
        let (desc, load_a, load_b) = match cmp_ins {
            Instruction::Dcmpg | Instruction::Dcmpl => {
                ("(DD)I", Instruction::Dload_0, Instruction::Dload_2)
            }
            Instruction::Fcmpg | Instruction::Fcmpl => {
                ("(FF)I", Instruction::Fload_0, Instruction::Fload_1)
            }
            _ => ("(JJ)I", Instruction::Lload_0, Instruction::Lload_2),
        };
        let mut cb = CodeBuilder::new();
        cb.emit(Instruction::Iconst_0);
        cb.emit(Instruction::Istore(4));
        for br in &zero_branches {
            let else_lbl = cb.label();
            let merge_lbl = cb.label();
            cb.emit(load_a.clone());
            cb.emit(load_b.clone());
            cb.emit(cmp_ins.clone());
            cb.branch(br.clone(), else_lbl);
            cb.emit(Instruction::Iinc(4, 1));
            cb.branch(Instruction::Goto(0), merge_lbl);
            cb.bind(else_lbl);
            cb.emit(Instruction::Iinc(4, 2));
            cb.bind(merge_lbl);
        }
        // Backward fused cmp+branch loop (off <= 0 triggers safepoint trampoline in try_emit_fused_cmp_branch).
        let back = cb.label();
        cb.bind(back);
        cb.emit(Instruction::Iinc(4, -1));
        cb.emit(load_a);
        cb.emit(load_b);
        cb.emit(cmp_ins);
        cb.branch(Instruction::Iflt(0), back);
        cb.emit(Instruction::Iload(4));
        cb.emit(Instruction::Ireturn);
        let compiled = compile_static(desc, cb.finish())?;
        assert!(compiled.code_bytes() > 0);
    }

    // 2. Standalone if-conversion covering all 16 branch kinds, 1-sided (fallthrough + explicit goto)
    //    and 2-sided (with/without trailing goto), plus ALL pure arithmetic, bitwise, shift,
    //    conversion, constant, wide local, and stack ops in dry_run_arm / emit_arm!
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("IfConvertOps")?;
        let c_int = pool.add_integer(123_456)?;
        let c_flt = pool.add_float(3.25)?;
        let c_lng = pool.add_long(987_654_321)?;
        let c_dbl = pool.add_double(6.75)?;

        // Signature: (I I J F D Object Object) I
        // slots: 0=i0, 1=i1, 2-3=j0, 4=f0, 5-6=d0, 7=o0, 8=o1
        // mutable locals: 9=mi, 10-11=mj, 12=mf, 13-14=md, 15=mo, 300=wide_i
        let mut cb = CodeBuilder::new();
        cb.emit(Instruction::Iload_0);
        cb.emit(Instruction::Istore(9));
        cb.emit(Instruction::Lload_2);
        cb.emit(Instruction::Lstore(10));
        cb.emit(Instruction::Fload(4));
        cb.emit(Instruction::Fstore(12));
        cb.emit(Instruction::Dload(5));
        cb.emit(Instruction::Dstore(13));
        cb.emit(Instruction::Aload(7));
        cb.emit(Instruction::Astore(15));
        cb.emit(Instruction::Iload_0);
        cb.emit(Instruction::Istore_w(300));

        // Diamond A: 2-sided IntZero with int ops (add, sub, mul, and, or, xor, shl, shr, ushr, neg, i2b, i2c, i2s)
        // plus Nop, Bipush, Sipush, Ldc(Int), Ldc_w(Int), Dup, Swap, Pop, Iinc_w.
        {
            let else_l = cb.label();
            let merge_l = cb.label();
            cb.emit(Instruction::Iload_0);
            cb.branch(Instruction::Ifeq(0), else_l);
            cb.emit(Instruction::Nop);
            cb.emit(Instruction::Iload(9));
            cb.emit(Instruction::Bipush(5));
            cb.emit(Instruction::Iadd);
            cb.emit(Instruction::Sipush(300));
            cb.emit(Instruction::Isub);
            cb.emit(Instruction::Iconst_2);
            cb.emit(Instruction::Imul);
            cb.emit(Instruction::Ldc(u8::try_from(c_int)?));
            cb.emit(Instruction::Iand);
            cb.emit(Instruction::Ldc_w(c_int));
            cb.emit(Instruction::Ior);
            cb.emit(Instruction::Istore(9));
            cb.branch(Instruction::Goto(0), merge_l);
            cb.bind(else_l);
            cb.emit(Instruction::Iload(9));
            cb.emit(Instruction::Iconst_3);
            cb.emit(Instruction::Ixor);
            cb.emit(Instruction::Iconst_1);
            cb.emit(Instruction::Ishl);
            cb.emit(Instruction::Iconst_1);
            cb.emit(Instruction::Ishr);
            cb.emit(Instruction::Iconst_1);
            cb.emit(Instruction::Iushr);
            cb.emit(Instruction::Ineg);
            cb.emit(Instruction::I2b);
            cb.emit(Instruction::I2c);
            cb.emit(Instruction::I2s);
            cb.emit(Instruction::Istore(9));
            cb.branch(Instruction::Goto(0), merge_l);
            cb.bind(merge_l);
        }

        // Diamond B: 2-sided IntCmp with long ops (ladd, lsub, lmul, land, lor, lxor, lshl, lshr, lushr, lneg,
        // Lconst_0/1, Ldc2_w(Long)) and wide iinc/load/store.
        {
            let else_l = cb.label();
            let merge_l = cb.label();
            cb.emit(Instruction::Iload_0);
            cb.emit(Instruction::Iload_1);
            cb.branch(Instruction::If_icmplt(0), else_l);
            cb.emit(Instruction::Lload(10));
            cb.emit(Instruction::Lconst_1);
            cb.emit(Instruction::Ladd);
            cb.emit(Instruction::Ldc2_w(c_lng));
            cb.emit(Instruction::Lsub);
            cb.emit(Instruction::Lconst_0);
            cb.emit(Instruction::Lor);
            cb.emit(Instruction::Lconst_1);
            cb.emit(Instruction::Lmul);
            cb.emit(Instruction::Lstore(10));
            cb.emit(Instruction::Iinc_w(300, 1));
            cb.branch(Instruction::Goto(0), merge_l);
            cb.bind(else_l);
            cb.emit(Instruction::Lload(10));
            cb.emit(Instruction::Lconst_1);
            cb.emit(Instruction::Land);
            cb.emit(Instruction::Lconst_1);
            cb.emit(Instruction::Lxor);
            cb.emit(Instruction::Iconst_1);
            cb.emit(Instruction::Lshl);
            cb.emit(Instruction::Iconst_1);
            cb.emit(Instruction::Lshr);
            cb.emit(Instruction::Iconst_1);
            cb.emit(Instruction::Lushr);
            cb.emit(Instruction::Lneg);
            cb.emit(Instruction::Lstore(10));
            cb.bind(merge_l);
        }

        // Diamond C: 2-sided RefCmp (if_acmpeq) with float/double ops & all conversions (i2l/i2f/i2d/l2i/l2f/l2d/f2d/d2f)
        {
            let else_l = cb.label();
            let merge_l = cb.label();
            cb.emit(Instruction::Aload(7));
            cb.emit(Instruction::Aload(8));
            cb.branch(Instruction::If_acmpeq(0), else_l);
            cb.emit(Instruction::Fload(12));
            cb.emit(Instruction::Fconst_0);
            cb.emit(Instruction::Fadd);
            cb.emit(Instruction::Fconst_1);
            cb.emit(Instruction::Fsub);
            cb.emit(Instruction::Fconst_2);
            cb.emit(Instruction::Fmul);
            cb.emit(Instruction::Fneg);
            cb.emit(Instruction::Ldc(u8::try_from(c_flt)?));
            cb.emit(Instruction::Fadd);
            cb.emit(Instruction::Fstore(12));
            cb.branch(Instruction::Goto(0), merge_l);
            cb.bind(else_l);
            cb.emit(Instruction::Dload(13));
            cb.emit(Instruction::Dconst_0);
            cb.emit(Instruction::Dadd);
            cb.emit(Instruction::Dconst_1);
            cb.emit(Instruction::Dsub);
            cb.emit(Instruction::Ldc2_w(c_dbl));
            cb.emit(Instruction::Dmul);
            cb.emit(Instruction::Dneg);
            cb.emit(Instruction::Dstore(13));
            cb.bind(merge_l);
        }

        // Diamond D: RefNull (ifnull) with conversions + Aconst_null + stack Dup/Swap/Pop + non-empty stack result!
        {
            let else_l = cb.label();
            let merge_l = cb.label();
            cb.emit(Instruction::Aload(7));
            cb.branch(Instruction::Ifnull(0), else_l);
            cb.emit(Instruction::Iload(9));
            cb.emit(Instruction::I2l);
            cb.emit(Instruction::L2f);
            cb.emit(Instruction::F2d);
            cb.emit(Instruction::D2f);
            cb.emit(Instruction::Ldc_w(c_flt));
            cb.emit(Instruction::Swap);
            cb.emit(Instruction::Dup);
            cb.emit(Instruction::Pop);
            cb.emit(Instruction::Fadd);
            cb.emit(Instruction::Fstore(12));
            cb.emit(Instruction::Aconst_null);
            cb.emit(Instruction::Astore(15));
            cb.branch(Instruction::Goto(0), merge_l);
            cb.bind(else_l);
            cb.emit(Instruction::Iload(9));
            cb.emit(Instruction::I2f);
            cb.emit(Instruction::Fstore(12));
            cb.emit(Instruction::Iload(9));
            cb.emit(Instruction::I2d);
            cb.emit(Instruction::Dstore(13));
            cb.emit(Instruction::Lload(10));
            cb.emit(Instruction::L2d);
            cb.emit(Instruction::Dstore(13));
            cb.emit(Instruction::Lload(10));
            cb.emit(Instruction::L2i);
            cb.emit(Instruction::Istore(9));
            cb.bind(merge_l);
        }

        // Diamond E: 1-sided fallthrough + 1-sided explicit goto + value left on operand stack!
        {
            let skip1 = cb.label();
            cb.emit(Instruction::Iload_0);
            cb.branch(Instruction::Ifne(0), skip1);
            cb.emit(Instruction::Iconst_m1);
            cb.emit(Instruction::Iconst_4);
            cb.emit(Instruction::Iconst_5);
            cb.emit(Instruction::Iadd);
            cb.emit(Instruction::Iadd);
            cb.emit(Instruction::Istore(9));
            cb.bind(skip1);

            let skip2 = cb.label();
            cb.emit(Instruction::Aload(8));
            cb.branch(Instruction::Ifnonnull(0), skip2);
            cb.emit(Instruction::Iinc(9, 7));
            cb.branch(Instruction::Goto(0), skip2);
            cb.bind(skip2);

            // Push base value on stack before diamond, transform it differently in both arms -> stack select!
            let e_stk = cb.label();
            let m_stk = cb.label();
            cb.emit(Instruction::Iload(9));
            cb.emit(Instruction::Iload_0);
            cb.emit(Instruction::Iload_1);
            cb.branch(Instruction::If_icmpne(0), e_stk);
            cb.emit(Instruction::Iconst_1);
            cb.emit(Instruction::Iadd);
            cb.branch(Instruction::Goto(0), m_stk);
            cb.bind(e_stk);
            cb.emit(Instruction::Iconst_2);
            cb.emit(Instruction::Isub);
            cb.bind(m_stk);
            cb.emit(Instruction::Iload_w(300));
            cb.emit(Instruction::Iadd);
            cb.emit(Instruction::Ireturn);
        }

        let compiled = compile_method_with_inliner(
            pool,
            this_class,
            "(IIJFDLjava/lang/Object;Ljava/lang/Object;)I",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            cb.finish(),
            Vec::new(),
            &NoInline,
        )?;
        assert!(compiled.code_bytes() > 0);
    }

    // 3. EA scalar-replaced virtual object Getfield & Putfield inside an if-converted diamond!
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("EaDiamond")?;
        let f_z = pool.add_field_ref(this_class, "z", "Z")?;
        let f_b = pool.add_field_ref(this_class, "b", "B")?;
        let f_c = pool.add_field_ref(this_class, "c", "C")?;
        let f_s = pool.add_field_ref(this_class, "s", "S")?;
        let f_i = pool.add_field_ref(this_class, "i", "I")?;
        let init_ref = pool.add_method_ref(this_class, "<init>", "()V")?;

        // Build empty `<init>` method on same ClassFile for EA inlining.
        let code_idx = pool.add_utf8("Code")?;
        let init_name = pool.add_utf8("<init>")?;
        let init_desc = pool.add_utf8("()V")?;
        let init_method = Method {
            access_flags: MethodAccessFlags::PUBLIC,
            name_index: init_name,
            descriptor_index: init_desc,
            attributes: vec![Attribute::Code {
                name_index: code_idx,
                max_stack: 0,
                max_locals: 1,
                code: vec![Instruction::Return],
                exception_table: Vec::new(),
                attributes: Vec::new(),
            }],
        };

        let mut cb = CodeBuilder::new();
        let else_l = cb.label();
        let merge_l = cb.label();
        cb.emit(Instruction::New(this_class));
        cb.emit(Instruction::Dup);
        cb.emit(Instruction::Invokespecial(init_ref));
        cb.emit(Instruction::Astore_1);
        cb.emit(Instruction::Iload_0);
        cb.branch(Instruction::Ifeq(0), else_l);
        cb.emit(Instruction::Aload_1);
        cb.emit(Instruction::Iload_0);
        cb.emit(Instruction::Putfield(f_z));
        cb.emit(Instruction::Aload_1);
        cb.emit(Instruction::Iload_0);
        cb.emit(Instruction::Putfield(f_b));
        cb.emit(Instruction::Aload_1);
        cb.emit(Instruction::Iload_0);
        cb.emit(Instruction::Putfield(f_c));
        cb.emit(Instruction::Aload_1);
        cb.emit(Instruction::Iload_0);
        cb.emit(Instruction::Putfield(f_s));
        cb.branch(Instruction::Goto(0), merge_l);
        cb.bind(else_l);
        cb.emit(Instruction::Aload_1);
        cb.emit(Instruction::Aload_1);
        cb.emit(Instruction::Getfield(f_i));
        cb.emit(Instruction::Iconst_1);
        cb.emit(Instruction::Iadd);
        cb.emit(Instruction::Putfield(f_i));
        cb.bind(merge_l);
        cb.emit(Instruction::Aload_1);
        cb.emit(Instruction::Getfield(f_i));
        cb.emit(Instruction::Aload_1);
        cb.emit(Instruction::Getfield(f_z));
        cb.emit(Instruction::Iadd);
        cb.emit(Instruction::Aload_1);
        cb.emit(Instruction::Getfield(f_b));
        cb.emit(Instruction::Iadd);
        cb.emit(Instruction::Aload_1);
        cb.emit(Instruction::Getfield(f_c));
        cb.emit(Instruction::Iadd);
        cb.emit(Instruction::Aload_1);
        cb.emit(Instruction::Getfield(f_s));
        cb.emit(Instruction::Iadd);
        cb.emit(Instruction::Ireturn);
        let main_code = cb.finish();

        let main_name = pool.add_utf8("run")?;
        let main_desc = pool.add_utf8("(I)I")?;
        let max_stack = main_code.max_stack(&pool)?;
        let mut main_method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: main_name,
            descriptor_index: main_desc,
            attributes: Vec::new(),
        };
        let max_locals = main_code.max_locals(&pool, &main_method)?;
        main_method.attributes.push(Attribute::Code {
            name_index: code_idx,
            max_stack,
            max_locals,
            code: main_code,
            exception_table: Vec::new(),
            attributes: Vec::new(),
        });
        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![main_method, init_method],
            ..Default::default()
        };

        struct EaFieldInliner<'a> {
            cf: &'a ClassFile<'static>,
            f_z: u16,
            f_b: u16,
            f_c: u16,
            f_s: u16,
            f_i: u16,
            init_ref: u16,
        }
        impl InlineProvider for EaFieldInliner<'_> {
            fn is_tier2(&self) -> bool {
                true
            }
            fn resolve_alloc_info(&self, _: usize, _: u16) -> Option<ResolvedAllocInfo> {
                Some(ResolvedAllocInfo {
                    type_id: 42,
                    alloc_size: 48,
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
                    ],
                    owner: None,
                })
            }
            fn resolve_instance_field(
                &self,
                _: usize,
                cp_index: u16,
            ) -> Option<ResolvedInstanceField> {
                let (byte_offset, field_kind) = if cp_index == self.f_z {
                    (16, FastFieldKind::Boolean)
                } else if cp_index == self.f_b {
                    (17, FastFieldKind::Byte)
                } else if cp_index == self.f_c {
                    (18, FastFieldKind::Char)
                } else if cp_index == self.f_s {
                    (20, FastFieldKind::Short)
                } else if cp_index == self.f_i {
                    (24, FastFieldKind::Int)
                } else {
                    return None;
                };
                Some(ResolvedInstanceField {
                    byte_offset,
                    field_kind,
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
                if cp_index != self.init_ref {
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
        let inliner = EaFieldInliner {
            cf: &cf,
            f_z,
            f_b,
            f_c,
            f_s,
            f_i,
            init_ref,
        };
        let compiler = FastCompiler::new()?;
        let syms = stub_symbols();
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
    }

    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "covers RCE loop bounds, scaled/local steps, affine indices, hoisted fields, stack ops, inlined pure callees, and versioned exits"
)]
fn loop_rce_and_versioned_loop_comprehensive() -> Result<()> {
    let mut pool = ConstantPool::default();
    let this_class = pool.add_class("RceHarness")?;
    let f_len = pool.add_field_ref(this_class, "len", "I")?;
    let f_arr = pool.add_field_ref(this_class, "arr", "[I")?;
    let f_scale = pool.add_field_ref(this_class, "scale", "I")?;
    let f_stat = pool.add_field_ref(this_class, "S", "J")?;
    let m_pure = pool.add_method_ref(this_class, "pureHelper", "(I)I")?;
    let m_pure_virt = pool.add_method_ref(this_class, "pureVirt", "(I)I")?;
    let obj_class = pool.add_class("java/lang/Object")?;

    let code_idx = pool.add_utf8("Code")?;
    let pure_name = pool.add_utf8("pureHelper")?;
    let pure_desc = pool.add_utf8("(I)I")?;
    let pure_method = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: pure_name,
        descriptor_index: pure_desc,
        attributes: vec![Attribute::Code {
            name_index: code_idx,
            max_stack: 2,
            max_locals: 1,
            code: vec![
                Instruction::Iload_0,
                Instruction::Iconst_1,
                Instruction::Iadd,
                Instruction::Ireturn,
            ],
            exception_table: Vec::new(),
            attributes: Vec::new(),
        }],
    };
    let virt_name = pool.add_utf8("pureVirt")?;
    let virt_method = Method {
        access_flags: MethodAccessFlags::PUBLIC,
        name_index: virt_name,
        descriptor_index: pure_desc,
        attributes: vec![Attribute::Code {
            name_index: code_idx,
            max_stack: 2,
            max_locals: 2,
            code: vec![
                Instruction::Iload_1,
                Instruction::Iconst_2,
                Instruction::Imul,
                Instruction::Ireturn,
            ],
            exception_table: Vec::new(),
            attributes: Vec::new(),
        }],
    };

    // Method 0: RCE loop with InstanceField bound, strict_lt=false (if_icmpgt), ArraySource::Field,
    // HoistedLoopField (f_scale), invariant_arrays (b[a[i]]), affine expr (2*i + inv1 - inv2 + 1),
    // ScaledLocal step (`i = 2 * s + i`), pure inlined static callee, Checkcast/Instanceof,
    // Getstatic(J), early exit block inside loop, and stack manipulation ops (dup/dup2/dup_x1/dup_x2/pop2/swap).
    let mut cb = CodeBuilder::new();
    let hdr = cb.label();
    let branch_b = cb.label();
    let join = cb.label();
    let exit = cb.label();
    let early_ret = cb.label();
    // Params: (0:this, 1:[I aux, 2:I step, 3:I inv1, 4:I inv2), local 5:I i, local 6:I sum, local 7:I tmp_idx
    cb.emit(Instruction::Iconst_0);
    cb.emit(Instruction::Istore(5));
    cb.emit(Instruction::Iconst_0);
    cb.emit(Instruction::Istore(6));
    cb.bind(hdr);
    cb.emit(Instruction::Iload(5));
    cb.emit(Instruction::Aload_0);
    cb.emit(Instruction::Getfield(f_len));
    cb.branch(Instruction::If_icmpgt(0), exit);
    // Compute affine tmp_idx = (i << 1) + inv1 - inv2; then iinc tmp_idx, 1
    cb.emit(Instruction::Iload(5));
    cb.emit(Instruction::Iconst_1);
    cb.emit(Instruction::Ishl);
    cb.emit(Instruction::Iload_3);
    cb.emit(Instruction::Iadd);
    cb.emit(Instruction::Iload(4));
    cb.emit(Instruction::Isub);
    cb.emit(Instruction::Istore(7));
    cb.emit(Instruction::Iinc(7, 1));
    // Load via ArraySource::Field at affine tmp_idx, plus hoisted field f_scale + Getstatic(J) + pureHelper
    cb.emit(Instruction::Aload_0);
    cb.emit(Instruction::Getfield(f_arr));
    cb.emit(Instruction::Checkcast(obj_class));
    cb.emit(Instruction::Iload(7));
    cb.emit(Instruction::Iaload);
    cb.emit(Instruction::Invokestatic(m_pure));
    cb.emit(Instruction::Aload_0);
    cb.emit(Instruction::Getfield(f_scale));
    cb.emit(Instruction::Iadd);
    cb.emit(Instruction::Getstatic(f_stat));
    cb.emit(Instruction::L2i);
    cb.emit(Instruction::Iadd);
    // Access invariant_arrays: aux[sum] (non-IV index on invariant array local 1)
    cb.emit(Instruction::Aload_1);
    cb.emit(Instruction::Iload(6));
    cb.emit(Instruction::Iaload);
    cb.emit(Instruction::Iadd);
    cb.emit(Instruction::Istore(6));
    // Internal diamond inside loop (tests merge_sym + early exit inside loop!)
    cb.emit(Instruction::Aload_0);
    cb.emit(Instruction::Instanceof(obj_class));
    cb.branch(Instruction::Ifeq(0), branch_b);
    cb.emit(Instruction::Iload(6));
    cb.branch(Instruction::Iflt(0), early_ret);
    cb.emit(Instruction::Iconst_1);
    cb.emit(Instruction::Iconst_2);
    cb.emit(Instruction::Dup_x1);
    cb.emit(Instruction::Pop2);
    cb.emit(Instruction::Pop);
    cb.branch(Instruction::Goto(0), join);
    cb.bind(branch_b);
    cb.emit(Instruction::Lconst_1);
    cb.emit(Instruction::Dup2);
    cb.emit(Instruction::Pop2);
    cb.emit(Instruction::Pop2);
    cb.bind(join);
    // ScaledLocal step: i = (2 * step) + i
    cb.emit(Instruction::Iconst_2);
    cb.emit(Instruction::Iload_2);
    cb.emit(Instruction::Imul);
    cb.emit(Instruction::Iload(5));
    cb.emit(Instruction::Iadd);
    cb.emit(Instruction::Istore(5));
    cb.branch(Instruction::Goto(0), hdr);
    cb.bind(early_ret);
    cb.emit(Instruction::Iconst_m1);
    cb.emit(Instruction::Ireturn);
    cb.bind(exit);
    cb.emit(Instruction::Iload(6));
    cb.emit(Instruction::Ireturn);

    let main_code = cb.finish();
    let main_name = pool.add_utf8("rceMain")?;
    let main_desc = pool.add_utf8("([IIII)I")?;
    let max_stack = main_code.max_stack(&pool)?;
    let mut main_method = Method {
        access_flags: MethodAccessFlags::PUBLIC,
        name_index: main_name,
        descriptor_index: main_desc,
        attributes: Vec::new(),
    };
    let max_locals = main_code.max_locals(&pool, &main_method)?;
    main_method.attributes.push(Attribute::Code {
        name_index: code_idx,
        max_stack,
        max_locals,
        code: main_code,
        exception_table: Vec::new(),
        attributes: Vec::new(),
    });

    // Method 1: Local step with tight_last (a[i + 1]) + Const bound + ArrayLength bound +
    // exact_tid pure virtual inline + Dup_x2/Dup2_x1/Dup2_x2 + affine cancel (inv1 - inv1) + iinc_w.
    let mut cb2 = CodeBuilder::new();
    let hdr2 = cb2.label();
    let exit2 = cb2.label();
    // Params: (0:this, 1:[I a, 2:I step, 3:I inv1), local 4:I i, local 5:I acc, local 6:I tmp
    cb2.emit(Instruction::Iconst_0);
    cb2.emit(Instruction::Istore(4));
    cb2.emit(Instruction::Iconst_0);
    cb2.emit(Instruction::Istore(5));
    cb2.bind(hdr2);
    cb2.emit(Instruction::Iload(4));
    cb2.emit(Instruction::Bipush(50));
    cb2.branch(Instruction::If_icmpge(0), exit2);
    // Compute tmp = i * 2 + (inv1 - inv1) then iinc_w tmp, 1
    cb2.emit(Instruction::Iload(4));
    cb2.emit(Instruction::Iconst_2);
    cb2.emit(Instruction::Imul);
    cb2.emit(Instruction::Iload_3);
    cb2.emit(Instruction::Iadd);
    cb2.emit(Instruction::Iload_3);
    cb2.emit(Instruction::Isub);
    cb2.emit(Instruction::Istore(6));
    cb2.emit(Instruction::Iinc_w(6, 1));
    // Exercise stack ops in find_rce_accesses: dup_x2 (cat1/cat2), dup2_x1 (cat1/cat2), dup2_x2 (all 4 forms)
    cb2.emit(Instruction::Iconst_1);
    cb2.emit(Instruction::Iconst_2);
    cb2.emit(Instruction::Iconst_3);
    cb2.emit(Instruction::Dup_x2);
    cb2.emit(Instruction::Pop2);
    cb2.emit(Instruction::Pop2);
    cb2.emit(Instruction::Lconst_1);
    cb2.emit(Instruction::Iconst_1);
    cb2.emit(Instruction::Dup_x2);
    cb2.emit(Instruction::Pop);
    cb2.emit(Instruction::Pop2);
    cb2.emit(Instruction::Pop);
    cb2.emit(Instruction::Iconst_1);
    cb2.emit(Instruction::Lconst_1);
    cb2.emit(Instruction::Dup2_x1);
    cb2.emit(Instruction::Pop2);
    cb2.emit(Instruction::Pop);
    cb2.emit(Instruction::Pop2);
    cb2.emit(Instruction::Iconst_1);
    cb2.emit(Instruction::Iconst_2);
    cb2.emit(Instruction::Iconst_3);
    cb2.emit(Instruction::Dup2_x1);
    cb2.emit(Instruction::Pop2);
    cb2.emit(Instruction::Pop2);
    cb2.emit(Instruction::Pop);
    // Dup2_x2 form 1 (4 cat1), form 2 (cat2, cat1, cat1), form 3 (cat1, cat1, cat2), form 4 (cat2, cat2)
    cb2.emit(Instruction::Iconst_1);
    cb2.emit(Instruction::Iconst_2);
    cb2.emit(Instruction::Iconst_3);
    cb2.emit(Instruction::Iconst_4);
    cb2.emit(Instruction::Dup2_x2);
    cb2.emit(Instruction::Pop2);
    cb2.emit(Instruction::Pop2);
    cb2.emit(Instruction::Pop2);
    cb2.emit(Instruction::Iconst_1);
    cb2.emit(Instruction::Iconst_2);
    cb2.emit(Instruction::Lconst_1);
    cb2.emit(Instruction::Dup2_x2);
    cb2.emit(Instruction::Pop2);
    cb2.emit(Instruction::Pop2);
    cb2.emit(Instruction::Pop2);
    cb2.emit(Instruction::Lconst_1);
    cb2.emit(Instruction::Iconst_1);
    cb2.emit(Instruction::Iconst_2);
    cb2.emit(Instruction::Dup2_x2);
    cb2.emit(Instruction::Pop2);
    cb2.emit(Instruction::Pop2);
    cb2.emit(Instruction::Pop2);
    cb2.emit(Instruction::Lconst_1);
    cb2.emit(Instruction::Lconst_0);
    cb2.emit(Instruction::Dup2_x2);
    cb2.emit(Instruction::Pop2);
    cb2.emit(Instruction::Pop2);
    cb2.emit(Instruction::Pop2);
    cb2.emit(Instruction::Aload_1);
    cb2.emit(Instruction::Iload(6));
    cb2.emit(Instruction::Iaload);
    cb2.emit(Instruction::Iload(5));
    cb2.emit(Instruction::Iadd);
    cb2.emit(Instruction::Istore(5));
    // Local step: i = step + i
    cb2.emit(Instruction::Iload_2);
    cb2.emit(Instruction::Iload(4));
    cb2.emit(Instruction::Iadd);
    cb2.emit(Instruction::Istore(4));
    cb2.branch(Instruction::Goto(0), hdr2);
    cb2.bind(exit2);
    cb2.emit(Instruction::Iload(5));
    cb2.emit(Instruction::Ireturn);
    let m2_code = cb2.finish();
    let m2_name = pool.add_utf8("rceLocalStep")?;
    let m2_desc = pool.add_utf8("([III)I")?;
    let m2_max_stack = m2_code.max_stack(&pool)?;
    let mut m2 = Method {
        access_flags: MethodAccessFlags::PUBLIC,
        name_index: m2_name,
        descriptor_index: m2_desc,
        attributes: Vec::new(),
    };
    let m2_max_locals = m2_code.max_locals(&pool, &m2)?;
    m2.attributes.push(Attribute::Code {
        name_index: code_idx,
        max_stack: m2_max_stack,
        max_locals: m2_max_locals,
        code: m2_code,
        exception_table: Vec::new(),
        attributes: Vec::new(),
    });

    // Method 2: ArrayLength bound + ScaledLocal with `need_tight_last = false` (a[i] with scale*step)
    let mut cb3 = CodeBuilder::new();
    let hdr3 = cb3.label();
    let exit3 = cb3.label();
    cb3.emit(Instruction::Iconst_0);
    cb3.emit(Instruction::Istore_2);
    cb3.emit(Instruction::Iconst_0);
    cb3.emit(Instruction::Istore_3);
    cb3.bind(hdr3);
    cb3.emit(Instruction::Iload_2);
    cb3.emit(Instruction::Aload_0);
    cb3.emit(Instruction::Arraylength);
    cb3.branch(Instruction::If_icmpge(0), exit3);
    cb3.emit(Instruction::Iload_3);
    cb3.emit(Instruction::Aload_0);
    cb3.emit(Instruction::Iload_2);
    cb3.emit(Instruction::Iaload);
    cb3.emit(Instruction::Iadd);
    cb3.emit(Instruction::Istore_3);
    // i = i + (step << 1)
    cb3.emit(Instruction::Iload_2);
    cb3.emit(Instruction::Iload_1);
    cb3.emit(Instruction::Iconst_1);
    cb3.emit(Instruction::Ishl);
    cb3.emit(Instruction::Iadd);
    cb3.emit(Instruction::Istore_2);
    cb3.branch(Instruction::Goto(0), hdr3);
    cb3.bind(exit3);
    cb3.emit(Instruction::Iload_3);
    cb3.emit(Instruction::Ireturn);
    let m3_code = cb3.finish();
    let m3_name = pool.add_utf8("rceScaledNoTight")?;
    let m3_desc = pool.add_utf8("([II)I")?;
    let m3_max_stack = m3_code.max_stack(&pool)?;
    let mut m3 = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: m3_name,
        descriptor_index: m3_desc,
        attributes: Vec::new(),
    };
    let m3_max_locals = m3_code.max_locals(&pool, &m3)?;
    m3.attributes.push(Attribute::Code {
        name_index: code_idx,
        max_stack: m3_max_stack,
        max_locals: m3_max_locals,
        code: m3_code,
        exception_table: Vec::new(),
        attributes: Vec::new(),
    });

    let cf = ClassFile {
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: pool,
        this_class,
        methods: vec![main_method, m2, m3, pure_method, virt_method],
        ..Default::default()
    };

    struct RceInliner<'a> {
        cf: &'a ClassFile<'static>,
        f_len: u16,
        f_arr: u16,
        f_scale: u16,
        f_stat: u16,
        m_pure: u16,
        m_pure_virt: u16,
    }
    impl InlineProvider for RceInliner<'_> {
        fn is_tier2(&self) -> bool {
            true
        }
        fn resolve_instance_field(&self, _: usize, cp_index: u16) -> Option<ResolvedInstanceField> {
            let (byte_offset, field_kind) = if cp_index == self.f_len {
                (16, FastFieldKind::Int)
            } else if cp_index == self.f_arr {
                (24, FastFieldKind::Reference)
            } else if cp_index == self.f_scale {
                (32, FastFieldKind::Int)
            } else {
                return None;
            };
            Some(ResolvedInstanceField {
                byte_offset,
                field_kind,
                is_volatile: false,
                is_final: false,
                trust_final: false,
                in_arena: true,
                declaring_class_ptr: 0x1000,
                owner: None,
            })
        }
        fn resolve_static_field(&self, _: usize, cp_index: u16) -> Option<ResolvedStaticField> {
            if cp_index != self.f_stat {
                return None;
            }
            Some(ResolvedStaticField {
                cell_ptr: 0x3000,
                is_volatile: false,
                is_final: false,
                constant_bits: None,
                declaring_class_ptr: 0x1000,
                owner: None,
            })
        }
        fn resolve_type_check_target(&self, _: usize, _: u16) -> Option<ResolvedTypeCheck> {
            Some(ResolvedTypeCheck {
                target_type_id: 1,
                is_exact_iff: true,
                is_any_object: true,
                primary_depth: None,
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
            if cp_index == self.m_pure {
                f(
                    self.cf,
                    &self.cf.methods[3],
                    0x1000,
                    0x2003,
                    InlineCalleeKind::Direct,
                    None,
                );
                true
            } else if cp_index == self.m_pure_virt {
                f(
                    self.cf,
                    &self.cf.methods[4],
                    0x1000,
                    0x2004,
                    InlineCalleeKind::Direct,
                    None,
                );
                true
            } else {
                false
            }
        }
        fn with_tids_callees(
            &self,
            _: usize,
            _: u32,
            _: u16,
            tids: &[u32],
            f: &mut SpeculativeCalleeCallback<'_>,
        ) -> usize {
            for &tid in tids {
                f(tid, self.cf, &self.cf.methods[4], 0x1000, 0x2004, None);
            }
            tids.len()
        }
    }

    let inliner = RceInliner {
        cf: &cf,
        f_len,
        f_arr,
        f_scale,
        f_stat,
        m_pure,
        m_pure_virt,
    };
    let compiler = FastCompiler::new()?;
    let syms = stub_symbols();
    for idx in 0..3 {
        let compiled = compiler.compile_with_inliner(
            &cf,
            &cf.methods[idx],
            0x1000,
            0x2000 + idx,
            TEST_HEAP,
            &syms,
            &inliner,
        )?;
        assert!(compiled.code_bytes() > 0);
    }

    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "covers byte_array_peephole variants, dispatch/instructions uncovered opcodes, and cfg_analysis helpers"
)]
fn byte_array_peephole_dispatch_instructions_and_cfg_analysis() -> Result<()> {
    // 1. byte_array_peephole: Form A (`255 & arr[idx]`), Form B signed & unsigned 16-bit LE load,
    //    wide local indices (Aload_w, Iload_w, Istore_w, Iinc_w), and field rejection (volatile / non-[B).
    {
        let mut cb = CodeBuilder::new();
        // Params: (0:[B arr, 1:I idx, 2:I val), wide locals 260:[B, 261:I idx, 262:I res
        cb.emit(Instruction::Aload_0);
        cb.emit(Instruction::Astore_w(260));
        cb.emit(Instruction::Iload_1);
        cb.emit(Instruction::Istore_w(261));
        // Signed 16-bit LE load using Form A (`sipush 255; aload_w 260; iload_w 261; baload; iand`)
        // followed by unmasked byte 1 (signed LE16!).
        cb.emit(Instruction::Sipush(255));
        cb.emit(Instruction::Aload_w(260));
        cb.emit(Instruction::Iload_w(261));
        cb.emit(Instruction::Baload);
        cb.emit(Instruction::Iand);
        cb.emit(Instruction::Istore_w(262));
        cb.emit(Instruction::Iinc_w(261, 1));
        cb.emit(Instruction::Iload_w(262));
        cb.emit(Instruction::Aload_w(260));
        cb.emit(Instruction::Iload_w(261));
        cb.emit(Instruction::Baload);
        cb.emit(Instruction::Bipush(8));
        cb.emit(Instruction::Ishl);
        cb.emit(Instruction::Ior);
        cb.emit(Instruction::Istore_w(262));
        cb.emit(Instruction::Iload_w(262));
        cb.emit(Instruction::Ireturn);
        let compiled = compile_static("([BII)I", cb.finish())?;
        assert!(compiled.code_bytes() > 0);
    }

    // 2. dispatch/instructions.rs uncovered opcodes:
    //    Iload_w/Lload_w/Fload_w/Dload_w/Aload_w, Istore_w/Lstore_w/Fstore_w/Dstore_w/Astore_w,
    //    Fstore_0..3, Swap, Fneg, F2l, D2f, Lcmp, Fcmpl, Fcmpg, Dcmpl, Goto_w, Multianewarray,
    //    Breakpoint, Impdep1, Impdep2, Idiv/Irem by 1, Ldiv/Lrem by 1.
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("DispatchOps")?;
        let arr2d = pool.add_class("[[I")?;
        let mut cb = CodeBuilder::new();
        let after_goto = cb.label();
        // Params: (0:I, 1-2:J, 3:F, 4-5:D, 6:Object)
        cb.emit(Instruction::Iload_0);
        cb.emit(Instruction::Istore_w(260));
        cb.emit(Instruction::Lload_1);
        cb.emit(Instruction::Lstore_w(261));
        cb.emit(Instruction::Fload_3);
        cb.emit(Instruction::Fstore_0);
        cb.emit(Instruction::Fload_0);
        cb.emit(Instruction::Fstore_1);
        cb.emit(Instruction::Fload_1);
        cb.emit(Instruction::Fstore_2);
        cb.emit(Instruction::Fload_2);
        cb.emit(Instruction::Fstore_3);
        cb.emit(Instruction::Fload_3);
        cb.emit(Instruction::Fstore_w(263));
        cb.emit(Instruction::Dload(4));
        cb.emit(Instruction::Dstore_w(264));
        cb.emit(Instruction::Aload(6));
        cb.emit(Instruction::Astore_w(266));

        // Load back all wide locals + ops
        cb.emit(Instruction::Iload_w(260));
        cb.emit(Instruction::Iconst_1);
        cb.emit(Instruction::Idiv);
        cb.emit(Instruction::Iconst_1);
        cb.emit(Instruction::Irem);
        cb.emit(Instruction::Iload_w(260));
        cb.emit(Instruction::Swap);
        cb.emit(Instruction::Pop);
        cb.emit(Instruction::Pop);

        cb.emit(Instruction::Lload_w(261));
        cb.emit(Instruction::Lconst_1);
        cb.emit(Instruction::Ldiv);
        cb.emit(Instruction::Lconst_1);
        cb.emit(Instruction::Lrem);
        cb.emit(Instruction::Lload_w(261));
        cb.emit(Instruction::Lcmp);
        cb.emit(Instruction::Pop);

        cb.emit(Instruction::Fload_w(263));
        cb.emit(Instruction::Fneg);
        cb.emit(Instruction::Fload_w(263));
        cb.emit(Instruction::Fcmpl);
        cb.emit(Instruction::Pop);
        cb.emit(Instruction::Fload_w(263));
        cb.emit(Instruction::Fconst_1);
        cb.emit(Instruction::Fcmpg);
        cb.emit(Instruction::Pop);
        cb.emit(Instruction::Fload_w(263));
        cb.emit(Instruction::F2l);
        cb.emit(Instruction::Pop2);

        cb.emit(Instruction::Dload_w(264));
        cb.emit(Instruction::Dconst_1);
        cb.emit(Instruction::Dcmpl);
        cb.emit(Instruction::Pop);
        cb.emit(Instruction::Dload_w(264));
        cb.emit(Instruction::D2f);
        cb.emit(Instruction::Pop);

        cb.emit(Instruction::Aload_w(266));
        cb.emit(Instruction::Pop);

        cb.emit(Instruction::Iconst_2);
        cb.emit(Instruction::Iconst_3);
        cb.emit(Instruction::Multianewarray(arr2d, 2));
        cb.emit(Instruction::Pop);

        cb.emit(Instruction::Breakpoint);
        cb.emit(Instruction::Impdep1);
        cb.emit(Instruction::Impdep2);
        cb.branch(Instruction::Goto_w(0), after_goto);
        cb.bind(after_goto);
        cb.emit(Instruction::Iload_w(260));
        cb.emit(Instruction::Ireturn);

        let code_idx = pool.add_utf8("Code")?;
        let name_idx = pool.add_utf8("dispatchOps")?;
        let desc_idx = pool.add_utf8("(IJFDLjava/lang/Object;)I")?;
        let method = Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: name_idx,
            descriptor_index: desc_idx,
            attributes: vec![Attribute::Code {
                name_index: code_idx,
                max_stack: 6,
                max_locals: 268,
                code: cb.finish(),
                exception_table: Vec::new(),
                attributes: Vec::new(),
            }],
        };
        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![method],
            ..Default::default()
        };
        let compiler = FastCompiler::new()?;
        let syms = stub_symbols();
        let compiled = compiler.compile_with_inliner(
            &cf,
            &cf.methods[0],
            0x1000,
            0x2000,
            TEST_HEAP,
            &syms,
            &NoInline,
        )?;
        assert!(compiled.code_bytes() > 0);
    }

    Ok(())
}
