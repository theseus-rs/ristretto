use super::Instruction;
use crate::ConstantPool;
use crate::error::Result;
use std::fmt;

impl Instruction {
    /// Get a formatted string representation of the instruction.
    ///
    /// # Errors
    ///
    /// Returns an error if the constant pool index is invalid.
    pub fn to_formatted_string(&self, constant_pool: &ConstantPool<'_>) -> Result<String> {
        let value = match self {
            Self::Ldc(index) => {
                let index = u16::from(*index);
                let detail = constant_pool.try_get_formatted_string(index)?;
                format!("{self} // {detail}")
            }
            Self::Ldc_w(index)
            | Self::Ldc2_w(index)
            | Self::Getstatic(index)
            | Self::Putstatic(index)
            | Self::Getfield(index)
            | Self::Putfield(index)
            | Self::Invokevirtual(index)
            | Self::Invokespecial(index)
            | Self::Invokestatic(index)
            | Self::Invokeinterface(index, _)
            | Self::Invokedynamic(index)
            | Self::New(index)
            | Self::Anewarray(index)
            | Self::Multianewarray(index, _)
            | Self::Checkcast(index)
            | Self::Instanceof(index) => {
                let detail = constant_pool.try_get_formatted_string(*index)?;
                format!("{self} // {detail}")
            }
            _ => self.to_string(),
        };
        Ok(value)
    }

    /// Display branch destinations relative to the start of the code array, without
    /// changing the signed displacements stored in the instruction.
    pub(crate) fn display_at(&self, byte_offset: usize) -> impl fmt::Display + '_ {
        InstructionDisplay {
            instruction: self,
            byte_offset,
        }
    }
}

struct InstructionDisplay<'a> {
    instruction: &'a Instruction,
    byte_offset: usize,
}

impl fmt::Display for Instruction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.display_at(0).fmt(f)
    }
}

