//! Compact pre-decoded 8-byte bytecode stream for high-throughput interpreter dispatch.
//!
//! Each `FastOp` corresponds 1-to-1 with an entry in `Method::code()`, so the decoded instruction
//! cursor `cursor` remains identical for exception tables, stack traces, debug stepping, and
//! slow-path fallbacks.

use ristretto_classfile::attributes::{ArrayType, Instruction};
use ristretto_classfile::{BaseType, Constant, ConstantPool, FieldType};

/// Sentinel instruction index indicating an invalid or unverified jump target.
pub const INVALID_TARGET: u32 = u32::MAX;

/// Dense 1-byte interpreter opcode unifying redundant JVM encodings (such as `iload_0..3`/`iload`/`iload_w`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FastOpcode {
    Nop,
    AconstNull,
    PushInt,
    PushFloat,
    PushLong,
    PushDouble,
    LdcSlow,
    Ldc2Slow,
    Iload,
    Lload,
    Fload,
    Dload,
    Aload,
    Iaload,
    Laload,
    Faload,
    Daload,
    Aaload,
    Baload,
    Caload,
    Saload,
    Istore,
    Lstore,
    Fstore,
    Dstore,
    Astore,
    Iastore,
    Lastore,
    Fastore,
    Dastore,
    Aastore,
    Bastore,
    Castore,
    Sastore,
    Pop,
    Pop2,
    Dup,
    DupX1,
    DupX2,
    Dup2,
    Dup2X1,
    Dup2X2,
    Swap,
    Iadd,
    Ladd,
    Fadd,
    Dadd,
    Isub,
    Lsub,
    Fsub,
    Dsub,
    Imul,
    Lmul,
    Fmul,
    Dmul,
    Idiv,
    Ldiv,
    Fdiv,
    Ddiv,
    Irem,
    Lrem,
    Frem,
    Drem,
    Ineg,
    Lneg,
    Fneg,
    Dneg,
    Ishl,
    Lshl,
    Ishr,
    Lshr,
    Iushr,
    Lushr,
    Iand,
    Land,
    Ior,
    Lor,
    Ixor,
    Lxor,
    Iinc,
    I2l,
    I2f,
    I2d,
    L2i,
    L2f,
    L2d,
    F2i,
    F2l,
    F2d,
    D2i,
    D2l,
    D2f,
    I2b,
    I2c,
    I2s,
    Lcmp,
    Fcmpl,
    Fcmpg,
    Dcmpl,
    Dcmpg,
    Ifeq,
    Ifne,
    Iflt,
    Ifge,
    Ifgt,
    Ifle,
    IfIcmpeq,
    IfIcmpne,
    IfIcmplt,
    IfIcmpge,
    IfIcmpgt,
    IfIcmple,
    IfAcmpeq,
    IfAcmpne,
    Goto,
    Jsr,
    Ret,
    Tableswitch,
    Lookupswitch,
    Ireturn,
    Lreturn,
    Freturn,
    Dreturn,
    Areturn,
    Return,
    Getstatic,
    Putstatic,
    Getfield,
    Putfield,
    Invokevirtual,
    Invokespecial,
    Invokestatic,
    Invokeinterface,
    Invokedynamic,
    New,
    Newarray,
    Anewarray,
    Arraylength,
    Athrow,
    Checkcast,
    Instanceof,
    Monitorenter,
    Monitorexit,
    Wide,
    Multianewarray,
    Ifnull,
    Ifnonnull,
}

/// Fixed 8-byte pre-decoded bytecode operation.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FastOp {
    pub op: FastOpcode,
    pub aux: u8,
    pub u16_arg: u16,
    pub imm: i32,
}

const _: () = assert!(size_of::<FastOp>() == 8);

impl FastOp {
    #[inline]
    const fn simple(op: FastOpcode) -> Self {
        Self {
            op,
            aux: 0,
            u16_arg: 0,
            imm: 0,
        }
    }

    #[inline]
    const fn with_u16(op: FastOpcode, u16_arg: u16) -> Self {
        Self {
            op,
            aux: 0,
            u16_arg,
            imm: 0,
        }
    }

    #[inline]
    const fn with_imm(op: FastOpcode, imm: i32) -> Self {
        Self {
            op,
            aux: 0,
            u16_arg: 0,
            imm,
        }
    }

    #[inline]
    const fn with_u16_imm(op: FastOpcode, u16_arg: u16, imm: i32) -> Self {
        Self {
            op,
            aux: 0,
            u16_arg,
            imm,
        }
    }

    #[inline]
    const fn with_aux_u16(op: FastOpcode, aux: u8, u16_arg: u16) -> Self {
        Self {
            op,
            aux,
            u16_arg,
            imm: 0,
        }
    }
}

/// Pre-resolved `tableswitch` jump table with direct decoded instruction indices.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FastTableSwitch {
    pub low: i32,
    pub high: i32,
    pub default: u32,
    pub targets: Box<[u32]>,
}

/// Pre-resolved `lookupswitch` jump table with contiguous keys and direct instruction indices.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FastLookupSwitch {
    pub default: u32,
    pub sorted: bool,
    pub keys: Box<[i32]>,
    pub targets: Box<[u32]>,
}

/// Compact pre-decoded method bytecode and side tables cached lazily on [`crate::Method`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FastCode {
    pub ops: Box<[FastOp]>,
    pub consts64: Box<[u64]>,
    pub table_switches: Box<[FastTableSwitch]>,
    pub lookup_switches: Box<[FastLookupSwitch]>,
    pub max_stack: usize,
    pub max_locals: usize,
    pub is_boolean_return: bool,
    pub has_wide_params: bool,
}

