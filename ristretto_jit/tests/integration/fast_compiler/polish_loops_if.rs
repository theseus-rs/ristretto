#![expect(
    clippy::items_after_statements,
    clippy::similar_names,
    clippy::too_many_lines,
    reason = "focused coverage integration tests for if_convert, loop_opt, loop_rce, versioned_loop, and byte_array_peephole"
)]

use super::{TEST_HEAP_ABI as TEST_HEAP, stub_symbols};
use ristretto_classfile::attributes::{
    ArrayType, Attribute, ExceptionTableEntry, Instruction, MaxLocals, MaxStack,
};
use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, Method, MethodAccessFlags};
use ristretto_jit::Result;
use ristretto_jit::fast::{
    FastCompiler, FastFieldKind, InlineCalleeCallback, InlineCalleeKind, InlineProvider,
    ResolvedAllocInfo, ResolvedFieldLayout, ResolvedInstanceField,
};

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
fn if_convert_all_loads_stores_conversions_stack_ops_and_ea_narrow_fields() -> Result<()> {
    let compiler = FastCompiler::new()?;
    let syms = stub_symbols();

    // 1. Float/Double/Long loads & stores (Fload_2/3/w, Dload_1/3/w, Lstore_3/w, Fstore_0..3/w,
    //    Dstore_0..3/w), Nop, Pop, Swap, Lsub, Lmul, Lxor, Lushr, I2f, L2f, I2d, L2d, F2d, D2f,
    //    else-only local writes (Long, Float, Ref), identical then/else local writes, and
    //    fused lcmp/fcmp with live Ref on operand stack + branch as block leader + constant folded!
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("IfConvPolish")?;

        // (a) Diamond with Fload_2/3/w, Fstore_0/1/2/3/w, I2f, D2f, F2d, Nop, Pop, Swap
        let mut cb = CodeBuilder::new();
        let els = cb.label();
        let mrg = cb.label();
        // Seed wide float/double/long slots so Fload_w/Dload_w/etc. are initialized
        cb.emit(Instruction::Fconst_1);
        cb.emit(Instruction::Fstore_w(10));
        cb.emit(Instruction::Dconst_1);
        cb.emit(Instruction::Dstore_w(12));
        cb.emit(Instruction::Lconst_1);
        cb.emit(Instruction::Lstore_w(14));
        cb.emit(Instruction::Iload_0);
        cb.branch(Instruction::Ifeq(0), els);
        // then arm
        cb.emit(Instruction::Nop);
        cb.emit(Instruction::Fload_2);
        cb.emit(Instruction::Fload_3);
        cb.emit(Instruction::Swap);
        cb.emit(Instruction::Pop);
        cb.emit(Instruction::Fload_w(10));
        cb.emit(Instruction::Fadd);
        cb.emit(Instruction::Fstore_2);
        cb.emit(Instruction::Fload_2);
        cb.emit(Instruction::Fstore_3);
        cb.emit(Instruction::Fload_3);
        cb.emit(Instruction::Fstore_w(10));
        cb.emit(Instruction::Iload_0);
        cb.emit(Instruction::I2f);
        cb.emit(Instruction::F2d);
        cb.emit(Instruction::Dstore_w(12));
        cb.emit(Instruction::Iload_0);
        cb.emit(Instruction::I2d);
        cb.emit(Instruction::D2f);
        cb.emit(Instruction::Fstore_1);
        cb.branch(Instruction::Goto(0), mrg);
        cb.bind(els);
        // else arm: also writes Fstore_0, Dload_w, etc.
        cb.emit(Instruction::Dload_w(12));
        cb.emit(Instruction::D2f);
        cb.emit(Instruction::Fstore_1);
        cb.emit(Instruction::Fload_3);
        cb.emit(Instruction::Fstore_3); // same value as before!
        cb.bind(mrg);
        cb.emit(Instruction::Fload_1);
        cb.emit(Instruction::Freturn);
        let m_float = make_method(
            &mut pool,
            "floatDiamond",
            "(IFFFD)F",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            cb.finish(),
            Vec::new(),
        )?;

        // (b) Double & Long diamond: Dload_1, Dload_3, Dstore_0..3, Lstore_3, Lstore_w,
        //     Lsub, Lmul, Lxor, Lushr, L2f, L2d, and else-only Long/Float/Ref local writes!
        let mut cb = CodeBuilder::new();
        let els = cb.label();
        let mrg = cb.label();
        cb.emit(Instruction::Iload(8));
        cb.branch(Instruction::Ifeq(0), els);
        // then arm
        cb.emit(Instruction::Lload_0);
        cb.emit(Instruction::Lconst_1);
        cb.emit(Instruction::Lsub);
        cb.emit(Instruction::Lconst_1);
        cb.emit(Instruction::Lmul);
        cb.emit(Instruction::Lconst_1);
        cb.emit(Instruction::Lxor);
        cb.emit(Instruction::Iconst_1);
        cb.emit(Instruction::Lushr);
        cb.emit(Instruction::Lstore_w(10));
        cb.emit(Instruction::Lload_0);
        cb.emit(Instruction::L2f);
        cb.emit(Instruction::Pop);
        cb.emit(Instruction::Lload_0);
        cb.emit(Instruction::L2d);
        cb.emit(Instruction::Dload_2);
        cb.emit(Instruction::Dadd);
        cb.emit(Instruction::Dstore_2);
        cb.branch(Instruction::Goto(0), mrg);
        cb.bind(els);
        // else arm writes Long (slot 0), Float (slot 4), Ref (slot 5) ONLY on else!
        cb.emit(Instruction::Lconst_0);
        cb.emit(Instruction::Lstore_0);
        cb.emit(Instruction::Fconst_0);
        cb.emit(Instruction::Fstore(4));
        cb.emit(Instruction::Aconst_null);
        cb.emit(Instruction::Astore(5));
        cb.emit(Instruction::Dconst_0);
        cb.emit(Instruction::Dstore_2);
        cb.bind(mrg);
        cb.emit(Instruction::Lload_0);
        cb.emit(Instruction::L2d);
        cb.emit(Instruction::Dload_2);
        cb.emit(Instruction::Dadd);
        cb.emit(Instruction::Fload(4));
        cb.emit(Instruction::F2d);
        cb.emit(Instruction::Dadd);
        cb.emit(Instruction::Dreturn);
        let m_ld = make_method(
            &mut pool,
            "longDoubleDiamond",
            "(JDFLjava/lang/Object;III)D",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            cb.finish(),
            Vec::new(),
        )?;

        // (c) Dload_1, Dload_3, Dstore_0, Dstore_1, Dstore_3, Fstore_0, Lstore_3 inside small diamonds
        let mut cb = CodeBuilder::new();
        let els1 = cb.label();
        let mrg1 = cb.label();
        cb.emit(Instruction::Iload_0);
        cb.branch(Instruction::Ifeq(0), els1);
        cb.emit(Instruction::Dload_1);
        cb.emit(Instruction::Dload_3);
        cb.emit(Instruction::Dadd);
        cb.emit(Instruction::Dstore_1);
        cb.emit(Instruction::Dload_1);
        cb.emit(Instruction::Dstore_3);
        cb.branch(Instruction::Goto(0), mrg1);
        cb.bind(els1);
        cb.emit(Instruction::Dconst_0);
        cb.emit(Instruction::Dstore_1);
        cb.bind(mrg1);
        cb.emit(Instruction::Dload_1);
        cb.emit(Instruction::Dreturn);
        let m_d13 = make_method(
            &mut pool,
            "d13Diamond",
            "(IDD)D",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            cb.finish(),
            Vec::new(),
        )?;

        // (d) Fstore_0 & Dstore_0 & Lstore_3 in diamonds
        let mut cb = CodeBuilder::new();
        let els = cb.label();
        let mrg = cb.label();
        cb.emit(Instruction::Iload_2);
        cb.branch(Instruction::Ifeq(0), els);
        cb.emit(Instruction::Fconst_1);
        cb.emit(Instruction::Fstore_0);
        cb.emit(Instruction::Lconst_1);
        cb.emit(Instruction::Lstore_3);
        cb.branch(Instruction::Goto(0), mrg);
        cb.bind(els);
        cb.emit(Instruction::Fconst_2);
        cb.emit(Instruction::Fstore_0);
        cb.bind(mrg);
        cb.emit(Instruction::Fload_0);
        cb.emit(Instruction::Freturn);
        let m_fs0 = make_method(
            &mut pool,
            "fs0Diamond",
            "(FIIJ)F",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            cb.finish(),
            Vec::new(),
        )?;

        // (e) Dstore_0 in diamond
        let mut cb = CodeBuilder::new();
        let els = cb.label();
        let mrg = cb.label();
        cb.emit(Instruction::Iload_2);
        cb.branch(Instruction::Ifeq(0), els);
        cb.emit(Instruction::Dconst_1);
        cb.emit(Instruction::Dstore_0);
        cb.branch(Instruction::Goto(0), mrg);
        cb.bind(els);
        cb.emit(Instruction::Dconst_0);
        cb.emit(Instruction::Dstore_0);
        cb.bind(mrg);
        cb.emit(Instruction::Dload_0);
        cb.emit(Instruction::Dreturn);
        let m_ds0 = make_method(
            &mut pool,
            "ds0Diamond",
            "(DI)D",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            cb.finish(),
            Vec::new(),
        )?;

        // (f) Fused `lcmp + ifge` with LIVE Ref on operand stack (hits if_convert.rs L1334-1337!)
        //     + fused `lcmp + ifeq` where `ifeq` is a jump target (L1238!)
        //     + fused `lcmp + ifeq` with constant folded condition (L1241!)
        let mut cb = CodeBuilder::new();
        let els = cb.label();
        let mrg = cb.label();
        let br_target = cb.label();
        cb.emit(Instruction::Aload_0); // live ref on stack across fused diamond!
        cb.emit(Instruction::Lload_1);
        cb.emit(Instruction::Lload_3);
        cb.emit(Instruction::Lcmp);
        cb.branch(Instruction::Ifge(0), els);
        cb.emit(Instruction::Pop);
        cb.emit(Instruction::Aconst_null);
        cb.branch(Instruction::Goto(0), mrg);
        cb.bind(els);
        cb.emit(Instruction::Nop);
        cb.bind(mrg);
        cb.emit(Instruction::Astore_0);
        // Jump straight to branch instruction (makes branch_bci a block leader!)
        cb.emit(Instruction::Iconst_0);
        cb.branch(Instruction::Goto(0), br_target);
        cb.emit(Instruction::Lload_1);
        cb.emit(Instruction::Lload_3);
        cb.emit(Instruction::Lcmp);
        cb.bind(br_target);
        let after_br = cb.label();
        cb.branch(Instruction::Ifeq(0), after_br);
        cb.bind(after_br);
        // Constant folded lcmp + ifeq
        cb.emit(Instruction::Lconst_0);
        cb.emit(Instruction::Lconst_0);
        cb.emit(Instruction::Lcmp);
        let after_fold = cb.label();
        cb.branch(Instruction::Ifeq(0), after_fold);
        cb.emit(Instruction::Nop);
        cb.bind(after_fold);
        cb.emit(Instruction::Aload_0);
        cb.emit(Instruction::Areturn);
        let m_fused = make_method(
            &mut pool,
            "fusedEdge",
            "(Ljava/lang/Object;JJ)Ljava/lang/Object;",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            cb.finish(),
            Vec::new(),
        )?;

        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![m_float, m_ld, m_d13, m_fs0, m_ds0, m_fused],
            ..Default::default()
        };
        for idx in 0..cf.methods.len() {
            let compiled = compiler.compile_with_inliner(
                &cf,
                &cf.methods[idx],
                0x1000,
                0x2000 + idx,
                TEST_HEAP,
                &syms,
                &NoInline,
            )?;
            assert!(compiled.code_bytes() > 0);
        }
    }

    // 2. If-converted diamond writing narrow EA scalar fields (Boolean, Byte, Char, Short)
    //    AND reading Long/Float/Double EA scalar fields (hits if_convert.rs L182-184, L1017-1025,
    //    L1153 else-only vobj write, L1160 identical then/else vobj write)!
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("IfConvEaBox")?;
        let box_cls = pool.add_class("BoxNarrow")?;
        let ctor = pool.add_method_ref(box_cls, "<init>", "()V")?;
        let f_z = pool.add_field_ref(box_cls, "z", "Z")?;
        let f_b = pool.add_field_ref(box_cls, "b", "B")?;
        let f_c = pool.add_field_ref(box_cls, "c", "C")?;
        let f_s = pool.add_field_ref(box_cls, "s", "S")?;
        let f_j = pool.add_field_ref(box_cls, "j", "J")?;
        let f_f = pool.add_field_ref(box_cls, "f", "F")?;
        let f_d = pool.add_field_ref(box_cls, "d", "D")?;

        let ctor_m = make_method(
            &mut pool,
            "<init>",
            "()V",
            MethodAccessFlags::PUBLIC,
            vec![Instruction::Return],
            Vec::new(),
        )?;

        let mut cb = CodeBuilder::new();
        let els = cb.label();
        let mrg = cb.label();
        cb.emit(Instruction::New(box_cls));
        cb.emit(Instruction::Dup);
        cb.emit(Instruction::Invokespecial(ctor));
        cb.emit(Instruction::Astore_1);
        cb.emit(Instruction::Iload_0);
        cb.branch(Instruction::Ifeq(0), els);
        // then arm: putfield Boolean, Byte, Char, Short + getfield Long/Float/Double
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
        cb.emit(Instruction::Aload_1);
        cb.emit(Instruction::Getfield(f_j));
        cb.emit(Instruction::Pop2);
        cb.emit(Instruction::Aload_1);
        cb.emit(Instruction::Getfield(f_f));
        cb.emit(Instruction::Pop);
        cb.emit(Instruction::Aload_1);
        cb.emit(Instruction::Getfield(f_d));
        cb.emit(Instruction::Pop2);
        cb.branch(Instruction::Goto(0), mrg);
        cb.bind(els);
        // else arm: write f_s with same Iload_0, write f_j ONLY on else!
        cb.emit(Instruction::Aload_1);
        cb.emit(Instruction::Iload_0);
        cb.emit(Instruction::Putfield(f_s));
        cb.emit(Instruction::Aload_1);
        cb.emit(Instruction::Lconst_1);
        cb.emit(Instruction::Putfield(f_j));
        cb.bind(mrg);
        cb.emit(Instruction::Aload_1);
        cb.emit(Instruction::Getfield(f_z));
        cb.emit(Instruction::Aload_1);
        cb.emit(Instruction::Getfield(f_b));
        cb.emit(Instruction::Iadd);
        cb.emit(Instruction::Aload_1);
        cb.emit(Instruction::Getfield(f_c));
        cb.emit(Instruction::Iadd);
        cb.emit(Instruction::Aload_1);
        cb.emit(Instruction::Getfield(f_s));
        cb.emit(Instruction::Iadd);
        cb.emit(Instruction::Aload_1);
        cb.emit(Instruction::Getfield(f_j));
        cb.emit(Instruction::L2i);
        cb.emit(Instruction::Iadd);
        cb.emit(Instruction::Ireturn);

        let m_ea = make_method(
            &mut pool,
            "eaDiamond",
            "(I)I",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            cb.finish(),
            Vec::new(),
        )?;
        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![m_ea, ctor_m],
            ..Default::default()
        };

        struct BoxInliner<'a> {
            cf: &'a ClassFile<'static>,
            box_cls: u16,
            ctor: u16,
            fields: [(u16, u32, FastFieldKind); 7],
        }
        impl InlineProvider for BoxInliner<'_> {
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
                if cp_index == self.ctor {
                    f(
                        self.cf,
                        &self.cf.methods[1],
                        0x1000,
                        0x2101,
                        InlineCalleeKind::Direct,
                        None,
                    );
                    true
                } else {
                    false
                }
            }
            fn resolve_alloc_info(&self, _: usize, cp: u16) -> Option<ResolvedAllocInfo> {
                if cp != self.box_cls {
                    return None;
                }
                Some(ResolvedAllocInfo {
                    type_id: 92,
                    alloc_size: 56,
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
        let inl = BoxInliner {
            cf: &cf,
            box_cls,
            ctor,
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
        let compiled = compiler.compile_with_inliner(
            &cf,
            &cf.methods[0],
            0x1000,
            0x2000,
            TEST_HEAP,
            &syms,
            &inl,
        )?;
        assert!(compiled.code_bytes() > 0);
    }

    Ok(())
}

#[test]
fn loop_rce_versioned_loop_simd_boolean_and_byte_array_peephole_polish() -> Result<()> {
    let compiler = FastCompiler::new()?;
    let syms = stub_symbols();

    // 1. `<init>` & `<clinit>` methods with loops reading a final field of declaring class
    //    (hits loop_rce.rs L489-490, L582-583), irreducible loop (L200-201),
    //    `iload * iconst` ScaledLocal order (L820-823), stack Dup/Dup_x1/Dup2/Swap in loop (L1226-1305)!
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("LoopRcePolish")?;
        let f_arr = pool.add_field_ref(this_class, "data", "[I")?;
        let f_z = pool.add_field_ref(this_class, "fz", "Z")?;
        let f_b = pool.add_field_ref(this_class, "fb", "B")?;
        let f_c = pool.add_field_ref(this_class, "fc", "C")?;
        let f_s = pool.add_field_ref(this_class, "fs", "S")?;
        let f_j = pool.add_field_ref(this_class, "fj", "J")?;
        let f_f = pool.add_field_ref(this_class, "ff", "F")?;
        let f_d = pool.add_field_ref(this_class, "fd", "D")?;

        // (a) `<init>` looping over final field `this.data` + hoisted narrow/wide invariant fields
        //     (hits versioned_loop.rs L52-59 AND loop_rce.rs L489, L582-583!)
        let mut cb = CodeBuilder::new();
        let hdr = cb.label();
        let exit = cb.label();
        cb.emit(Instruction::Iconst_0);
        cb.emit(Instruction::Istore_2); // i = 0
        cb.bind(hdr);
        cb.emit(Instruction::Iload_2);
        cb.emit(Instruction::Aload_0);
        cb.emit(Instruction::Getfield(f_arr));
        cb.emit(Instruction::Arraylength);
        cb.branch(Instruction::If_icmpge(0), exit);
        // Access all invariant field kinds inside versioned loop!
        cb.emit(Instruction::Aload_0);
        cb.emit(Instruction::Getfield(f_arr));
        cb.emit(Instruction::Iload_2);
        cb.emit(Instruction::Aload_0);
        cb.emit(Instruction::Getfield(f_z));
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
        cb.emit(Instruction::Iastore);
        cb.emit(Instruction::Iinc(2, 1));
        cb.branch(Instruction::Goto(0), hdr);
        cb.bind(exit);
        cb.emit(Instruction::Return);
        let m_init = make_method(
            &mut pool,
            "<init>",
            "(I)V",
            MethodAccessFlags::PUBLIC,
            cb.finish(),
            Vec::new(),
        )?;

        // (b) `<clinit>` with a simple loop (hits loop_rce.rs L490!)
        let mut cb = CodeBuilder::new();
        let hdr = cb.label();
        let exit = cb.label();
        cb.emit(Instruction::Iconst_0);
        cb.emit(Instruction::Istore_0);
        cb.bind(hdr);
        cb.emit(Instruction::Iload_0);
        cb.emit(Instruction::Bipush(8));
        cb.branch(Instruction::If_icmpge(0), exit);
        cb.emit(Instruction::Iinc(0, 1));
        cb.branch(Instruction::Goto(0), hdr);
        cb.bind(exit);
        cb.emit(Instruction::Return);
        let m_clinit = make_method(
            &mut pool,
            "<clinit>",
            "()V",
            MethodAccessFlags::STATIC,
            cb.finish(),
            Vec::new(),
        )?;

        // (c) Versioned loop hoisting ALL field kinds (Z, B, C, S, J, F, D) + power-of-2 stride (+4)
        //     with `i + 3 < len` (hits versioned_loop.rs L52-59 AND L201-203!)
        let mut cb = CodeBuilder::new();
        let hdr = cb.label();
        let exit = cb.label();
        cb.emit(Instruction::Iconst_0);
        cb.emit(Instruction::Istore_2);
        cb.bind(hdr);
        cb.emit(Instruction::Iload_2);
        cb.emit(Instruction::Iconst_3);
        cb.emit(Instruction::Iadd);
        cb.emit(Instruction::Aload_1);
        cb.emit(Instruction::Arraylength);
        cb.branch(Instruction::If_icmpge(0), exit);
        cb.emit(Instruction::Aload_1);
        cb.emit(Instruction::Iload_2);
        cb.emit(Instruction::Iconst_3);
        cb.emit(Instruction::Iadd);
        cb.emit(Instruction::Aload_0);
        cb.emit(Instruction::Getfield(f_z));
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
        cb.emit(Instruction::Iastore);
        cb.emit(Instruction::Iinc(2, 4)); // power-of-2 stride = 4!
        cb.branch(Instruction::Goto(0), hdr);
        cb.bind(exit);
        cb.emit(Instruction::Return);
        let m_stride4 = make_method(
            &mut pool,
            "stride4Fields",
            "([I)V",
            MethodAccessFlags::PUBLIC,
            cb.finish(),
            Vec::new(),
        )?;

        // (d) Irreducible loop (entry jumps into middle of loop body -> loop_rce.rs L200-201!)
        let mut cb = CodeBuilder::new();
        let hdr = cb.label();
        let mid = cb.label();
        let exit = cb.label();
        cb.emit(Instruction::Iload_0);
        cb.branch(Instruction::Ifne(0), mid);
        cb.bind(hdr);
        cb.emit(Instruction::Iinc(0, -1));
        cb.bind(mid);
        cb.emit(Instruction::Iload_0);
        cb.branch(Instruction::Ifle(0), exit);
        cb.branch(Instruction::Goto(0), hdr);
        cb.bind(exit);
        cb.emit(Instruction::Iload_0);
        cb.emit(Instruction::Ireturn);
        let m_irred = make_method(
            &mut pool,
            "irreducible",
            "(I)I",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            cb.finish(),
            Vec::new(),
        )?;

        // (e) ScaledLocal `iload * iconst` + Dup/Dup_x1/Dup2/Swap inside loop!
        let mut cb = CodeBuilder::new();
        let hdr = cb.label();
        let exit = cb.label();
        cb.emit(Instruction::Iconst_0);
        cb.emit(Instruction::Istore_2);
        cb.bind(hdr);
        cb.emit(Instruction::Iload_2);
        cb.emit(Instruction::Iload_1);
        cb.branch(Instruction::If_icmpge(0), exit);
        cb.emit(Instruction::Aload_0);
        cb.emit(Instruction::Iload_2);
        cb.emit(Instruction::Iconst_4);
        cb.emit(Instruction::Imul); // iload * iconst order!
        cb.emit(Instruction::Dup);
        cb.emit(Instruction::Pop);
        cb.emit(Instruction::Iconst_1);
        cb.emit(Instruction::Dup_x1);
        cb.emit(Instruction::Pop);
        cb.emit(Instruction::Swap);
        cb.emit(Instruction::Pop);
        cb.emit(Instruction::Lconst_1);
        cb.emit(Instruction::Dup2);
        cb.emit(Instruction::Pop2);
        cb.emit(Instruction::Pop2);
        cb.emit(Instruction::Iaload);
        cb.emit(Instruction::Pop);
        cb.emit(Instruction::Iload_2);
        cb.emit(Instruction::Iload_1);
        cb.emit(Instruction::Iconst_4);
        cb.emit(Instruction::Imul);
        cb.emit(Instruction::Iadd);
        cb.emit(Instruction::Istore_2);
        cb.branch(Instruction::Goto(0), hdr);
        cb.bind(exit);
        cb.emit(Instruction::Return);
        let m_scaled = make_method(
            &mut pool,
            "scaledAndStackOps",
            "([II)V",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            cb.finish(),
            Vec::new(),
        )?;

        // (f) Boolean[] SIMD fill/copy loop (hits loop_opt.rs L840-842 `type_id_boolean_array` splat!)
        let mut cb = CodeBuilder::new();
        let hdr = cb.label();
        let exit = cb.label();
        cb.emit(Instruction::Iload_0);
        cb.emit(Instruction::Newarray(ArrayType::Boolean));
        cb.emit(Instruction::Astore_1); // known type_id_boolean_array!
        cb.emit(Instruction::Iconst_0);
        cb.emit(Instruction::Istore_2);
        cb.bind(hdr);
        cb.emit(Instruction::Iload_2);
        cb.emit(Instruction::Iload_0);
        cb.branch(Instruction::If_icmpge(0), exit);
        cb.emit(Instruction::Aload_1);
        cb.emit(Instruction::Iload_2);
        cb.emit(Instruction::Iconst_1);
        cb.emit(Instruction::Bastore);
        cb.emit(Instruction::Iinc(2, 1));
        cb.branch(Instruction::Goto(0), hdr);
        cb.bind(exit);
        cb.emit(Instruction::Aload_1);
        cb.emit(Instruction::Areturn);
        let m_bool_simd = make_method(
            &mut pool,
            "boolSimdFill",
            "(I)[Z",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            cb.finish(),
            Vec::new(),
        )?;

        // (g) Byte-array peephole store into `[B` parameter (unknown type_id -> emits runtime
        //     type_id_byte_array check at byte_array_peephole.rs L422-435!) + Istore_0/1/3!
        let m_bastore_peep = make_method(
            &mut pool,
            "putIntLE",
            "([BII)V",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            vec![
                // Little-endian 4-byte store into byte[] param at offset local 1:
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Iload_2,
                Instruction::I2b,
                Instruction::Bastore,
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Iconst_1,
                Instruction::Iadd,
                Instruction::Iload_2,
                Instruction::Bipush(8),
                Instruction::Ishr,
                Instruction::I2b,
                Instruction::Bastore,
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Iconst_2,
                Instruction::Iadd,
                Instruction::Iload_2,
                Instruction::Bipush(16),
                Instruction::Ishr,
                Instruction::I2b,
                Instruction::Bastore,
                Instruction::Aload_0,
                Instruction::Iload_1,
                Instruction::Iconst_3,
                Instruction::Iadd,
                Instruction::Iload_2,
                Instruction::Bipush(24),
                Instruction::Ishr,
                Instruction::I2b,
                Instruction::Bastore,
                Instruction::Return,
            ],
            Vec::new(),
        )?;

        // (h) Byte-array peephole with `Istore_3` index bump (`arr[i++]` pattern)!
        let m_baload_idx = make_method(
            &mut pool,
            "getIntLEIdx3",
            "([BIII)I",
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            vec![
                Instruction::Aload_0,
                Instruction::Iload_3,
                Instruction::Dup,
                Instruction::Iconst_1,
                Instruction::Iadd,
                Instruction::Istore_3,
                Instruction::Baload,
                Instruction::Sipush(0xFF),
                Instruction::Iand,
                Instruction::Aload_0,
                Instruction::Iload_3,
                Instruction::Dup,
                Instruction::Iconst_1,
                Instruction::Iadd,
                Instruction::Istore_3,
                Instruction::Baload,
                Instruction::Sipush(0xFF),
                Instruction::Iand,
                Instruction::Bipush(8),
                Instruction::Ishl,
                Instruction::Ior,
                Instruction::Ireturn,
            ],
            Vec::new(),
        )?;

        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods: vec![
                m_init,         // 0
                m_clinit,       // 1
                m_stride4,      // 2
                m_irred,        // 3
                m_scaled,       // 4
                m_bool_simd,    // 5
                m_bastore_peep, // 6
                m_baload_idx,   // 7
            ],
            ..Default::default()
        };

        struct LoopFieldsInliner {
            fields: [(u16, u32, FastFieldKind, bool); 8],
        }
        impl InlineProvider for LoopFieldsInliner {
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
                let &(_, off, kind, is_final) =
                    self.fields.iter().find(|&&(c, _, _, _)| c == cp)?;
                Some(ResolvedInstanceField {
                    byte_offset: off,
                    field_kind: kind,
                    is_volatile: false,
                    is_final,
                    trust_final: is_final,
                    in_arena: true,
                    declaring_class_ptr: 0x1000,
                    owner: None,
                })
            }
        }
        let inl = LoopFieldsInliner {
            fields: [
                (f_arr, 16, FastFieldKind::Reference, true),
                (f_z, 24, FastFieldKind::Boolean, true),
                (f_b, 25, FastFieldKind::Byte, true),
                (f_c, 26, FastFieldKind::Char, true),
                (f_s, 28, FastFieldKind::Short, true),
                (f_j, 32, FastFieldKind::Long, true),
                (f_f, 40, FastFieldKind::Float, true),
                (f_d, 48, FastFieldKind::Double, true),
            ],
        };
        for idx in 0..cf.methods.len() {
            let compiled = compiler.compile_with_inliner(
                &cf,
                &cf.methods[idx],
                0x1000,
                0x2000 + idx,
                TEST_HEAP,
                &syms,
                &inl,
            )?;
            assert!(compiled.code_bytes() > 0);
        }
    }

    // 2. loop_opt.rs comprehensive variants: Goto_w backedge, Fload_0..3/Fload/Fload_w,
    //    Dload_0..3/Dload/Dload_w, Iload_0/Iload_w, Aload_w, Istore_0..3/Istore_w,
    //    Iconst_m1/3/4/5/Bipush/Sipush, and overlapping store rejection (L629-631, L641-643)!
    {
        let mut pool = ConstantPool::default();
        let this_class = pool.add_class("LoopOptVariants")?;

        // Float add-constant loops covering Fload_0, Fload_1, Fload_2, Fload_3, Fload(4), Fload_w(8), Goto_w
        let mut methods = Vec::new();
        for (idx, (desc, fload_ins, arr_slot, iv_slot, lim_slot)) in [
            ("(F[FI)V", Instruction::Fload_0, 1u8, 2u8, 3u8),
            ("(IF[FI)V", Instruction::Fload_1, 2u8, 3u8, 4u8),
            ("(IIF[FI)V", Instruction::Fload_2, 3u8, 4u8, 5u8),
            ("(IIIF[FI)V", Instruction::Fload_3, 4u8, 5u8, 6u8),
            ("(IIIIF[FI)V", Instruction::Fload(4), 5u8, 6u8, 7u8),
            ("(IIIIIIIIF[FI)V", Instruction::Fload_w(8), 9u8, 10u8, 11u8),
        ]
        .into_iter()
        .enumerate()
        {
            let mut cb = CodeBuilder::new();
            let hdr = cb.label();
            let exit = cb.label();
            cb.emit(Instruction::Iconst_0);
            cb.emit(Instruction::Istore(iv_slot));
            cb.bind(hdr);
            cb.emit(Instruction::Iload(iv_slot));
            cb.emit(Instruction::Iload(lim_slot));
            cb.branch(Instruction::If_icmpge(0), exit);
            cb.emit(Instruction::Aload(arr_slot));
            cb.emit(Instruction::Iload(iv_slot));
            cb.emit(Instruction::Aload(arr_slot));
            cb.emit(Instruction::Iload(iv_slot));
            cb.emit(Instruction::Faload);
            cb.emit(fload_ins);
            cb.emit(Instruction::Fadd);
            cb.emit(Instruction::Fastore);
            cb.emit(Instruction::Iinc(iv_slot, 1));
            if idx == 0 {
                cb.branch(Instruction::Goto_w(0), hdr);
            } else {
                cb.branch(Instruction::Goto(0), hdr);
            }
            cb.bind(exit);
            cb.emit(Instruction::Return);
            methods.push(make_method(
                &mut pool,
                &format!("fadd_{idx}"),
                desc,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                cb.finish(),
                Vec::new(),
            )?);
        }

        // Double add-constant loops covering Dload_0, Dload_1, Dload_2, Dload_3, Dload(4), Dload_w(8)
        for (idx, (desc, dload_ins, arr_slot, iv_slot, lim_slot)) in [
            ("(D[DI)V", Instruction::Dload_0, 2u8, 3u8, 4u8),
            ("(ID[DI)V", Instruction::Dload_1, 3u8, 4u8, 5u8),
            ("(IID[DI)V", Instruction::Dload_2, 4u8, 5u8, 6u8),
            ("(IIID[DI)V", Instruction::Dload_3, 5u8, 6u8, 7u8),
            ("(IIIID[DI)V", Instruction::Dload(4), 6u8, 7u8, 8u8),
            ("(IIIIIIIID[DI)V", Instruction::Dload_w(8), 10u8, 11u8, 12u8),
        ]
        .into_iter()
        .enumerate()
        {
            let mut cb = CodeBuilder::new();
            let hdr = cb.label();
            let exit = cb.label();
            cb.emit(Instruction::Iconst_0);
            cb.emit(Instruction::Istore(iv_slot));
            cb.bind(hdr);
            cb.emit(Instruction::Iload(iv_slot));
            cb.emit(Instruction::Iload(lim_slot));
            cb.branch(Instruction::If_icmpge(0), exit);
            cb.emit(Instruction::Aload(arr_slot));
            cb.emit(Instruction::Iload(iv_slot));
            cb.emit(Instruction::Aload(arr_slot));
            cb.emit(Instruction::Iload(iv_slot));
            cb.emit(Instruction::Daload);
            cb.emit(dload_ins);
            cb.emit(Instruction::Dadd);
            cb.emit(Instruction::Dastore);
            cb.emit(Instruction::Iinc(iv_slot, 1));
            cb.branch(Instruction::Goto(0), hdr);
            cb.bind(exit);
            cb.emit(Instruction::Return);
            methods.push(make_method(
                &mut pool,
                &format!("dadd_{idx}"),
                desc,
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                cb.finish(),
                Vec::new(),
            )?);
        }

        // Int fill loops covering Iconst_m1, Iconst_3, Iconst_4, Iconst_5, Bipush, Sipush,
        // Istore_0/1/2/3/w, Iload_0/w, Aload_w, plus overlapping stores a[i]=a[i+1]; a[i+1]=...
        for (idx, c_ins) in [
            Instruction::Iconst_m1,
            Instruction::Iconst_3,
            Instruction::Iconst_4,
            Instruction::Iconst_5,
            Instruction::Bipush(17),
            Instruction::Sipush(300),
        ]
        .into_iter()
        .enumerate()
        {
            let mut cb = CodeBuilder::new();
            let hdr = cb.label();
            let exit = cb.label();
            cb.emit(Instruction::Iconst_0);
            cb.emit(Instruction::Istore_w(10));
            cb.emit(Instruction::Aload_0);
            cb.emit(Instruction::Astore_w(12));
            cb.bind(hdr);
            cb.emit(Instruction::Iload_w(10));
            cb.emit(Instruction::Iload_1);
            cb.branch(Instruction::If_icmpge(0), exit);
            cb.emit(Instruction::Aload_w(12));
            cb.emit(Instruction::Iload_w(10));
            cb.emit(c_ins);
            cb.emit(Instruction::Iastore);
            cb.emit(Instruction::Iload_w(10));
            cb.emit(Instruction::Iconst_1);
            cb.emit(Instruction::Iadd);
            cb.emit(Instruction::Istore_w(10));
            cb.branch(Instruction::Goto(0), hdr);
            cb.bind(exit);
            cb.emit(Instruction::Return);
            methods.push(make_method(
                &mut pool,
                &format!("fill_{idx}"),
                "([II)V",
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                cb.finish(),
                Vec::new(),
            )?);
        }

        // Overlapping store offsets in same array (`a[i+1] = a[i]; a[i] = 1;` -> loop_opt.rs L629-631, L641-643!)
        {
            let mut cb = CodeBuilder::new();
            let hdr = cb.label();
            let exit = cb.label();
            cb.emit(Instruction::Iconst_0);
            cb.emit(Instruction::Istore_2);
            cb.bind(hdr);
            cb.emit(Instruction::Iload_2);
            cb.emit(Instruction::Iconst_1);
            cb.emit(Instruction::Iadd);
            cb.emit(Instruction::Aload_0);
            cb.emit(Instruction::Arraylength);
            cb.branch(Instruction::If_icmpge(0), exit);
            cb.emit(Instruction::Aload_0);
            cb.emit(Instruction::Iload_2);
            cb.emit(Instruction::Iconst_1);
            cb.emit(Instruction::Iadd);
            cb.emit(Instruction::Aload_0);
            cb.emit(Instruction::Iload_2);
            cb.emit(Instruction::Iaload);
            cb.emit(Instruction::Iastore);
            cb.emit(Instruction::Aload_0);
            cb.emit(Instruction::Iload_2);
            cb.emit(Instruction::Iconst_1);
            cb.emit(Instruction::Iastore);
            cb.emit(Instruction::Iinc(2, 1));
            cb.branch(Instruction::Goto(0), hdr);
            cb.bind(exit);
            cb.emit(Instruction::Return);
            methods.push(make_method(
                &mut pool,
                "overlapStores",
                "([II)V",
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                cb.finish(),
                Vec::new(),
            )?);
        }

        // If-convert rejection cases: diamond with Pop on Long/Double (L366-368) & backward branch (L557)
        {
            let mut cb = CodeBuilder::new();
            let back = cb.label();
            let els = cb.label();
            let mrg = cb.label();
            cb.bind(back);
            cb.emit(Instruction::Iload_0);
            cb.emit(Instruction::Iconst_1);
            cb.emit(Instruction::Isub);
            cb.emit(Instruction::Istore_0);
            cb.emit(Instruction::Iload_0);
            cb.branch(Instruction::Ifgt(0), back); // backward branch -> target_pc <= fall_pc!
            cb.emit(Instruction::Iload_0);
            cb.branch(Instruction::Ifeq(0), els);
            cb.emit(Instruction::Iconst_1);
            cb.emit(Instruction::Istore_1);
            cb.branch(Instruction::Goto(0), mrg);
            cb.bind(els);
            cb.emit(Instruction::Iconst_2);
            cb.emit(Instruction::Istore_1);
            cb.bind(mrg);
            cb.emit(Instruction::Iload_1);
            cb.emit(Instruction::Ireturn);
            methods.push(make_method(
                &mut pool,
                "backAndDiamond",
                "(II)I",
                MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                cb.finish(),
                Vec::new(),
            )?);
        }

        let cf = ClassFile {
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class,
            methods,
            ..Default::default()
        };
        for idx in 0..cf.methods.len() {
            let compiled = compiler.compile_with_inliner(
                &cf,
                &cf.methods[idx],
                0x1000,
                0x3000 + idx,
                TEST_HEAP,
                &syms,
                &NoInline,
            )?;
            assert!(compiled.code_bytes() > 0);
        }
    }

    Ok(())
}
