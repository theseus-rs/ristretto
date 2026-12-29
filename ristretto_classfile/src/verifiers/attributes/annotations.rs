use super::AttributeContext;
use crate::attributes::{
    Annotation, AnnotationElement, Attribute, ParameterAnnotation, TargetType, TypeAnnotation,
};
use crate::class_access_flags::ClassAccessFlags;
use crate::class_file::ClassFile;
use crate::constant::Constant;
use crate::verifiers::error::Result;
use crate::verifiers::error::VerifyError::{
    InvalidConstantPoolIndex, InvalidConstantPoolIndexType, VerificationError,
};

pub(super) fn verify_annotations(
    class_file: &ClassFile<'_>,
    annotations: &[Annotation],
) -> Result<()> {
    for annotation in annotations {
        verify_annotation(class_file, annotation)?;
    }
    Ok(())
}

fn verify_annotation(class_file: &ClassFile<'_>, annotation: &Annotation) -> Result<()> {
    match class_file.constant_pool.get(annotation.type_index) {
        Some(Constant::Utf8(descriptor)) => {
            crate::FieldType::parse_java_str(descriptor)?;
        }
        Some(_) => return Err(InvalidConstantPoolIndexType(annotation.type_index)),
        None => return Err(InvalidConstantPoolIndex(annotation.type_index)),
    }
    for pair in &annotation.elements {
        match class_file.constant_pool.get(pair.name_index) {
            Some(Constant::Utf8(name)) => crate::verifiers::format::member_name(name, true)?,
            Some(_) => return Err(InvalidConstantPoolIndexType(pair.name_index)),
            None => return Err(InvalidConstantPoolIndex(pair.name_index)),
        }
        verify_annotation_element(class_file, &pair.value)?;
    }
    Ok(())
}

pub(super) fn verify_annotation_element(
    class_file: &ClassFile<'_>,
    element: &AnnotationElement,
) -> Result<()> {
    match element {
        AnnotationElement::Byte { const_value_index }
        | AnnotationElement::Char { const_value_index }
        | AnnotationElement::Int { const_value_index }
        | AnnotationElement::Short { const_value_index }
        | AnnotationElement::Boolean { const_value_index } => {
            match class_file.constant_pool.get(*const_value_index) {
                Some(Constant::Integer(_)) => {}
                Some(_) => return Err(InvalidConstantPoolIndexType(*const_value_index)),
                None => return Err(InvalidConstantPoolIndex(*const_value_index)),
            }
        }
        AnnotationElement::Double { const_value_index } => {
            match class_file.constant_pool.get(*const_value_index) {
                Some(Constant::Double(_)) => {}
                Some(_) => return Err(InvalidConstantPoolIndexType(*const_value_index)),
                None => return Err(InvalidConstantPoolIndex(*const_value_index)),
            }
        }
        AnnotationElement::Float { const_value_index } => {
            match class_file.constant_pool.get(*const_value_index) {
                Some(Constant::Float(_)) => {}
                Some(_) => return Err(InvalidConstantPoolIndexType(*const_value_index)),
                None => return Err(InvalidConstantPoolIndex(*const_value_index)),
            }
        }
        AnnotationElement::Long { const_value_index } => {
            match class_file.constant_pool.get(*const_value_index) {
                Some(Constant::Long(_)) => {}
                Some(_) => return Err(InvalidConstantPoolIndexType(*const_value_index)),
                None => return Err(InvalidConstantPoolIndex(*const_value_index)),
            }
        }
        AnnotationElement::String { const_value_index } => {
            match class_file.constant_pool.get(*const_value_index) {
                Some(Constant::Utf8(_)) => {}
                Some(_) => return Err(InvalidConstantPoolIndexType(*const_value_index)),
                None => return Err(InvalidConstantPoolIndex(*const_value_index)),
            }
        }
        AnnotationElement::Enum {
            type_name_index,
            const_name_index,
        } => {
            match class_file.constant_pool.get(*type_name_index) {
                Some(Constant::Utf8(descriptor)) => {
                    crate::FieldType::parse_java_str(descriptor)?;
                }
                Some(_) => return Err(InvalidConstantPoolIndexType(*type_name_index)),
                None => return Err(InvalidConstantPoolIndex(*type_name_index)),
            }
            match class_file.constant_pool.get(*const_name_index) {
                Some(Constant::Utf8(name)) => crate::verifiers::format::member_name(name, false)?,
                Some(_) => return Err(InvalidConstantPoolIndexType(*const_name_index)),
                None => return Err(InvalidConstantPoolIndex(*const_name_index)),
            }
        }
        AnnotationElement::Class { class_info_index } => {
            match class_file.constant_pool.get(*class_info_index) {
                Some(Constant::Utf8(descriptor)) => {
                    // Class literals use return descriptors, including void.class.
                    if descriptor.as_bytes() != b"V" {
                        crate::FieldType::parse_java_str(descriptor)?;
                    }
                }
                Some(_) => return Err(InvalidConstantPoolIndexType(*class_info_index)),
                None => return Err(InvalidConstantPoolIndex(*class_info_index)),
            }
        }
        AnnotationElement::Annotation { annotation } => {
            verify_annotation(class_file, annotation)?;
        }
        AnnotationElement::Array { values } => {
            for element in values {
                verify_annotation_element(class_file, element)?;
            }
        }
    }
    Ok(())
}