impl FastCode {
    /// Extracts `(is_boolean_return, has_wide_params)` directly from a JVM method descriptor
    /// without allocating parsed [`FieldType`] trees.
    #[must_use]
    pub(crate) fn descriptor_flags(descriptor: &str) -> (bool, bool) {
        let bytes = descriptor.as_bytes();
        let is_boolean_return = bytes.ends_with(b")Z");
        let mut has_wide_params = false;
        let mut i = 1usize;
        while let Some(&b) = bytes.get(i) {
            match b {
                b')' => break,
                b'J' | b'D' => {
                    has_wide_params = true;
                    break;
                }
                b'L' => {
                    i += 1;
                    while let Some(&ch) = bytes.get(i) {
                        i += 1;
                        if ch == b';' {
                            break;
                        }
                    }
                }
                b'[' => {
                    while matches!(bytes.get(i), Some(b'[')) {
                        i += 1;
                    }
                    if matches!(bytes.get(i), Some(b'L')) {
                        i += 1;
                        while let Some(&ch) = bytes.get(i) {
                            i += 1;
                            if ch == b';' {
                                break;
                            }
                        }
                    } else {
                        i += 1;
                    }
                }
                _ => {
                    i += 1;
                }
            }
        }
        (is_boolean_return, has_wide_params)
    }

