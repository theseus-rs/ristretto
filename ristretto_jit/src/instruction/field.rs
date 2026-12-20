use crate::Error::InternalError;
use crate::Result;
use cranelift::codegen::ir::{MemFlagsData, Value};
use cranelift::prelude::{FunctionBuilder, InstBuilder, Type, types};
use ristretto_classfile::{ConstantPool, JavaStr};

/// Describes how a field value is represented in JIT code.
#[derive(Clone, Copy)]
pub(crate) enum FieldKind {
    Int,
    Long,
    Float,
    Double,
    Object,
}

impl FieldKind {
    pub(crate) fn bits(self, builder: &mut FunctionBuilder<'_>, value: Value) -> Value {
        match self {
            Self::Int => builder.ins().sextend(types::I64, value),
            Self::Float => {
                let value = builder
                    .ins()
                    .bitcast(types::I32, MemFlagsData::new(), value);
                builder.ins().uextend(types::I64, value)
            }
            Self::Double => builder
                .ins()
                .bitcast(types::I64, MemFlagsData::new(), value),
            Self::Long => value,
            Self::Object => {
                if builder.func.dfg.value_type(value) == types::I32 {
                    builder.ins().uextend(types::I64, value)
                } else {
                    value
                }
            }
        }
    }

    pub(crate) fn value(
        self,
        builder: &mut FunctionBuilder<'_>,
        ptr_type: Type,
        bits: Value,
    ) -> Value {
        match self {
            Self::Int => builder.ins().ireduce(types::I32, bits),
            Self::Float => {
                let value = builder.ins().ireduce(types::I32, bits);
                builder
                    .ins()
                    .bitcast(types::F32, MemFlagsData::new(), value)
            }
            Self::Double => builder.ins().bitcast(types::F64, MemFlagsData::new(), bits),
            Self::Long => bits,
            Self::Object => {
                if ptr_type == types::I32 {
                    builder.ins().ireduce(types::I32, bits)
                } else {
                    bits
                }
            }
        }
    }

    pub(crate) fn from_descriptor(descriptor: &JavaStr) -> Result<Self> {
        let bytes = descriptor.as_bytes();
        let first = bytes.first().copied().ok_or_else(|| {
            InternalError(["empty field descriptor: ", &descriptor.to_str_lossy()].concat())
        })?;
        Ok(match first {
            b'B' | b'C' | b'S' | b'Z' | b'I' => Self::Int,
            b'J' => Self::Long,
            b'F' => Self::Float,
            b'D' => Self::Double,
            b'L' | b'[' => Self::Object,
            _ => {
                return Err(InternalError(
                    ["unsupported field descriptor: ", &descriptor.to_str_lossy()].concat(),
                ));
            }
        })
    }
}

/// Resolves the field descriptor string for a `CONSTANT_Fieldref_info` entry.
pub(crate) fn resolve_field_descriptor<'a>(
    constant_pool: &'a ConstantPool<'_>,
    cp_field_ref_index: u16,
) -> Result<&'a JavaStr> {
    let (_class_index, name_and_type_index) =
        constant_pool.try_get_field_ref(cp_field_ref_index)?;
    let (_name_index, descriptor_index) =
        constant_pool.try_get_name_and_type(*name_and_type_index)?;
    Ok(constant_pool.try_get_utf8(*descriptor_index)?)
}