pub(super) fn verify_parameter_annotations(
    class_file: &ClassFile<'_>,
    parameter_annotations: &[ParameterAnnotation],
) -> Result<()> {
    for parameter_annotation in parameter_annotations {
        verify_annotations(class_file, &parameter_annotation.annotations)?;
    }
    Ok(())
}

pub(super) fn verify_annotation_target(
    class_file: &ClassFile<'_>,
    context: AttributeContext<'_>,
    target: &TargetType,
) -> Result<()> {
    let tag = target.target_type();
    let valid_location = match context {
        AttributeContext::Class => matches!(tag, 0x00 | 0x10 | 0x11),
        AttributeContext::Field(_) | AttributeContext::RecordComponent => tag == 0x13,
        AttributeContext::Method(_) => matches!(tag, 0x01 | 0x12 | 0x14..=0x17),
        AttributeContext::Code(..) => matches!(tag, 0x40..=0x4B),
    };
    let invalid = || VerificationError {
        context: "Type annotation target".to_string(),
        message: "Invalid target location or index".to_string(),
    };
    if !valid_location {
        return Err(invalid());
    }
    match (context, target) {
        (
            AttributeContext::Class,
            TargetType::SuperType {
                supertype_index, ..
            },
        ) => {
            if *supertype_index == u16::MAX {
                if class_file.super_class == 0
                    || class_file
                        .access_flags
                        .contains(ClassAccessFlags::INTERFACE)
                {
                    return Err(invalid());
                }
            } else if usize::from(*supertype_index) >= class_file.interfaces.len() {
                return Err(invalid());
            }
        }
        (
            AttributeContext::Code(method, _),
            TargetType::Catch {
                exception_table_index,
                ..
            },
        ) => {
            let count = method
                .attributes
                .iter()
                .find_map(|a| match a {
                    Attribute::Code {
                        exception_table, ..
                    } => Some(exception_table.len()),
                    _ => None,
                })
                .unwrap_or(0);
            if usize::from(*exception_table_index) >= count {
                return Err(invalid());
            }
        }
        (
            AttributeContext::Method(method),
            TargetType::Throws {
                throws_type_index, ..
            },
        ) => {
            let count = method
                .attributes
                .iter()
                .find_map(|a| match a {
                    Attribute::Exceptions {
                        exception_indexes, ..
                    } => Some(exception_indexes.len()),
                    _ => None,
                })
                .unwrap_or(0);
            if usize::from(*throws_type_index) >= count {
                return Err(invalid());
            }
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn verify_type_annotations(
    class_file: &ClassFile<'_>,
    context: AttributeContext<'_>,
    type_annotations: &[TypeAnnotation],
    verify_constant_pool: bool,
) -> Result<()> {
    for type_annotation in type_annotations {
        type_annotation.target_type.validate()?;
        verify_annotation_target(class_file, context, &type_annotation.target_type)?;
        for path in &type_annotation.type_path {
            path.validate()?;
        }
        if !verify_constant_pool {
            continue;
        }
        match class_file.constant_pool.get(type_annotation.type_index) {
            Some(Constant::Utf8(descriptor)) => {
                crate::FieldType::parse_java_str(descriptor)?;
            }
            Some(_) => return Err(InvalidConstantPoolIndexType(type_annotation.type_index)),
            None => return Err(InvalidConstantPoolIndex(type_annotation.type_index)),
        }
        for pair in &type_annotation.elements {
            match class_file.constant_pool.get(pair.name_index) {
                Some(Constant::Utf8(name)) => crate::verifiers::format::member_name(name, true)?,
                Some(_) => return Err(InvalidConstantPoolIndexType(pair.name_index)),
                None => return Err(InvalidConstantPoolIndex(pair.name_index)),
            }
            verify_annotation_element(class_file, &pair.value)?;
        }
    }
    Ok(())
}

pub(super) fn verify_annotation_default(
    class_file: &ClassFile<'_>,
    element: &AnnotationElement,
) -> Result<()> {
    verify_annotation_element(class_file, element)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Method;

    #[test]
    fn covers_void_class_literal_throws_target_and_type_annotation_modes() -> Result<()> {
        let mut cf = ClassFile::default();
        let void_idx = cf.constant_pool.add_utf8("V")?;
        let str_idx = cf.constant_pool.add_utf8("Ljava/lang/String;")?;
        let int_idx = cf.constant_pool.add_integer(1)?;
        let exc_name = cf.constant_pool.add_utf8("Exceptions")?;
        let ex_cls = cf.constant_pool.add_class("java/lang/Exception")?;

        // void.class literal (descriptor "V")
        verify_annotation_element(
            &cf,
            &AnnotationElement::Class {
                class_info_index: void_idx,
            },
        )?;

        // TargetType::Throws out of bounds vs valid
        let method = Method {
            attributes: vec![Attribute::Exceptions {
                name_index: exc_name,
                exception_indexes: vec![ex_cls],
            }],
            ..Method::default()
        };
        assert!(
            verify_annotation_target(
                &cf,
                AttributeContext::Method(&method),
                &TargetType::Throws {
                    target_type: 0x17,
                    throws_type_index: 0,
                },
            )
            .is_ok()
        );
        assert!(
            verify_annotation_target(
                &cf,
                AttributeContext::Method(&method),
                &TargetType::Throws {
                    target_type: 0x17,
                    throws_type_index: 1,
                },
            )
            .is_err()
        );

        // verify_type_annotations with verify_constant_pool = false (skips invalid type_index)
        let ta_bad_cp = TypeAnnotation {
            target_type: TargetType::Empty { target_type: 0x14 },
            type_path: vec![],
            type_index: 999,
            elements: vec![],
        };
        verify_type_annotations(
            &cf,
            AttributeContext::Method(&method),
            std::slice::from_ref(&ta_bad_cp),
            false,
        )?;
        assert!(matches!(
            verify_type_annotations(&cf, AttributeContext::Method(&method), &[ta_bad_cp], true),
            Err(InvalidConstantPoolIndex(999))
        ));

        let ta_wrong_type = TypeAnnotation {
            target_type: TargetType::Empty { target_type: 0x14 },
            type_path: vec![],
            type_index: int_idx,
            elements: vec![],
        };
        assert!(matches!(
            verify_type_annotations(
                &cf,
                AttributeContext::Method(&method),
                &[ta_wrong_type],
                true
            ),
            Err(InvalidConstantPoolIndexType(_))
        ));

        let ta_ok = TypeAnnotation {
            target_type: TargetType::Empty { target_type: 0x14 },
            type_path: vec![],
            type_index: str_idx,
            elements: vec![],
        };
        verify_type_annotations(&cf, AttributeContext::Method(&method), &[ta_ok], true)?;

        Ok(())
    }
}