    /// Decodes `code` into a 1-to-1 stream of 8-byte [`FastOp`]s with pre-resolved branch/switch
    /// targets and (when `constant_pool` is immutable/shared) inlined numeric literals.
    #[expect(
        clippy::too_many_arguments,
        reason = "Public FastCode builder accepts precomputed instruction tables and parsed types"
    )]
    #[must_use]
    pub fn build(
        code: &[Instruction],
        instruction_offsets: &[u16],
        instruction_indices: &[u16],
        branch_targets: &[u16],
        constant_pool: Option<&ConstantPool<'_>>,
        max_stack: usize,
        max_locals: usize,
        parameters: &[FieldType],
        return_type: Option<&FieldType>,
    ) -> Self {
        let is_boolean_return = matches!(return_type, Some(FieldType::Base(BaseType::Boolean)));
        let has_wide_params = parameters
            .iter()
            .any(|p| matches!(p, FieldType::Base(BaseType::Long | BaseType::Double)));
        Self::build_with_flags(
            code,
            instruction_offsets,
            instruction_indices,
            branch_targets,
            constant_pool,
            max_stack,
            max_locals,
            is_boolean_return,
            has_wide_params,
        )
    }

    /// Internal fast-path builder accepting precomputed descriptor flags to avoid parsing
    /// `FieldType` trees on first interpreter dispatch.
    #[expect(
        clippy::too_many_lines,
        clippy::too_many_arguments,
        clippy::cast_possible_wrap,
        reason = "Exhaustive 1-to-1 JVM bytecode lowering into compact FastOp stream"
    )]
    #[must_use]
    pub(crate) fn build_with_flags(
        code: &[Instruction],
        instruction_offsets: &[u16],
        instruction_indices: &[u16],
        branch_targets: &[u16],
        constant_pool: Option<&ConstantPool<'_>>,
        max_stack: usize,
        max_locals: usize,
        is_boolean_return: bool,
        has_wide_params: bool,
    ) -> Self {
        let mut ops = Vec::with_capacity(code.len());
        let mut consts64: Vec<u64> = Vec::new();
        let mut table_switches: Vec<FastTableSwitch> = Vec::new();
        let mut lookup_switches: Vec<FastLookupSwitch> = Vec::new();

        let intern_const64 = |consts: &mut Vec<u64>, bits: u64| -> Option<u16> {
            if let Some(pos) = consts.iter().position(|&v| v == bits) {
                return u16::try_from(pos).ok();
            }
            let idx = u16::try_from(consts.len()).ok()?;
            consts.push(bits);
            Some(idx)
        };

        let resolve_target = |inst_idx: usize| -> i32 {
            match branch_targets.get(inst_idx).copied() {
                Some(t) if t != u16::MAX => i32::from(t),
                _ => INVALID_TARGET as i32,
            }
        };

        let resolve_byte_target = |base_pc: u16, offset: i32| -> u32 {
            usize::try_from(i64::from(base_pc) + i64::from(offset))
                .ok()
                .and_then(|target| instruction_indices.get(target).copied())
                .filter(|&idx| idx != u16::MAX)
                .map_or(INVALID_TARGET, u32::from)
        };

        for (index, instruction) in code.iter().enumerate() {
            let fast = match instruction {
                Instruction::Nop
                | Instruction::Breakpoint
                | Instruction::Impdep1
                | Instruction::Impdep2 => FastOp::simple(FastOpcode::Nop),
                Instruction::Aconst_null => FastOp::simple(FastOpcode::AconstNull),
                Instruction::Iconst_m1 => FastOp::with_imm(FastOpcode::PushInt, -1),
                Instruction::Iconst_0 => FastOp::with_imm(FastOpcode::PushInt, 0),
                Instruction::Iconst_1 => FastOp::with_imm(FastOpcode::PushInt, 1),
                Instruction::Iconst_2 => FastOp::with_imm(FastOpcode::PushInt, 2),
                Instruction::Iconst_3 => FastOp::with_imm(FastOpcode::PushInt, 3),
                Instruction::Iconst_4 => FastOp::with_imm(FastOpcode::PushInt, 4),
                Instruction::Iconst_5 => FastOp::with_imm(FastOpcode::PushInt, 5),
                Instruction::Bipush(v) => FastOp::with_imm(FastOpcode::PushInt, i32::from(*v)),
                Instruction::Sipush(v) => FastOp::with_imm(FastOpcode::PushInt, i32::from(*v)),
                Instruction::Fconst_0 => {
                    FastOp::with_imm(FastOpcode::PushFloat, 0.0f32.to_bits() as i32)
                }
                Instruction::Fconst_1 => {
                    FastOp::with_imm(FastOpcode::PushFloat, 1.0f32.to_bits() as i32)
                }
                Instruction::Fconst_2 => {
                    FastOp::with_imm(FastOpcode::PushFloat, 2.0f32.to_bits() as i32)
                }
                Instruction::Lconst_0 => {
                    let idx = intern_const64(&mut consts64, 0).unwrap_or(0);
                    FastOp::with_u16(FastOpcode::PushLong, idx)
                }
                Instruction::Lconst_1 => {
                    let idx = intern_const64(&mut consts64, 1).unwrap_or(0);
                    FastOp::with_u16(FastOpcode::PushLong, idx)
                }
                Instruction::Dconst_0 => {
                    let idx = intern_const64(&mut consts64, 0.0f64.to_bits()).unwrap_or(0);
                    FastOp::with_u16(FastOpcode::PushDouble, idx)
                }
                Instruction::Dconst_1 => {
                    let idx = intern_const64(&mut consts64, 1.0f64.to_bits()).unwrap_or(0);
                    FastOp::with_u16(FastOpcode::PushDouble, idx)
                }
                Instruction::Ldc(cp_idx) => {
                    let cp_idx = u16::from(*cp_idx);
                    match constant_pool.and_then(|cp| cp.get(cp_idx)) {
                        Some(Constant::Integer(v)) => FastOp::with_imm(FastOpcode::PushInt, *v),
                        Some(Constant::Float(v)) => {
                            FastOp::with_imm(FastOpcode::PushFloat, v.to_bits() as i32)
                        }
                        Some(Constant::String(_) | Constant::Class(_)) => {
                            FastOp::with_aux_u16(FastOpcode::LdcSlow, 1, cp_idx)
                        }
                        _ => FastOp::with_u16(FastOpcode::LdcSlow, cp_idx),
                    }
                }
                Instruction::Ldc_w(cp_idx) => match constant_pool.and_then(|cp| cp.get(*cp_idx)) {
                    Some(Constant::Integer(v)) => FastOp::with_imm(FastOpcode::PushInt, *v),
                    Some(Constant::Float(v)) => {
                        FastOp::with_imm(FastOpcode::PushFloat, v.to_bits() as i32)
                    }
                    Some(Constant::String(_) | Constant::Class(_)) => {
                        FastOp::with_aux_u16(FastOpcode::LdcSlow, 1, *cp_idx)
                    }
                    _ => FastOp::with_u16(FastOpcode::LdcSlow, *cp_idx),
                },
                Instruction::Ldc2_w(cp_idx) => match constant_pool.and_then(|cp| cp.get(*cp_idx)) {
                    Some(Constant::Long(v)) => {
                        #[expect(clippy::cast_sign_loss, reason = "raw bit storage")]
                        let bits = *v as u64;
                        if let Some(idx) = intern_const64(&mut consts64, bits) {
                            FastOp::with_u16(FastOpcode::PushLong, idx)
                        } else {
                            FastOp::with_u16(FastOpcode::Ldc2Slow, *cp_idx)
                        }
                    }
                    Some(Constant::Double(v)) => {
                        if let Some(idx) = intern_const64(&mut consts64, v.to_bits()) {
                            FastOp::with_u16(FastOpcode::PushDouble, idx)
                        } else {
                            FastOp::with_u16(FastOpcode::Ldc2Slow, *cp_idx)
                        }
                    }
                    _ => FastOp::with_u16(FastOpcode::Ldc2Slow, *cp_idx),
                },
                Instruction::Iload(idx) => FastOp::with_u16(FastOpcode::Iload, u16::from(*idx)),
                Instruction::Iload_w(idx) => FastOp::with_u16(FastOpcode::Iload, *idx),
                Instruction::Iload_0 => FastOp::with_u16(FastOpcode::Iload, 0),
                Instruction::Iload_1 => FastOp::with_u16(FastOpcode::Iload, 1),
                Instruction::Iload_2 => FastOp::with_u16(FastOpcode::Iload, 2),
                Instruction::Iload_3 => FastOp::with_u16(FastOpcode::Iload, 3),
                Instruction::Lload(idx) => FastOp::with_u16(FastOpcode::Lload, u16::from(*idx)),
                Instruction::Lload_w(idx) => FastOp::with_u16(FastOpcode::Lload, *idx),
                Instruction::Lload_0 => FastOp::with_u16(FastOpcode::Lload, 0),
                Instruction::Lload_1 => FastOp::with_u16(FastOpcode::Lload, 1),
                Instruction::Lload_2 => FastOp::with_u16(FastOpcode::Lload, 2),
                Instruction::Lload_3 => FastOp::with_u16(FastOpcode::Lload, 3),
                Instruction::Fload(idx) => FastOp::with_u16(FastOpcode::Fload, u16::from(*idx)),
                Instruction::Fload_w(idx) => FastOp::with_u16(FastOpcode::Fload, *idx),
                Instruction::Fload_0 => FastOp::with_u16(FastOpcode::Fload, 0),
                Instruction::Fload_1 => FastOp::with_u16(FastOpcode::Fload, 1),
                Instruction::Fload_2 => FastOp::with_u16(FastOpcode::Fload, 2),
                Instruction::Fload_3 => FastOp::with_u16(FastOpcode::Fload, 3),
                Instruction::Dload(idx) => FastOp::with_u16(FastOpcode::Dload, u16::from(*idx)),
                Instruction::Dload_w(idx) => FastOp::with_u16(FastOpcode::Dload, *idx),
                Instruction::Dload_0 => FastOp::with_u16(FastOpcode::Dload, 0),
                Instruction::Dload_1 => FastOp::with_u16(FastOpcode::Dload, 1),
                Instruction::Dload_2 => FastOp::with_u16(FastOpcode::Dload, 2),
                Instruction::Dload_3 => FastOp::with_u16(FastOpcode::Dload, 3),
                Instruction::Aload(idx) => FastOp::with_u16(FastOpcode::Aload, u16::from(*idx)),
                Instruction::Aload_w(idx) => FastOp::with_u16(FastOpcode::Aload, *idx),
                Instruction::Aload_0 => FastOp::with_u16(FastOpcode::Aload, 0),
                Instruction::Aload_1 => FastOp::with_u16(FastOpcode::Aload, 1),
                Instruction::Aload_2 => FastOp::with_u16(FastOpcode::Aload, 2),
                Instruction::Aload_3 => FastOp::with_u16(FastOpcode::Aload, 3),
                Instruction::Iaload => FastOp::simple(FastOpcode::Iaload),
                Instruction::Laload => FastOp::simple(FastOpcode::Laload),
                Instruction::Faload => FastOp::simple(FastOpcode::Faload),
                Instruction::Daload => FastOp::simple(FastOpcode::Daload),
                Instruction::Aaload => FastOp::simple(FastOpcode::Aaload),
                Instruction::Baload => FastOp::simple(FastOpcode::Baload),
                Instruction::Caload => FastOp::simple(FastOpcode::Caload),
                Instruction::Saload => FastOp::simple(FastOpcode::Saload),
                Instruction::Istore(idx) => FastOp::with_u16(FastOpcode::Istore, u16::from(*idx)),
                Instruction::Istore_w(idx) => FastOp::with_u16(FastOpcode::Istore, *idx),
                Instruction::Istore_0 => FastOp::with_u16(FastOpcode::Istore, 0),
                Instruction::Istore_1 => FastOp::with_u16(FastOpcode::Istore, 1),
                Instruction::Istore_2 => FastOp::with_u16(FastOpcode::Istore, 2),
                Instruction::Istore_3 => FastOp::with_u16(FastOpcode::Istore, 3),
                Instruction::Lstore(idx) => FastOp::with_u16(FastOpcode::Lstore, u16::from(*idx)),
                Instruction::Lstore_w(idx) => FastOp::with_u16(FastOpcode::Lstore, *idx),
                Instruction::Lstore_0 => FastOp::with_u16(FastOpcode::Lstore, 0),
                Instruction::Lstore_1 => FastOp::with_u16(FastOpcode::Lstore, 1),
                Instruction::Lstore_2 => FastOp::with_u16(FastOpcode::Lstore, 2),
                Instruction::Lstore_3 => FastOp::with_u16(FastOpcode::Lstore, 3),
                Instruction::Fstore(idx) => FastOp::with_u16(FastOpcode::Fstore, u16::from(*idx)),
                Instruction::Fstore_w(idx) => FastOp::with_u16(FastOpcode::Fstore, *idx),
                Instruction::Fstore_0 => FastOp::with_u16(FastOpcode::Fstore, 0),
                Instruction::Fstore_1 => FastOp::with_u16(FastOpcode::Fstore, 1),
                Instruction::Fstore_2 => FastOp::with_u16(FastOpcode::Fstore, 2),
                Instruction::Fstore_3 => FastOp::with_u16(FastOpcode::Fstore, 3),
                Instruction::Dstore(idx) => FastOp::with_u16(FastOpcode::Dstore, u16::from(*idx)),
                Instruction::Dstore_w(idx) => FastOp::with_u16(FastOpcode::Dstore, *idx),
                Instruction::Dstore_0 => FastOp::with_u16(FastOpcode::Dstore, 0),
                Instruction::Dstore_1 => FastOp::with_u16(FastOpcode::Dstore, 1),
                Instruction::Dstore_2 => FastOp::with_u16(FastOpcode::Dstore, 2),
                Instruction::Dstore_3 => FastOp::with_u16(FastOpcode::Dstore, 3),
                Instruction::Astore(idx) => FastOp::with_u16(FastOpcode::Astore, u16::from(*idx)),
                Instruction::Astore_w(idx) => FastOp::with_u16(FastOpcode::Astore, *idx),
                Instruction::Astore_0 => FastOp::with_u16(FastOpcode::Astore, 0),
                Instruction::Astore_1 => FastOp::with_u16(FastOpcode::Astore, 1),
                Instruction::Astore_2 => FastOp::with_u16(FastOpcode::Astore, 2),
                Instruction::Astore_3 => FastOp::with_u16(FastOpcode::Astore, 3),
                Instruction::Iastore => FastOp::simple(FastOpcode::Iastore),
                Instruction::Lastore => FastOp::simple(FastOpcode::Lastore),
                Instruction::Fastore => FastOp::simple(FastOpcode::Fastore),
                Instruction::Dastore => FastOp::simple(FastOpcode::Dastore),
                Instruction::Aastore => FastOp::simple(FastOpcode::Aastore),
                Instruction::Bastore => FastOp::simple(FastOpcode::Bastore),
                Instruction::Castore => FastOp::simple(FastOpcode::Castore),
                Instruction::Sastore => FastOp::simple(FastOpcode::Sastore),
                Instruction::Pop => FastOp::simple(FastOpcode::Pop),
                Instruction::Pop2 => FastOp::simple(FastOpcode::Pop2),
                Instruction::Dup => FastOp::simple(FastOpcode::Dup),
                Instruction::Dup_x1 => FastOp::simple(FastOpcode::DupX1),
                Instruction::Dup_x2 => FastOp::simple(FastOpcode::DupX2),
                Instruction::Dup2 => FastOp::simple(FastOpcode::Dup2),
                Instruction::Dup2_x1 => FastOp::simple(FastOpcode::Dup2X1),
                Instruction::Dup2_x2 => FastOp::simple(FastOpcode::Dup2X2),
                Instruction::Swap => FastOp::simple(FastOpcode::Swap),
                Instruction::Iadd => FastOp::simple(FastOpcode::Iadd),
                Instruction::Ladd => FastOp::simple(FastOpcode::Ladd),
                Instruction::Fadd => FastOp::simple(FastOpcode::Fadd),
                Instruction::Dadd => FastOp::simple(FastOpcode::Dadd),
                Instruction::Isub => FastOp::simple(FastOpcode::Isub),
                Instruction::Lsub => FastOp::simple(FastOpcode::Lsub),
                Instruction::Fsub => FastOp::simple(FastOpcode::Fsub),
                Instruction::Dsub => FastOp::simple(FastOpcode::Dsub),
                Instruction::Imul => FastOp::simple(FastOpcode::Imul),
                Instruction::Lmul => FastOp::simple(FastOpcode::Lmul),
                Instruction::Fmul => FastOp::simple(FastOpcode::Fmul),
                Instruction::Dmul => FastOp::simple(FastOpcode::Dmul),
                Instruction::Idiv => FastOp::simple(FastOpcode::Idiv),
                Instruction::Ldiv => FastOp::simple(FastOpcode::Ldiv),
                Instruction::Fdiv => FastOp::simple(FastOpcode::Fdiv),
                Instruction::Ddiv => FastOp::simple(FastOpcode::Ddiv),
                Instruction::Irem => FastOp::simple(FastOpcode::Irem),
                Instruction::Lrem => FastOp::simple(FastOpcode::Lrem),
                Instruction::Frem => FastOp::simple(FastOpcode::Frem),
                Instruction::Drem => FastOp::simple(FastOpcode::Drem),
                Instruction::Ineg => FastOp::simple(FastOpcode::Ineg),
                Instruction::Lneg => FastOp::simple(FastOpcode::Lneg),
                Instruction::Fneg => FastOp::simple(FastOpcode::Fneg),
                Instruction::Dneg => FastOp::simple(FastOpcode::Dneg),
                Instruction::Ishl => FastOp::simple(FastOpcode::Ishl),
                Instruction::Lshl => FastOp::simple(FastOpcode::Lshl),
                Instruction::Ishr => FastOp::simple(FastOpcode::Ishr),
                Instruction::Lshr => FastOp::simple(FastOpcode::Lshr),
                Instruction::Iushr => FastOp::simple(FastOpcode::Iushr),
                Instruction::Lushr => FastOp::simple(FastOpcode::Lushr),
                Instruction::Iand => FastOp::simple(FastOpcode::Iand),
                Instruction::Land => FastOp::simple(FastOpcode::Land),
                Instruction::Ior => FastOp::simple(FastOpcode::Ior),
                Instruction::Lor => FastOp::simple(FastOpcode::Lor),
                Instruction::Ixor => FastOp::simple(FastOpcode::Ixor),
                Instruction::Lxor => FastOp::simple(FastOpcode::Lxor),
                Instruction::Iinc(idx, c) => {
                    FastOp::with_u16_imm(FastOpcode::Iinc, u16::from(*idx), i32::from(*c))
                }
                Instruction::Iinc_w(idx, c) => {
                    FastOp::with_u16_imm(FastOpcode::Iinc, *idx, i32::from(*c))
                }
                Instruction::I2l => FastOp::simple(FastOpcode::I2l),
                Instruction::I2f => FastOp::simple(FastOpcode::I2f),
                Instruction::I2d => FastOp::simple(FastOpcode::I2d),
                Instruction::L2i => FastOp::simple(FastOpcode::L2i),
                Instruction::L2f => FastOp::simple(FastOpcode::L2f),
                Instruction::L2d => FastOp::simple(FastOpcode::L2d),
                Instruction::F2i => FastOp::simple(FastOpcode::F2i),
                Instruction::F2l => FastOp::simple(FastOpcode::F2l),
                Instruction::F2d => FastOp::simple(FastOpcode::F2d),
                Instruction::D2i => FastOp::simple(FastOpcode::D2i),
                Instruction::D2l => FastOp::simple(FastOpcode::D2l),
                Instruction::D2f => FastOp::simple(FastOpcode::D2f),
                Instruction::I2b => FastOp::simple(FastOpcode::I2b),
                Instruction::I2c => FastOp::simple(FastOpcode::I2c),
                Instruction::I2s => FastOp::simple(FastOpcode::I2s),
                Instruction::Lcmp => FastOp::simple(FastOpcode::Lcmp),
                Instruction::Fcmpl => FastOp::simple(FastOpcode::Fcmpl),
                Instruction::Fcmpg => FastOp::simple(FastOpcode::Fcmpg),
                Instruction::Dcmpl => FastOp::simple(FastOpcode::Dcmpl),
                Instruction::Dcmpg => FastOp::simple(FastOpcode::Dcmpg),
                Instruction::Ifeq(_) => FastOp::with_imm(FastOpcode::Ifeq, resolve_target(index)),
                Instruction::Ifne(_) => FastOp::with_imm(FastOpcode::Ifne, resolve_target(index)),
                Instruction::Iflt(_) => FastOp::with_imm(FastOpcode::Iflt, resolve_target(index)),
                Instruction::Ifge(_) => FastOp::with_imm(FastOpcode::Ifge, resolve_target(index)),
                Instruction::Ifgt(_) => FastOp::with_imm(FastOpcode::Ifgt, resolve_target(index)),
                Instruction::Ifle(_) => FastOp::with_imm(FastOpcode::Ifle, resolve_target(index)),
                Instruction::If_icmpeq(_) => {
                    FastOp::with_imm(FastOpcode::IfIcmpeq, resolve_target(index))
                }
                Instruction::If_icmpne(_) => {
                    FastOp::with_imm(FastOpcode::IfIcmpne, resolve_target(index))
                }
                Instruction::If_icmplt(_) => {
                    FastOp::with_imm(FastOpcode::IfIcmplt, resolve_target(index))
                }
                Instruction::If_icmpge(_) => {
                    FastOp::with_imm(FastOpcode::IfIcmpge, resolve_target(index))
                }
                Instruction::If_icmpgt(_) => {
                    FastOp::with_imm(FastOpcode::IfIcmpgt, resolve_target(index))
                }
                Instruction::If_icmple(_) => {
                    FastOp::with_imm(FastOpcode::IfIcmple, resolve_target(index))
                }
                Instruction::If_acmpeq(_) => {
                    FastOp::with_imm(FastOpcode::IfAcmpeq, resolve_target(index))
                }
                Instruction::If_acmpne(_) => {
                    FastOp::with_imm(FastOpcode::IfAcmpne, resolve_target(index))
                }
                Instruction::Goto(_) | Instruction::Goto_w(_) => {
                    FastOp::with_imm(FastOpcode::Goto, resolve_target(index))
                }
                Instruction::Ifnull(_) => {
                    FastOp::with_imm(FastOpcode::Ifnull, resolve_target(index))
                }
                Instruction::Ifnonnull(_) => {
                    FastOp::with_imm(FastOpcode::Ifnonnull, resolve_target(index))
                }
                Instruction::Jsr(addr) => FastOp {
                    op: FastOpcode::Jsr,
                    aux: 3,
                    u16_arg: 0,
                    imm: i32::from(*addr),
                },
                Instruction::Jsr_w(addr) => FastOp {
                    op: FastOpcode::Jsr,
                    aux: 5,
                    u16_arg: 0,
                    imm: *addr,
                },
                Instruction::Ret(idx) => FastOp::with_u16(FastOpcode::Ret, u16::from(*idx)),
                Instruction::Ret_w(idx) => FastOp::with_u16(FastOpcode::Ret, *idx),
                Instruction::Tableswitch(ts) => {
                    let base_pc = instruction_offsets.get(index).copied().unwrap_or(0);
                    let default = resolve_byte_target(base_pc, ts.default);
                    let targets: Box<[u32]> = ts
                        .offsets
                        .iter()
                        .map(|&off| resolve_byte_target(base_pc, off))
                        .collect();
                    let tbl_idx = u16::try_from(table_switches.len()).unwrap_or(u16::MAX);
                    if tbl_idx != u16::MAX {
                        table_switches.push(FastTableSwitch {
                            low: ts.low,
                            high: ts.high,
                            default,
                            targets,
                        });
                    }
                    FastOp::with_u16(FastOpcode::Tableswitch, tbl_idx)
                }
                Instruction::Lookupswitch(ls) => {
                    let base_pc = instruction_offsets.get(index).copied().unwrap_or(0);
                    let default = resolve_byte_target(base_pc, ls.default);
                    let mut keys = Vec::with_capacity(ls.pairs.len());
                    let mut targets = Vec::with_capacity(ls.pairs.len());
                    for (&key, &off) in &ls.pairs {
                        keys.push(key);
                        targets.push(resolve_byte_target(base_pc, off));
                    }
                    let sorted = keys.windows(2).all(|pair| {
                        let [a, b] = pair else { return false };
                        a < b
                    });
                    let lkp_idx = u16::try_from(lookup_switches.len()).unwrap_or(u16::MAX);
                    if lkp_idx != u16::MAX {
                        lookup_switches.push(FastLookupSwitch {
                            default,
                            sorted,
                            keys: keys.into_boxed_slice(),
                            targets: targets.into_boxed_slice(),
                        });
                    }
                    FastOp::with_u16(FastOpcode::Lookupswitch, lkp_idx)
                }
                Instruction::Ireturn => FastOp::simple(FastOpcode::Ireturn),
                Instruction::Lreturn => FastOp::simple(FastOpcode::Lreturn),
                Instruction::Freturn => FastOp::simple(FastOpcode::Freturn),
                Instruction::Dreturn => FastOp::simple(FastOpcode::Dreturn),
                Instruction::Areturn => FastOp::simple(FastOpcode::Areturn),
                Instruction::Return => FastOp::simple(FastOpcode::Return),
                Instruction::Getstatic(idx) => FastOp::with_u16(FastOpcode::Getstatic, *idx),
                Instruction::Putstatic(idx) => FastOp::with_u16(FastOpcode::Putstatic, *idx),
                Instruction::Getfield(idx) => FastOp::with_u16(FastOpcode::Getfield, *idx),
                Instruction::Putfield(idx) => FastOp::with_u16(FastOpcode::Putfield, *idx),
                Instruction::Invokevirtual(idx) => {
                    FastOp::with_u16(FastOpcode::Invokevirtual, *idx)
                }
                Instruction::Invokespecial(idx) => {
                    FastOp::with_u16(FastOpcode::Invokespecial, *idx)
                }
                Instruction::Invokestatic(idx) => FastOp::with_u16(FastOpcode::Invokestatic, *idx),
                Instruction::Invokeinterface(idx, count) => {
                    FastOp::with_aux_u16(FastOpcode::Invokeinterface, *count, *idx)
                }
                Instruction::Invokedynamic(idx) => {
                    FastOp::with_u16(FastOpcode::Invokedynamic, *idx)
                }
                Instruction::New(idx) => FastOp::with_u16(FastOpcode::New, *idx),
                Instruction::Newarray(array_type) => {
                    let aux = match array_type {
                        ArrayType::Boolean => 0,
                        ArrayType::Byte => 1,
                        ArrayType::Char => 2,
                        ArrayType::Float => 3,
                        ArrayType::Double => 4,
                        ArrayType::Short => 5,
                        ArrayType::Int => 6,
                        ArrayType::Long => 7,
                    };
                    FastOp {
                        op: FastOpcode::Newarray,
                        aux,
                        u16_arg: 0,
                        imm: 0,
                    }
                }
                Instruction::Anewarray(idx) => FastOp::with_u16(FastOpcode::Anewarray, *idx),
                Instruction::Arraylength => FastOp::simple(FastOpcode::Arraylength),
                Instruction::Athrow => FastOp::simple(FastOpcode::Athrow),
                Instruction::Checkcast(idx) => FastOp::with_u16(FastOpcode::Checkcast, *idx),
                Instruction::Instanceof(idx) => FastOp::with_u16(FastOpcode::Instanceof, *idx),
                Instruction::Monitorenter => FastOp::simple(FastOpcode::Monitorenter),
                Instruction::Monitorexit => FastOp::simple(FastOpcode::Monitorexit),
                Instruction::Wide => FastOp::simple(FastOpcode::Wide),
                Instruction::Multianewarray(idx, dims) => {
                    FastOp::with_aux_u16(FastOpcode::Multianewarray, *dims, *idx)
                }
            };
            ops.push(fast);
        }

        Self {
            ops: ops.into_boxed_slice(),
            consts64: consts64.into_boxed_slice(),
            table_switches: table_switches.into_boxed_slice(),
            lookup_switches: lookup_switches.into_boxed_slice(),
            max_stack,
            max_locals,
            is_boolean_return,
            has_wide_params,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::JavaStr;

    #[test]
    fn descriptor_flags_matches_full_parser() {
        for desc in [
            "()V",
            "()Z",
            "()[Z",
            "(I)Z",
            "(J)V",
            "(D)Z",
            "([J)V",
            "([[D)Z",
            "(Ljava/lang/Double;)V",
            "(Ljava/lang/Long;Ljava/lang/String;)Z",
            "([Ljava/lang/String;J)V",
            "([[Ljava/lang/Object;ID)Z",
            "(BZCSIFLjava/lang/Object;[I)Ljava/lang/Boolean;",
        ] {
            let java_str = JavaStr::cow_from_str(desc);
            let (params, ret) = FieldType::parse_method_descriptor(&java_str).expect("valid");
            let expected_bool = matches!(ret, Some(FieldType::Base(BaseType::Boolean)));
            let expected_wide = params
                .iter()
                .any(|p| matches!(p, FieldType::Base(BaseType::Long | BaseType::Double)));
            assert_eq!(
                FastCode::descriptor_flags(desc),
                (expected_bool, expected_wide),
                "mismatch for {desc}"
            );
        }
    }

    #[expect(clippy::too_many_lines)]
    #[test]
    fn test_fast_code_build_wide_jsr_switches_and_slow_ldc() {
        use ristretto_classfile::ConstantPool;
        use ristretto_classfile::attributes::{Instruction, LookupSwitch, TableSwitch};

        let mut cp = ConstantPool::new();
        let str_idx = cp.add_string("hello").expect("add string");
        let code = vec![
            Instruction::Ldc(u8::try_from(str_idx).expect("u8")),
            Instruction::Ldc_w(str_idx),
            Instruction::Ldc2_w(str_idx),
            Instruction::Iload_w(300),
            Instruction::Lload_w(301),
            Instruction::Fload_w(302),
            Instruction::Dload_w(303),
            Instruction::Aload_w(304),
            Instruction::Istore_w(300),
            Instruction::Lstore_w(301),
            Instruction::Fstore_w(302),
            Instruction::Dstore_w(303),
            Instruction::Astore_w(304),
            Instruction::Jsr(3),
            Instruction::Jsr_w(5),
            Instruction::Ret(1),
            Instruction::Ret_w(305),
            Instruction::Wide,
            Instruction::Tableswitch(Box::new(TableSwitch {
                default: 4,
                low: 0,
                high: 1,
                offsets: vec![4, 8],
            })),
            Instruction::Lookupswitch(Box::new(LookupSwitch {
                default: 4,
                pairs: indexmap::IndexMap::from([(1, 4), (2, 8)]),
            })),
            Instruction::Goto(1),
            Instruction::Ireturn,
        ];
        let offsets: Vec<u16> = (0..code.len())
            .map(|i| u16::try_from(i * 4).expect("u16"))
            .collect();
        let mut indices = vec![u16::MAX; code.len() * 4 + 4];
        for (i, &off) in offsets.iter().enumerate() {
            indices[usize::from(off)] = u16::try_from(i).expect("u16");
        }
        let branch_targets = vec![u16::MAX; code.len()];
        let params = [FieldType::Base(BaseType::Long)];
        let ret = FieldType::Base(BaseType::Boolean);

        // Build with CP (hits LdcSlow / Ldc2Slow for non-numeric CP entry) AND without CP (None).
        let fc_with_cp = FastCode::build(
            &code,
            &offsets,
            &indices,
            &branch_targets,
            Some(&cp),
            8,
            400,
            &params,
            Some(&ret),
        );
        assert_eq!(fc_with_cp.ops.len(), code.len());
        assert!(fc_with_cp.is_boolean_return);
        assert!(fc_with_cp.has_wide_params);
        assert_eq!(fc_with_cp.table_switches.len(), 1);
        assert_eq!(fc_with_cp.lookup_switches.len(), 1);

        // Also build with CP = None to hit Ldc2Slow fallback when constant_pool is None.
        let fc_no_cp = FastCode::build(
            &[Instruction::Ldc2_w(1), Instruction::Return],
            &[0, 3],
            &[0, u16::MAX, u16::MAX, 1],
            &[u16::MAX, u16::MAX],
            None,
            2,
            0,
            &[],
            None,
        );
        assert_eq!(fc_no_cp.ops[0].op, FastOpcode::Ldc2Slow);

        // Comprehensive instruction coverage across all FastOpcode lowerings & CP constant types.
        let mut full_cp = ConstantPool::new();
        let int_idx = full_cp.add_integer(42).expect("int");
        let float_idx = full_cp.add_float(1.5).expect("float");
        let long_idx = full_cp.add_long(99).expect("long");
        let double_idx = full_cp.add_double(2.5).expect("double");
        let cls_idx = full_cp.add_class("java/lang/Object").expect("class");
        let utf8_idx = full_cp.add_utf8("other").expect("utf8");
        let all_code = vec![
            Instruction::Nop,
            Instruction::Breakpoint,
            Instruction::Impdep1,
            Instruction::Impdep2,
            Instruction::Aconst_null,
            Instruction::Iconst_m1,
            Instruction::Iconst_0,
            Instruction::Iconst_1,
            Instruction::Iconst_2,
            Instruction::Iconst_3,
            Instruction::Iconst_4,
            Instruction::Iconst_5,
            Instruction::Bipush(7),
            Instruction::Sipush(300),
            Instruction::Fconst_0,
            Instruction::Fconst_1,
            Instruction::Fconst_2,
            Instruction::Lconst_0,
            Instruction::Lconst_1,
            Instruction::Dconst_0,
            Instruction::Dconst_1,
            Instruction::Ldc(u8::try_from(int_idx).expect("u8")),
            Instruction::Ldc(u8::try_from(float_idx).expect("u8")),
            Instruction::Ldc(u8::try_from(cls_idx).expect("u8")),
            Instruction::Ldc(u8::try_from(utf8_idx).expect("u8")),
            Instruction::Ldc_w(int_idx),
            Instruction::Ldc_w(float_idx),
            Instruction::Ldc_w(cls_idx),
            Instruction::Ldc_w(utf8_idx),
            Instruction::Ldc2_w(long_idx),
            Instruction::Ldc2_w(double_idx),
            Instruction::Ldc2_w(utf8_idx),
            Instruction::Iload(0),
            Instruction::Iload_0,
            Instruction::Iload_1,
            Instruction::Iload_2,
            Instruction::Iload_3,
            Instruction::Lload(0),
            Instruction::Lload_0,
            Instruction::Lload_1,
            Instruction::Lload_2,
            Instruction::Lload_3,
            Instruction::Fload(0),
            Instruction::Fload_0,
            Instruction::Fload_1,
            Instruction::Fload_2,
            Instruction::Fload_3,
            Instruction::Dload(0),
            Instruction::Dload_0,
            Instruction::Dload_1,
            Instruction::Dload_2,
            Instruction::Dload_3,
            Instruction::Aload(0),
            Instruction::Aload_0,
            Instruction::Aload_1,
            Instruction::Aload_2,
            Instruction::Aload_3,
            Instruction::Iaload,
            Instruction::Laload,
            Instruction::Faload,
            Instruction::Daload,
            Instruction::Aaload,
            Instruction::Baload,
            Instruction::Caload,
            Instruction::Saload,
            Instruction::Istore(0),
            Instruction::Istore_0,
            Instruction::Istore_1,
            Instruction::Istore_2,
            Instruction::Istore_3,
            Instruction::Lstore(0),
            Instruction::Lstore_0,
            Instruction::Lstore_1,
            Instruction::Lstore_2,
            Instruction::Lstore_3,
            Instruction::Fstore(0),
            Instruction::Fstore_0,
            Instruction::Fstore_1,
            Instruction::Fstore_2,
            Instruction::Fstore_3,
            Instruction::Dstore(0),
            Instruction::Dstore_0,
            Instruction::Dstore_1,
            Instruction::Dstore_2,
            Instruction::Dstore_3,
            Instruction::Astore(0),
            Instruction::Astore_0,
            Instruction::Astore_1,
            Instruction::Astore_2,
            Instruction::Astore_3,
            Instruction::Iastore,
            Instruction::Lastore,
            Instruction::Fastore,
            Instruction::Dastore,
            Instruction::Aastore,
            Instruction::Bastore,
            Instruction::Castore,
            Instruction::Sastore,
            Instruction::Pop,
            Instruction::Pop2,
            Instruction::Dup,
            Instruction::Dup_x1,
            Instruction::Dup_x2,
            Instruction::Dup2,
            Instruction::Dup2_x1,
            Instruction::Dup2_x2,
            Instruction::Swap,
            Instruction::Iadd,
            Instruction::Ladd,
            Instruction::Fadd,
            Instruction::Dadd,
            Instruction::Isub,
            Instruction::Lsub,
            Instruction::Fsub,
            Instruction::Dsub,
            Instruction::Imul,
            Instruction::Lmul,
            Instruction::Fmul,
            Instruction::Dmul,
            Instruction::Idiv,
            Instruction::Ldiv,
            Instruction::Fdiv,
            Instruction::Ddiv,
            Instruction::Irem,
            Instruction::Lrem,
            Instruction::Frem,
            Instruction::Drem,
            Instruction::Ineg,
            Instruction::Lneg,
            Instruction::Fneg,
            Instruction::Dneg,
            Instruction::Ishl,
            Instruction::Lshl,
            Instruction::Ishr,
            Instruction::Lshr,
            Instruction::Iushr,
            Instruction::Lushr,
            Instruction::Iand,
            Instruction::Land,
            Instruction::Ior,
            Instruction::Lor,
            Instruction::Ixor,
            Instruction::Lxor,
            Instruction::Iinc(0, 1),
            Instruction::Iinc_w(1, -2),
            Instruction::I2l,
            Instruction::I2f,
            Instruction::I2d,
            Instruction::L2i,
            Instruction::L2f,
            Instruction::L2d,
            Instruction::F2i,
            Instruction::F2l,
            Instruction::F2d,
            Instruction::D2i,
            Instruction::D2l,
            Instruction::D2f,
            Instruction::I2b,
            Instruction::I2c,
            Instruction::I2s,
            Instruction::Lcmp,
            Instruction::Fcmpl,
            Instruction::Fcmpg,
            Instruction::Dcmpl,
            Instruction::Dcmpg,
            Instruction::Ifeq(0),
            Instruction::Ifne(0),
            Instruction::Iflt(0),
            Instruction::Ifge(0),
            Instruction::Ifgt(0),
            Instruction::Ifle(0),
            Instruction::If_icmpeq(0),
            Instruction::If_icmpne(0),
            Instruction::If_icmplt(0),
            Instruction::If_icmpge(0),
            Instruction::If_icmpgt(0),
            Instruction::If_icmple(0),
            Instruction::If_acmpeq(0),
            Instruction::If_acmpne(0),
            Instruction::Goto_w(0),
            Instruction::Ifnull(0),
            Instruction::Ifnonnull(0),
            Instruction::Lreturn,
            Instruction::Freturn,
            Instruction::Dreturn,
            Instruction::Areturn,
            Instruction::Return,
            Instruction::Getstatic(1),
            Instruction::Putstatic(1),
            Instruction::Getfield(1),
            Instruction::Putfield(1),
            Instruction::Invokevirtual(1),
            Instruction::Invokespecial(1),
            Instruction::Invokestatic(1),
            Instruction::Invokeinterface(1, 2),
            Instruction::Invokedynamic(1),
            Instruction::New(1),
            Instruction::Newarray(ArrayType::Boolean),
            Instruction::Newarray(ArrayType::Byte),
            Instruction::Newarray(ArrayType::Char),
            Instruction::Newarray(ArrayType::Float),
            Instruction::Newarray(ArrayType::Double),
            Instruction::Newarray(ArrayType::Short),
            Instruction::Newarray(ArrayType::Int),
            Instruction::Newarray(ArrayType::Long),
            Instruction::Anewarray(1),
            Instruction::Arraylength,
            Instruction::Athrow,
            Instruction::Checkcast(1),
            Instruction::Instanceof(1),
            Instruction::Monitorenter,
            Instruction::Monitorexit,
            Instruction::Multianewarray(1, 2),
        ];
        let all_offs: Vec<u16> = (0..all_code.len())
            .map(|i| u16::try_from(i).expect("u16"))
            .collect();
        let all_targets: Vec<u16> = vec![0; all_code.len()];
        let fc_all = FastCode::build_with_flags(
            &all_code,
            &all_offs,
            &all_offs,
            &all_targets,
            Some(&full_cp),
            8,
            8,
            false,
            false,
        );
        assert_eq!(fc_all.ops.len(), all_code.len());
    }
}
