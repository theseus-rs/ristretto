use super::Instruction;
use crate::{Constant, ConstantPool, Error, FieldType, JavaStr, Result};

impl Instruction {
    /// Calculates the operand stack slots consumed and produced by this instruction.
    ///
    /// # Returns
    ///
    /// Returns `(consumed, produced)`, measured in JVM slots. `long` and `double`
    /// occupy two slots; all other values, including object and array references,
    /// occupy one. For example, `Iadd` returns `(2, 1)` and `Dup` returns `(1, 2)`.
    /// For an instruction that completes normally, the resulting stack height is
    /// `height - consumed + produced`, provided `height >= consumed`.
    ///
    /// Field and invocation effects use descriptors from `constant_pool`.
    /// Invocations consume argument slots plus one receiver slot when applicable
    /// and produce the return type's slot count, or zero for `void`.
    ///
    /// Return instructions and `Athrow` report their required operand slots and
    /// produce zero slots. The caller must terminate the current execution path,
    /// discard its remaining stack, and handle exception-handler stacks separately.
    /// This method does not check stack underflow, operand types or categories,
    /// or control flow.
    ///
    /// # Errors
    ///
    /// Returns an error for reserved opcodes, missing or incompatible constant pool
    /// operands, or invalid descriptors needed to determine slot counts. Full
    /// constant pool structure and class version checks belong to the verifier.
    pub fn stack_effect(&self, constant_pool: &ConstantPool<'_>) -> Result<(u16, u16)> {
        match self {
            Self::Ldc(index) => check_loadable(constant_pool, u16::from(*index), 1)?,
            Self::Ldc_w(index) => check_loadable(constant_pool, *index, 1)?,
            Self::Ldc2_w(index) => check_loadable(constant_pool, *index, 2)?,
            Self::New(index)
            | Self::Anewarray(index)
            | Self::Checkcast(index)
            | Self::Instanceof(index) => {
                constant_pool.try_get_class(*index)?;
            }
            _ => {}
        }
        self.slot_counts(constant_pool)
    }

