use crate::Result;
use ristretto_classfile::attributes::Instruction;
use ristretto_classfile::{Constant, ConstantPool, FieldType};

#[derive(Clone, Copy)]
pub(crate) enum CallTarget {
    Static(u16),
    Special(u16),
    Virtual(u16),
    Interface(u16, u8),
}

impl CallTarget {
    pub(crate) fn from_instruction(instruction: &Instruction) -> Option<Self> {
        Some(match instruction {
            Instruction::Invokestatic(index) => Self::Static(*index),
            Instruction::Invokespecial(index) => Self::Special(*index),
            Instruction::Invokevirtual(index) => Self::Virtual(*index),
            Instruction::Invokeinterface(index, count) => Self::Interface(*index, *count),
            _ => return None,
        })
    }

    pub(crate) fn constant_pool_index(self) -> u16 {
        match self {
            Self::Static(index)
            | Self::Special(index)
            | Self::Virtual(index)
            | Self::Interface(index, _) => index,
        }
    }
}

pub(crate) fn call_signature(
    pool: &ConstantPool<'_>,
    target: CallTarget,
) -> Result<(Vec<FieldType>, Option<FieldType>)> {
    let index = target.constant_pool_index();
    let ((
        CallTarget::Interface(..),
        Constant::InterfaceMethodRef {
            name_and_type_index,
            ..
        },
    )
    | (
        CallTarget::Virtual(_),
        Constant::MethodRef {
            name_and_type_index,
            ..
        },
    )
    | (
        CallTarget::Static(_) | CallTarget::Special(_),
        Constant::MethodRef {
            name_and_type_index,
            ..
        }
        | Constant::InterfaceMethodRef {
            name_and_type_index,
            ..
        },
    )) = (target, pool.try_get(index)?)
    else {
        return Err(ristretto_classfile::Error::InvalidConstantPoolIndexType(index).into());
    };
    let (_, descriptor) = pool.try_get_name_and_type(*name_and_type_index)?;
    Ok(FieldType::parse_method_descriptor(
        pool.try_get_utf8(*descriptor)?,
    )?)
}