impl fmt::Display for InstructionDisplay<'_> {
    #[expect(clippy::too_many_lines)]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let byte_offset = i128::try_from(self.byte_offset).map_err(|_| fmt::Error)?;
        match self.instruction {
            Instruction::Nop => write!(f, "nop"),
            Instruction::Aconst_null => write!(f, "aconst_null"),
            Instruction::Iconst_m1 => write!(f, "iconst_m1"),
            Instruction::Iconst_0 => write!(f, "iconst_0"),
            Instruction::Iconst_1 => write!(f, "iconst_1"),
            Instruction::Iconst_2 => write!(f, "iconst_2"),
            Instruction::Iconst_3 => write!(f, "iconst_3"),
            Instruction::Iconst_4 => write!(f, "iconst_4"),
            Instruction::Iconst_5 => write!(f, "iconst_5"),
            Instruction::Lconst_0 => write!(f, "lconst_0"),
            Instruction::Lconst_1 => write!(f, "lconst_1"),
            Instruction::Fconst_0 => write!(f, "fconst_0"),
            Instruction::Fconst_1 => write!(f, "fconst_1"),
            Instruction::Fconst_2 => write!(f, "fconst_2"),
            Instruction::Dconst_0 => write!(f, "dconst_0"),
            Instruction::Dconst_1 => write!(f, "dconst_1"),
            Instruction::Bipush(value) => write!(f, "bipush {value}"),
            Instruction::Sipush(value) => write!(f, "sipush {value}"),
            Instruction::Ldc(value) => write!(f, "ldc #{value}"),
            Instruction::Ldc_w(value) => write!(f, "ldc_w #{value}"),
            Instruction::Ldc2_w(value) => write!(f, "ldc2_w #{value}"),
            Instruction::Iload(value) => write!(f, "iload {value}"),
            Instruction::Lload(value) => write!(f, "lload {value}"),
            Instruction::Fload(value) => write!(f, "fload {value}"),
            Instruction::Dload(value) => write!(f, "dload {value}"),
            Instruction::Aload(value) => write!(f, "aload {value}"),
            Instruction::Iload_0 => write!(f, "iload_0"),
            Instruction::Iload_1 => write!(f, "iload_1"),
            Instruction::Iload_2 => write!(f, "iload_2"),
            Instruction::Iload_3 => write!(f, "iload_3"),
            Instruction::Lload_0 => write!(f, "lload_0"),
            Instruction::Lload_1 => write!(f, "lload_1"),
            Instruction::Lload_2 => write!(f, "lload_2"),
            Instruction::Lload_3 => write!(f, "lload_3"),
            Instruction::Fload_0 => write!(f, "fload_0"),
            Instruction::Fload_1 => write!(f, "fload_1"),
            Instruction::Fload_2 => write!(f, "fload_2"),
            Instruction::Fload_3 => write!(f, "fload_3"),
            Instruction::Dload_0 => write!(f, "dload_0"),
            Instruction::Dload_1 => write!(f, "dload_1"),
            Instruction::Dload_2 => write!(f, "dload_2"),
            Instruction::Dload_3 => write!(f, "dload_3"),
            Instruction::Aload_0 => write!(f, "aload_0"),
            Instruction::Aload_1 => write!(f, "aload_1"),
            Instruction::Aload_2 => write!(f, "aload_2"),
            Instruction::Aload_3 => write!(f, "aload_3"),
            Instruction::Iaload => write!(f, "iaload"),
            Instruction::Laload => write!(f, "laload"),
            Instruction::Faload => write!(f, "faload"),
            Instruction::Daload => write!(f, "daload"),
            Instruction::Aaload => write!(f, "aaload"),
            Instruction::Baload => write!(f, "baload"),
            Instruction::Caload => write!(f, "caload"),
            Instruction::Saload => write!(f, "saload"),
            Instruction::Istore(value) => write!(f, "istore {value}"),
            Instruction::Lstore(value) => write!(f, "lstore {value}"),
            Instruction::Fstore(value) => write!(f, "fstore {value}"),
            Instruction::Dstore(value) => write!(f, "dstore {value}"),
            Instruction::Astore(value) => write!(f, "astore {value}"),
            Instruction::Istore_0 => write!(f, "istore_0"),
            Instruction::Istore_1 => write!(f, "istore_1"),
            Instruction::Istore_2 => write!(f, "istore_2"),
            Instruction::Istore_3 => write!(f, "istore_3"),
            Instruction::Lstore_0 => write!(f, "lstore_0"),
            Instruction::Lstore_1 => write!(f, "lstore_1"),
            Instruction::Lstore_2 => write!(f, "lstore_2"),
            Instruction::Lstore_3 => write!(f, "lstore_3"),
            Instruction::Fstore_0 => write!(f, "fstore_0"),
            Instruction::Fstore_1 => write!(f, "fstore_1"),
            Instruction::Fstore_2 => write!(f, "fstore_2"),
            Instruction::Fstore_3 => write!(f, "fstore_3"),
            Instruction::Dstore_0 => write!(f, "dstore_0"),
            Instruction::Dstore_1 => write!(f, "dstore_1"),
            Instruction::Dstore_2 => write!(f, "dstore_2"),
            Instruction::Dstore_3 => write!(f, "dstore_3"),
            Instruction::Astore_0 => write!(f, "astore_0"),
            Instruction::Astore_1 => write!(f, "astore_1"),
            Instruction::Astore_2 => write!(f, "astore_2"),
            Instruction::Astore_3 => write!(f, "astore_3"),
            Instruction::Iastore => write!(f, "iastore"),
            Instruction::Lastore => write!(f, "lastore"),
            Instruction::Fastore => write!(f, "fastore"),
            Instruction::Dastore => write!(f, "dastore"),
            Instruction::Aastore => write!(f, "aastore"),
            Instruction::Bastore => write!(f, "bastore"),
            Instruction::Castore => write!(f, "castore"),
            Instruction::Sastore => write!(f, "sastore"),
            Instruction::Pop => write!(f, "pop"),
            Instruction::Pop2 => write!(f, "pop2"),
            Instruction::Dup => write!(f, "dup"),
            Instruction::Dup_x1 => write!(f, "dup_x1"),
            Instruction::Dup_x2 => write!(f, "dup_x2"),
            Instruction::Dup2 => write!(f, "dup2"),
            Instruction::Dup2_x1 => write!(f, "dup2_x1"),
            Instruction::Dup2_x2 => write!(f, "dup2_x2"),
            Instruction::Swap => write!(f, "swap"),
            Instruction::Iadd => write!(f, "iadd"),
            Instruction::Ladd => write!(f, "ladd"),
            Instruction::Fadd => write!(f, "fadd"),
            Instruction::Dadd => write!(f, "dadd"),
            Instruction::Isub => write!(f, "isub"),
            Instruction::Lsub => write!(f, "lsub"),
            Instruction::Fsub => write!(f, "fsub"),
            Instruction::Dsub => write!(f, "dsub"),
            Instruction::Imul => write!(f, "imul"),
            Instruction::Lmul => write!(f, "lmul"),
            Instruction::Fmul => write!(f, "fmul"),
            Instruction::Dmul => write!(f, "dmul"),
            Instruction::Idiv => write!(f, "idiv"),
            Instruction::Ldiv => write!(f, "ldiv"),
            Instruction::Fdiv => write!(f, "fdiv"),
            Instruction::Ddiv => write!(f, "ddiv"),
            Instruction::Irem => write!(f, "irem"),
            Instruction::Lrem => write!(f, "lrem"),
            Instruction::Frem => write!(f, "frem"),
            Instruction::Drem => write!(f, "drem"),
            Instruction::Ineg => write!(f, "ineg"),
            Instruction::Lneg => write!(f, "lneg"),
            Instruction::Fneg => write!(f, "fneg"),
            Instruction::Dneg => write!(f, "dneg"),
            Instruction::Ishl => write!(f, "ishl"),
            Instruction::Lshl => write!(f, "lshl"),
            Instruction::Ishr => write!(f, "ishr"),
            Instruction::Lshr => write!(f, "lshr"),
            Instruction::Iushr => write!(f, "iushr"),
            Instruction::Lushr => write!(f, "lushr"),
            Instruction::Iand => write!(f, "iand"),
            Instruction::Land => write!(f, "land"),
            Instruction::Ior => write!(f, "ior"),
            Instruction::Lor => write!(f, "lor"),
            Instruction::Ixor => write!(f, "ixor"),
            Instruction::Lxor => write!(f, "lxor"),
            Instruction::Iinc(value1, value2) => write!(f, "iinc {value1}, {value2}"),
            Instruction::I2l => write!(f, "i2l"),
            Instruction::I2f => write!(f, "i2f"),
            Instruction::I2d => write!(f, "i2d"),
            Instruction::L2i => write!(f, "l2i"),
            Instruction::L2f => write!(f, "l2f"),
            Instruction::L2d => write!(f, "l2d"),
            Instruction::F2i => write!(f, "f2i"),
            Instruction::F2l => write!(f, "f2l"),
            Instruction::F2d => write!(f, "f2d"),
            Instruction::D2i => write!(f, "d2i"),
            Instruction::D2l => write!(f, "d2l"),
            Instruction::D2f => write!(f, "d2f"),
            Instruction::I2b => write!(f, "i2b"),
            Instruction::I2c => write!(f, "i2c"),
            Instruction::I2s => write!(f, "i2s"),
            Instruction::Lcmp => write!(f, "lcmp"),
            Instruction::Fcmpl => write!(f, "fcmpl"),
            Instruction::Fcmpg => write!(f, "fcmpg"),
            Instruction::Dcmpl => write!(f, "dcmpl"),
            Instruction::Dcmpg => write!(f, "dcmpg"),
            Instruction::Ifeq(value) => write!(f, "ifeq {}", byte_offset + i128::from(*value)),
            Instruction::Ifne(value) => write!(f, "ifne {}", byte_offset + i128::from(*value)),
            Instruction::Iflt(value) => write!(f, "iflt {}", byte_offset + i128::from(*value)),
            Instruction::Ifge(value) => write!(f, "ifge {}", byte_offset + i128::from(*value)),
            Instruction::Ifgt(value) => write!(f, "ifgt {}", byte_offset + i128::from(*value)),
            Instruction::Ifle(value) => write!(f, "ifle {}", byte_offset + i128::from(*value)),
            Instruction::If_icmpeq(value) => {
                write!(f, "if_icmpeq {}", byte_offset + i128::from(*value))
            }
            Instruction::If_icmpne(value) => {
                write!(f, "if_icmpne {}", byte_offset + i128::from(*value))
            }
            Instruction::If_icmplt(value) => {
                write!(f, "if_icmplt {}", byte_offset + i128::from(*value))
            }
            Instruction::If_icmpge(value) => {
                write!(f, "if_icmpge {}", byte_offset + i128::from(*value))
            }
            Instruction::If_icmpgt(value) => {
                write!(f, "if_icmpgt {}", byte_offset + i128::from(*value))
            }
            Instruction::If_icmple(value) => {
                write!(f, "if_icmple {}", byte_offset + i128::from(*value))
            }
            Instruction::If_acmpeq(value) => {
                write!(f, "if_acmpeq {}", byte_offset + i128::from(*value))
            }
            Instruction::If_acmpne(value) => {
                write!(f, "if_acmpne {}", byte_offset + i128::from(*value))
            }
            Instruction::Goto(value) => write!(f, "goto {}", byte_offset + i128::from(*value)),
            Instruction::Jsr(value) => write!(f, "jsr {}", byte_offset + i128::from(*value)),
            Instruction::Ret(value) => write!(f, "ret {value}"),
            Instruction::Tableswitch(table_switch) => {
                let width = 12;
                let low = table_switch.low;
                let high = table_switch.high;
                writeln!(f, "tableswitch {{ // {low} to {high}")?;
                for (i, offset) in table_switch.offsets.iter().enumerate() {
                    let value = table_switch.low + i32::try_from(i).map_err(|_| fmt::Error)?;
                    let target = byte_offset + i128::from(*offset);
                    writeln!(f, "        {value:>width$}: {target}")?;
                }
                let default = byte_offset + i128::from(table_switch.default);
                writeln!(f, "        {:>width$}: {default}", "default")?;
                write!(f, "        }}")
            }
            Instruction::Lookupswitch(lookup_switch) => {
                let width = 12;
                writeln!(f, "lookupswitch {{ // {}", lookup_switch.pairs.len())?;
                for pair in &lookup_switch.pairs {
                    let (value, offset) = pair;
                    let target = byte_offset + i128::from(*offset);
                    writeln!(f, "        {value:>width$}: {target}")?;
                }
                let default = byte_offset + i128::from(lookup_switch.default);
                writeln!(f, "        {:>width$}: {default}", "default")?;
                write!(f, "        }}")
            }
            Instruction::Ireturn => write!(f, "ireturn"),
            Instruction::Lreturn => write!(f, "lreturn"),
            Instruction::Freturn => write!(f, "freturn"),
            Instruction::Dreturn => write!(f, "dreturn"),
            Instruction::Areturn => write!(f, "areturn"),
            Instruction::Return => write!(f, "return"),
            Instruction::Getstatic(value) => write!(f, "getstatic #{value}"),
            Instruction::Putstatic(value) => write!(f, "putstatic #{value}"),
            Instruction::Getfield(value) => write!(f, "getfield #{value}"),
            Instruction::Putfield(value) => write!(f, "putfield #{value}"),
            Instruction::Invokevirtual(value) => write!(f, "invokevirtual #{value}"),
            Instruction::Invokespecial(value) => write!(f, "invokespecial #{value}"),
            Instruction::Invokestatic(value) => write!(f, "invokestatic #{value}"),
            Instruction::Invokeinterface(value, count) => {
                write!(f, "invokeinterface #{value}, {count}")
            }
            Instruction::Invokedynamic(value) => write!(f, "invokedynamic #{value}"),
            Instruction::New(value) => write!(f, "new #{value}"),
            Instruction::Newarray(value) => write!(f, "newarray {value}"),
            Instruction::Anewarray(value) => write!(f, "anewarray #{value}"),
            Instruction::Arraylength => write!(f, "arraylength"),
            Instruction::Athrow => write!(f, "athrow"),
            Instruction::Checkcast(value) => write!(f, "checkcast #{value}"),
            Instruction::Instanceof(value) => write!(f, "instanceof #{value}"),
            Instruction::Monitorenter => write!(f, "monitorenter"),
            Instruction::Monitorexit => write!(f, "monitorexit"),
            Instruction::Wide => write!(f, "wide"),
            Instruction::Multianewarray(value, dim) => write!(f, "multianewarray #{value}, {dim}"),
            Instruction::Ifnull(value) => write!(f, "ifnull {}", byte_offset + i128::from(*value)),
            Instruction::Ifnonnull(value) => {
                write!(f, "ifnonnull {}", byte_offset + i128::from(*value))
            }
            Instruction::Goto_w(value) => write!(f, "goto_w {}", byte_offset + i128::from(*value)),
            Instruction::Jsr_w(value) => write!(f, "jsr_w {}", byte_offset + i128::from(*value)),
            Instruction::Breakpoint => write!(f, "breakpoint"),
            Instruction::Impdep1 => write!(f, "impdep1"),
            Instruction::Impdep2 => write!(f, "impdep2"),
            // Wide instructions
            Instruction::Iload_w(value) => write!(f, "iload_w {value}"),
            Instruction::Lload_w(value) => write!(f, "lload_w {value}"),
            Instruction::Fload_w(value) => write!(f, "fload_w {value}"),
            Instruction::Dload_w(value) => write!(f, "dload_w {value}"),
            Instruction::Aload_w(value) => write!(f, "aload_w {value}"),
            Instruction::Istore_w(value) => write!(f, "istore_w {value}"),
            Instruction::Lstore_w(value) => write!(f, "lstore_w {value}"),
            Instruction::Fstore_w(value) => write!(f, "fstore_w {value}"),
            Instruction::Dstore_w(value) => write!(f, "dstore_w {value}"),
            Instruction::Astore_w(value) => write!(f, "astore_w {value}"),
            Instruction::Iinc_w(value1, value2) => {
                write!(f, "iinc_w {value1}, {value2}")
            }
            Instruction::Ret_w(value) => write!(f, "ret_w {value}"),
        }
    }
}