    // The older stack_delta and max_stack APIs also work on partially built pools
    // when the opcode alone determines the slot counts.
    #[expect(clippy::too_many_lines)]
    pub(in crate::attributes) fn slot_counts(
        &self,
        constant_pool: &ConstantPool<'_>,
    ) -> Result<(u16, u16)> {
        // Exhaustive match: new opcodes must explicitly define their stack effect.
        let effect = match self {
            Self::Nop
            | Self::Iinc(..)
            | Self::Iinc_w(..)
            | Self::Goto(..)
            | Self::Goto_w(..)
            | Self::Ret(..)
            | Self::Ret_w(..)
            | Self::Return => (0, 0),
            Self::Aconst_null
            | Self::Iconst_m1
            | Self::Iconst_0
            | Self::Iconst_1
            | Self::Iconst_2
            | Self::Iconst_3
            | Self::Iconst_4
            | Self::Iconst_5
            | Self::Fconst_0
            | Self::Fconst_1
            | Self::Fconst_2
            | Self::Bipush(..)
            | Self::Sipush(..)
            | Self::Ldc(..)
            | Self::Ldc_w(..)
            | Self::Iload(..)
            | Self::Fload(..)
            | Self::Aload(..)
            | Self::Iload_0
            | Self::Iload_1
            | Self::Iload_2
            | Self::Iload_3
            | Self::Fload_0
            | Self::Fload_1
            | Self::Fload_2
            | Self::Fload_3
            | Self::Aload_0
            | Self::Aload_1
            | Self::Aload_2
            | Self::Aload_3
            | Self::Iload_w(..)
            | Self::Fload_w(..)
            | Self::Aload_w(..)
            | Self::New(..)
            | Self::Jsr(..)
            | Self::Jsr_w(..) => (0, 1),
            Self::Lconst_0
            | Self::Lconst_1
            | Self::Dconst_0
            | Self::Dconst_1
            | Self::Ldc2_w(..)
            | Self::Lload(..)
            | Self::Dload(..)
            | Self::Lload_0
            | Self::Lload_1
            | Self::Lload_2
            | Self::Lload_3
            | Self::Dload_0
            | Self::Dload_1
            | Self::Dload_2
            | Self::Dload_3
            | Self::Lload_w(..)
            | Self::Dload_w(..) => (0, 2),
            Self::Istore(..)
            | Self::Fstore(..)
            | Self::Astore(..)
            | Self::Istore_0
            | Self::Istore_1
            | Self::Istore_2
            | Self::Istore_3
            | Self::Fstore_0
            | Self::Fstore_1
            | Self::Fstore_2
            | Self::Fstore_3
            | Self::Astore_0
            | Self::Astore_1
            | Self::Astore_2
            | Self::Astore_3
            | Self::Istore_w(..)
            | Self::Fstore_w(..)
            | Self::Astore_w(..)
            | Self::Pop
            | Self::Ifeq(..)
            | Self::Ifne(..)
            | Self::Iflt(..)
            | Self::Ifge(..)
            | Self::Ifgt(..)
            | Self::Ifle(..)
            | Self::Ifnull(..)
            | Self::Ifnonnull(..)
            | Self::Tableswitch(..)
            | Self::Lookupswitch(..)
            | Self::Ireturn
            | Self::Freturn
            | Self::Areturn
            | Self::Athrow
            | Self::Monitorenter
            | Self::Monitorexit => (1, 0),
            Self::Lstore(..)
            | Self::Dstore(..)
            | Self::Lstore_0
            | Self::Lstore_1
            | Self::Lstore_2
            | Self::Lstore_3
            | Self::Dstore_0
            | Self::Dstore_1
            | Self::Dstore_2
            | Self::Dstore_3
            | Self::Lstore_w(..)
            | Self::Dstore_w(..)
            | Self::Pop2
            | Self::Lreturn
            | Self::Dreturn
            | Self::If_icmpeq(..)
            | Self::If_icmpne(..)
            | Self::If_icmplt(..)
            | Self::If_icmpge(..)
            | Self::If_icmpgt(..)
            | Self::If_icmple(..)
            | Self::If_acmpeq(..)
            | Self::If_acmpne(..) => (2, 0),
            Self::Iaload
            | Self::Faload
            | Self::Aaload
            | Self::Baload
            | Self::Caload
            | Self::Saload
            | Self::Iadd
            | Self::Fadd
            | Self::Isub
            | Self::Fsub
            | Self::Imul
            | Self::Fmul
            | Self::Idiv
            | Self::Fdiv
            | Self::Irem
            | Self::Frem
            | Self::Ishl
            | Self::Ishr
            | Self::Iushr
            | Self::Iand
            | Self::Ior
            | Self::Ixor
            | Self::Fcmpl
            | Self::Fcmpg
            | Self::L2i
            | Self::L2f
            | Self::D2i
            | Self::D2f => (2, 1),
            Self::Laload
            | Self::Daload
            | Self::Lneg
            | Self::Dneg
            | Self::L2d
            | Self::D2l
            | Self::Swap => (2, 2),
            Self::Iastore
            | Self::Fastore
            | Self::Aastore
            | Self::Bastore
            | Self::Castore
            | Self::Sastore => (3, 0),
            Self::Lastore | Self::Dastore => (4, 0),
            Self::Ladd
            | Self::Dadd
            | Self::Lsub
            | Self::Dsub
            | Self::Lmul
            | Self::Dmul
            | Self::Ldiv
            | Self::Ddiv
            | Self::Lrem
            | Self::Drem
            | Self::Land
            | Self::Lor
            | Self::Lxor => (4, 2),
            Self::Lshl | Self::Lshr | Self::Lushr => (3, 2),
            Self::Lcmp | Self::Dcmpl | Self::Dcmpg => (4, 1),
            Self::Ineg
            | Self::Fneg
            | Self::I2f
            | Self::F2i
            | Self::I2b
            | Self::I2c
            | Self::I2s
            | Self::Newarray(..)
            | Self::Anewarray(..)
            | Self::Arraylength
            | Self::Checkcast(..)
            | Self::Instanceof(..) => (1, 1),
            Self::I2l | Self::I2d | Self::F2l | Self::F2d | Self::Dup => (1, 2),
            Self::Dup_x1 => (2, 3),
            Self::Dup_x2 => (3, 4),
            Self::Dup2 => (2, 4),
            Self::Dup2_x1 => (3, 5),
            Self::Dup2_x2 => (4, 6),
            Self::Getstatic(index)
            | Self::Putstatic(index)
            | Self::Getfield(index)
            | Self::Putfield(index) => {
                let (_, name_and_type) = constant_pool.try_get_field_ref(*index)?;
                let descriptor = descriptor(constant_pool, *name_and_type)?;
                let slots = FieldType::parse_field_descriptor_borrowed(descriptor)?.slot_count();
                match self {
                    Self::Getstatic(..) => (0, slots),
                    Self::Putstatic(..) => (slots, 0),
                    Self::Getfield(..) => (1, slots),
                    _ => (1 + slots, 0),
                }
            }
            Self::Invokevirtual(index)
            | Self::Invokespecial(index)
            | Self::Invokestatic(index)
            | Self::Invokeinterface(index, _)
            | Self::Invokedynamic(index) => {
                let name_and_type = match (self, constant_pool.try_get(*index)?) {
                    (
                        Self::Invokevirtual(_) | Self::Invokespecial(_) | Self::Invokestatic(_),
                        Constant::MethodRef {
                            name_and_type_index,
                            ..
                        },
                    )
                    | (
                        Self::Invokespecial(_) | Self::Invokestatic(_) | Self::Invokeinterface(..),
                        Constant::InterfaceMethodRef {
                            name_and_type_index,
                            ..
                        },
                    )
                    | (
                        Self::Invokedynamic(_),
                        Constant::InvokeDynamic {
                            name_and_type_index,
                            ..
                        },
                    ) => *name_and_type_index,
                    _ => return Err(Error::InvalidConstantPoolIndexType(*index)),
                };
                let has_receiver = !matches!(self, Self::Invokestatic(_) | Self::Invokedynamic(_));
                let effect =
                    invoke_effect(descriptor(constant_pool, name_and_type)?, has_receiver)?;
                if let Self::Invokeinterface(_, count) = self
                    && u16::from(*count) != effect.0
                {
                    return Err(Error::InvalidInstruction(self.code()));
                }
                effect
            }
            Self::Multianewarray(index, dimensions) => {
                let descriptor = constant_pool.try_get_class(*index)?;
                let parsed = FieldType::parse_field_descriptor_borrowed(descriptor)?;
                if *dimensions == 0 || usize::from(*dimensions) > parsed.dimensions {
                    return Err(Error::InvalidInstruction(self.code()));
                }
                (u16::from(*dimensions), 1)
            }
            Self::Wide | Self::Breakpoint | Self::Impdep1 | Self::Impdep2 => {
                return Err(Error::InvalidInstruction(self.code()));
            }
        };
        Ok(effect)
    }
}

