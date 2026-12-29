use crate::Result;
use ristretto_classfile::attributes::Instruction;
use ristretto_classfile::{BaseType, FieldType, JavaString};

/// Represents an Object type local.
const OBJECT_TYPE: FieldType = FieldType::Object(JavaString::new());

/// Trait to determine if an instruction corresponds to a local variable, and if so, to return its
/// type and index.
pub trait LocalType {
    /// Returns the index and type of the local variable if the instruction corresponds to one.
    fn local_type(&self) -> Result<Option<(usize, FieldType)>>;
}

impl LocalType for Instruction {
    fn local_type(&self) -> Result<Option<(usize, FieldType)>> {
        let local_type = match self {
            Self::Aload_0 | Self::Astore_0 => (0, OBJECT_TYPE),
            Self::Aload_1 | Self::Astore_1 => (1, OBJECT_TYPE),
            Self::Aload_2 | Self::Astore_2 => (2, OBJECT_TYPE),
            Self::Aload_3 | Self::Astore_3 => (3, OBJECT_TYPE),
            Self::Aload(index) | Self::Astore(index) => (usize::from(*index), OBJECT_TYPE),
            Self::Aload_w(index) | Self::Astore_w(index) => (usize::from(*index), OBJECT_TYPE),
            Self::Dload_0 | Self::Dstore_0 => (0, FieldType::Base(BaseType::Double)),
            Self::Dload_1 | Self::Dstore_1 => (1, FieldType::Base(BaseType::Double)),
            Self::Dload_2 | Self::Dstore_2 => (2, FieldType::Base(BaseType::Double)),
            Self::Dload_3 | Self::Dstore_3 => (3, FieldType::Base(BaseType::Double)),
            Self::Dload(index) | Self::Dstore(index) => {
                (usize::from(*index), FieldType::Base(BaseType::Double))
            }
            Self::Dload_w(index) | Self::Dstore_w(index) => {
                (usize::from(*index), FieldType::Base(BaseType::Double))
            }
            Self::Fload_0 | Self::Fstore_0 => (0, FieldType::Base(BaseType::Float)),
            Self::Fload_1 | Self::Fstore_1 => (1, FieldType::Base(BaseType::Float)),
            Self::Fload_2 | Self::Fstore_2 => (2, FieldType::Base(BaseType::Float)),
            Self::Fload_3 | Self::Fstore_3 => (3, FieldType::Base(BaseType::Float)),
            Self::Fload(index) | Self::Fstore(index) => {
                (usize::from(*index), FieldType::Base(BaseType::Float))
            }
            Self::Fload_w(index) | Self::Fstore_w(index) => {
                (usize::from(*index), FieldType::Base(BaseType::Float))
            }
            Self::Iload_0 | Self::Istore_0 => (0, FieldType::Base(BaseType::Int)),
            Self::Iload_1 | Self::Istore_1 => (1, FieldType::Base(BaseType::Int)),
            Self::Iload_2 | Self::Istore_2 => (2, FieldType::Base(BaseType::Int)),
            Self::Iload_3 | Self::Istore_3 => (3, FieldType::Base(BaseType::Int)),
            Self::Iload(index) | Self::Istore(index) | Self::Iinc(index, ..) => {
                (usize::from(*index), FieldType::Base(BaseType::Int))
            }
            Self::Iload_w(index) | Self::Istore_w(index) | Self::Iinc_w(index, ..) => {
                (usize::from(*index), FieldType::Base(BaseType::Int))
            }
            Self::Lload_0 | Self::Lstore_0 => (0, FieldType::Base(BaseType::Long)),
            Self::Lload_1 | Self::Lstore_1 => (1, FieldType::Base(BaseType::Long)),
            Self::Lload_2 | Self::Lstore_2 => (2, FieldType::Base(BaseType::Long)),
            Self::Lload_3 | Self::Lstore_3 => (3, FieldType::Base(BaseType::Long)),
            Self::Lload(index) | Self::Lstore(index) => {
                (usize::from(*index), FieldType::Base(BaseType::Long))
            }
            Self::Lload_w(index) | Self::Lstore_w(index) => {
                (usize::from(*index), FieldType::Base(BaseType::Long))
            }
            _ => return Ok(None),
        };
        Ok(Some(local_type))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_wide_local_types() -> Result<()> {
        assert_eq!(
            Instruction::Aload_w(300).local_type()?,
            Some((300, OBJECT_TYPE))
        );
        assert_eq!(
            Instruction::Astore_w(301).local_type()?,
            Some((301, OBJECT_TYPE))
        );
        assert_eq!(
            Instruction::Dload_w(302).local_type()?,
            Some((302, FieldType::Base(BaseType::Double)))
        );
        assert_eq!(
            Instruction::Fload_w(303).local_type()?,
            Some((303, FieldType::Base(BaseType::Float)))
        );
        assert_eq!(
            Instruction::Lload_w(304).local_type()?,
            Some((304, FieldType::Base(BaseType::Long)))
        );
        assert_eq!(Instruction::Nop.local_type()?, None);
        Ok(())
    }
}