fn check_loadable(pool: &ConstantPool<'_>, index: u16, expected: u16) -> Result<()> {
    let slots = match pool.try_get(index)? {
        Constant::Integer(_)
        | Constant::Float(_)
        | Constant::String(_)
        | Constant::Class(_)
        | Constant::MethodHandle { .. }
        | Constant::MethodType { .. } => 1,
        Constant::Long(_) | Constant::Double(_) => 2,
        Constant::Dynamic {
            name_and_type_index,
            ..
        } => {
            let field = descriptor(pool, *name_and_type_index)?;
            FieldType::parse_field_descriptor_borrowed(field)?.slot_count()
        }
        _ => return Err(Error::InvalidConstantPoolIndexType(index)),
    };
    if slots != expected {
        return Err(Error::InvalidConstantPoolIndexType(index));
    }
    Ok(())
}

fn descriptor<'a>(pool: &'a ConstantPool<'_>, name_and_type: u16) -> Result<&'a JavaStr> {
    let (_, index) = pool.try_get_name_and_type(name_and_type)?;
    pool.try_get_utf8(*index)
}

fn invoke_effect(descriptor: &JavaStr, has_receiver: bool) -> Result<(u16, u16)> {
    let info = FieldType::method_descriptor_info(descriptor)?;
    // The parser limits parameter slots to 255, so this sum cannot overflow.
    let consumed = u16::from(has_receiver) + info.parameter_slots;
    if consumed > 255 {
        return Err(Error::InvalidMethodDescriptor(descriptor.to_string()));
    }
    Ok((consumed, u16::from(info.return_slots)))
}
