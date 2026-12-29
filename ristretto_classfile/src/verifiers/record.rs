//! Record attribute verification according to [JVMS §4.7.30](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.30).
//!
//! This module validates the Record attribute which describes the components
//! of a record class. Record classes were introduced in Java 16.

use crate::JavaStr;
use crate::attributes::Attribute;
use crate::class_file::ClassFile;
use crate::constant::Constant;
use crate::verifiers::error::Result;
use crate::verifiers::error::VerifyError::{
    InvalidConstantPoolIndex, InvalidConstantPoolIndexType, VerificationError,
};

/// Verify the `Record` attribute for a class.
///
/// According to [JVMS §4.7.30](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.30):
/// - The `Record` attribute may appear at most once.
/// - Each component's `name_index` must be a valid `CONSTANT_Utf8_info`.
/// - Each component's `descriptor_index` must be a valid `CONSTANT_Utf8_info`.
/// - Component descriptors must be valid field descriptors.
///
/// # Errors
/// Returns an error if the Record attribute is invalid.
pub(crate) fn verify(
    class_file: &ClassFile<'_>,
    attribute: &Attribute,
    previous: &[Attribute],
) -> Result<()> {
    verify_with_mode(
        class_file,
        attribute,
        previous,
        super::attributes::AttributeVerificationMode::Strict,
    )
}

pub(crate) fn verify_with_mode(
    class_file: &ClassFile<'_>,
    attribute: &Attribute,
    previous: &[Attribute],
    mode: super::attributes::AttributeVerificationMode,
) -> Result<()> {
    let has_record = previous
        .iter()
        .any(|a| matches!(a, Attribute::Record { .. }));

    if let Attribute::Record { records, .. } = attribute {
        if has_record {
            return Err(VerificationError {
                context: "Record".to_string(),
                message: "Multiple Record attributes are not allowed".to_string(),
            });
        }

        // Verify each record component

        for (i, record_component) in records.iter().enumerate() {
            // Verify name_index points to a valid CONSTANT_Utf8_info
            let component_name = match class_file.constant_pool.get(record_component.name_index) {
                Some(Constant::Utf8(name)) => name.clone(),
                Some(_) => {
                    return Err(InvalidConstantPoolIndexType(record_component.name_index));
                }
                None => return Err(InvalidConstantPoolIndex(record_component.name_index)),
            };

            // Verify descriptor_index points to a valid CONSTANT_Utf8_info
            let descriptor = match class_file
                .constant_pool
                .get(record_component.descriptor_index)
            {
                Some(Constant::Utf8(desc)) => desc.clone(),
                Some(_) => {
                    return Err(InvalidConstantPoolIndexType(
                        record_component.descriptor_index,
                    ));
                }
                None => {
                    return Err(InvalidConstantPoolIndex(record_component.descriptor_index));
                }
            };

            super::format::member_name(&component_name, false)?;

            // Validate the descriptor is a valid field descriptor
            let descriptor_str = descriptor.to_str_lossy();
            if !is_valid_field_descriptor(&descriptor_str) {
                return Err(VerificationError {
                    context: "Record".to_string(),
                    message: format!(
                        "Invalid field descriptor '{descriptor}' for record component '{component_name}' at index {i}"
                    ),
                });
            }

            // Recursively verify component attributes
            verify_component_attributes(class_file, &record_component.attributes, i, mode)?;
        }
    }

    Ok(())
}

/// Verify attributes of a record component.
fn verify_component_attributes(
    class_file: &ClassFile<'_>,
    attributes: &[Attribute],
    component_index: usize,
    mode: super::attributes::AttributeVerificationMode,
) -> Result<()> {
    for attribute in attributes {
        match attribute {
            // RuntimeVisibleAnnotations, RuntimeInvisibleAnnotations,
            // RuntimeVisibleTypeAnnotations, RuntimeInvisibleTypeAnnotations,
            // and Unknown attributes are allowed on record components per JVMS
            Attribute::Signature { .. }
            | Attribute::RuntimeVisibleAnnotations { .. }
            | Attribute::RuntimeInvisibleAnnotations { .. }
            | Attribute::RuntimeVisibleTypeAnnotations { .. }
            | Attribute::RuntimeInvisibleTypeAnnotations { .. }
            | Attribute::Unknown { .. } => {}
            // Other attributes are not valid on record components
            other => {
                return Err(VerificationError {
                    context: "Record".to_string(),
                    message: format!(
                        "Invalid attribute '{}' on record component at index {component_index}",
                        other.name()
                    ),
                });
            }
        }
    }
    super::attributes::verify_with_mode(
        class_file,
        attributes,
        super::attributes::AttributeContext::RecordComponent,
        None,
        mode,
    )
}

/// Check if a string is a valid field descriptor according to [JVMS §4.3.2](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.3.2).
fn is_valid_field_descriptor(descriptor: &str) -> bool {
    crate::FieldType::parse_java_str(&JavaStr::cow_from_str(descriptor)).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ClassAccessFlags;
    use crate::attributes::Record;

    fn verify(class_file: &ClassFile<'_>) -> Result<()> {
        for (index, attribute) in class_file.attributes.iter().enumerate() {
            super::verify(class_file, attribute, &class_file.attributes[..index])?;
        }
        Ok(())
    }

    fn create_record_component(
        class_file: &mut ClassFile<'_>,
        name: &str,
        descriptor: &str,
    ) -> Record {
        let name_index = class_file.constant_pool.add_utf8(name).unwrap();
        let descriptor_index = class_file.constant_pool.add_utf8(descriptor).unwrap();
        Record {
            name_index,
            descriptor_index,
            attributes: vec![],
        }
    }

    #[test]
    fn test_valid_record_single_component() {
        let mut class_file = ClassFile {
            access_flags: ClassAccessFlags::FINAL | ClassAccessFlags::SUPER,
            ..Default::default()
        };
        let component = create_record_component(&mut class_file, "name", "Ljava/lang/String;");
        class_file.attributes.push(Attribute::Record {
            name_index: 0,
            records: vec![component],
        });

        assert!(verify(&class_file).is_ok());
    }

    #[test]
    fn test_valid_record_multiple_components() {
        let mut class_file = ClassFile {
            access_flags: ClassAccessFlags::FINAL | ClassAccessFlags::SUPER,
            ..Default::default()
        };
        let component1 = create_record_component(&mut class_file, "x", "I");
        let component2 = create_record_component(&mut class_file, "y", "I");
        let component3 = create_record_component(&mut class_file, "name", "Ljava/lang/String;");
        class_file.attributes.push(Attribute::Record {
            name_index: 0,
            records: vec![component1, component2, component3],
        });

        assert!(verify(&class_file).is_ok());
    }

    #[test]
    fn test_record_empty_components() {
        let mut class_file = ClassFile {
            access_flags: ClassAccessFlags::FINAL | ClassAccessFlags::SUPER,
            ..Default::default()
        };
        class_file.attributes.push(Attribute::Record {
            name_index: 0,
            records: vec![],
        });

        // Empty record is allowed (though unusual)
        assert!(verify(&class_file).is_ok());
    }

    #[test]
    fn test_record_invalid_name_index() {
        let mut class_file = ClassFile::default();
        class_file.attributes.push(Attribute::Record {
            name_index: 0,
            records: vec![Record {
                name_index: 9999,
                descriptor_index: 1,
                attributes: vec![],
            }],
        });

        let result = verify(&class_file);
        assert!(matches!(result, Err(InvalidConstantPoolIndex(9999))));
    }

    #[test]
    fn test_record_wrong_name_index_type() {
        let mut class_file = ClassFile::default();
        let class_index = class_file.constant_pool.add_class("SomeClass").unwrap();
        let descriptor_index = class_file.constant_pool.add_utf8("I").unwrap();
        class_file.attributes.push(Attribute::Record {
            name_index: 0,
            records: vec![Record {
                name_index: class_index,
                descriptor_index,
                attributes: vec![],
            }],
        });

        let result = verify(&class_file);
        assert!(matches!(result, Err(InvalidConstantPoolIndexType(_))));
    }

    #[test]
    fn test_record_invalid_descriptor_index() {
        let mut class_file = ClassFile::default();
        let name_index = class_file.constant_pool.add_utf8("field").unwrap();
        class_file.attributes.push(Attribute::Record {
            name_index: 0,
            records: vec![Record {
                name_index,
                descriptor_index: 9999,
                attributes: vec![],
            }],
        });

        let result = verify(&class_file);
        assert!(matches!(result, Err(InvalidConstantPoolIndex(9999))));
    }

    #[test]
    fn test_record_wrong_descriptor_index_type() {
        let mut class_file = ClassFile::default();
        let name_index = class_file.constant_pool.add_utf8("field").unwrap();
        let class_index = class_file.constant_pool.add_class("SomeClass").unwrap();
        class_file.attributes.push(Attribute::Record {
            name_index: 0,
            records: vec![Record {
                name_index,
                descriptor_index: class_index,
                attributes: vec![],
            }],
        });

        let result = verify(&class_file);
        assert!(matches!(result, Err(InvalidConstantPoolIndexType(_))));
    }

    #[test]
    fn test_record_invalid_descriptor() {
        let mut class_file = ClassFile::default();
        let component = create_record_component(&mut class_file, "field", "InvalidDescriptor");
        class_file.attributes.push(Attribute::Record {
            name_index: 0,
            records: vec![component],
        });

        let message = verify(&class_file).unwrap_err().to_string();
        assert!(message.contains("Invalid field descriptor"));
    }

    #[test]
    fn test_record_duplicate_component_names() {
        let mut class_file = ClassFile::default();
        let component1 = create_record_component(&mut class_file, "name", "Ljava/lang/String;");
        let component2 = create_record_component(&mut class_file, "name", "I");
        class_file.attributes.push(Attribute::Record {
            name_index: 0,
            records: vec![component1, component2],
        });

        assert!(verify(&class_file).is_ok());
    }

    #[test]
    fn test_multiple_record_attributes() {
        let mut class_file = ClassFile::default();
        let component = create_record_component(&mut class_file, "field", "I");
        class_file.attributes.push(Attribute::Record {
            name_index: 0,
            records: vec![component.clone()],
        });
        class_file.attributes.push(Attribute::Record {
            name_index: 0,
            records: vec![component],
        });

        let message = verify(&class_file).unwrap_err().to_string();
        assert!(message.contains("Multiple Record attributes"));
    }

    #[test]
    fn test_no_record_attribute() {
        let class_file = ClassFile::default();
        assert!(verify(&class_file).is_ok());
        assert!(super::verify(&class_file, &Attribute::Deprecated { name_index: 0 }, &[]).is_ok());
    }

    #[test]
    fn test_record_with_signature_attribute() {
        let mut class_file = ClassFile::default();
        let name_index = class_file.constant_pool.add_utf8("items").unwrap();
        let descriptor_index = class_file
            .constant_pool
            .add_utf8("Ljava/util/List;")
            .unwrap();
        let signature_index = class_file
            .constant_pool
            .add_utf8("Ljava/util/List<TT;>;")
            .unwrap();
        let signature_name_index = class_file.constant_pool.add_utf8("Signature").unwrap();

        class_file.attributes.push(Attribute::Record {
            name_index: 0,
            records: vec![Record {
                name_index,
                descriptor_index,
                attributes: vec![Attribute::Signature {
                    name_index: signature_name_index,
                    signature_index,
                }],
            }],
        });

        assert!(verify(&class_file).is_ok());
    }

    #[test]
    fn test_record_with_signature_attribute_index_errors_and_unknown() {
        let mut class_file = ClassFile::default();
        let name_index = class_file.constant_pool.add_utf8("items").unwrap();
        let descriptor_index = class_file
            .constant_pool
            .add_utf8("Ljava/util/List;")
            .unwrap();
        let signature_name_index = class_file.constant_pool.add_utf8("Signature").unwrap();
        let class_index = class_file.constant_pool.add_class("NotUtf8").unwrap();

        let wrong_type = Attribute::Signature {
            name_index: signature_name_index,
            signature_index: class_index,
        };
        assert!(matches!(
            verify_component_attributes(
                &class_file,
                &[wrong_type],
                0,
                super::super::attributes::AttributeVerificationMode::Strict,
            ),
            Err(InvalidConstantPoolIndexType(_))
        ));

        let missing = Attribute::Signature {
            name_index: signature_name_index,
            signature_index: u16::MAX,
        };
        assert_eq!(
            Err(InvalidConstantPoolIndex(u16::MAX)),
            verify_component_attributes(
                &class_file,
                &[missing],
                0,
                super::super::attributes::AttributeVerificationMode::Strict,
            )
        );

        let unknown_name = class_file
            .constant_pool
            .add_utf8("VendorExtension")
            .unwrap();
        class_file.attributes.push(Attribute::Record {
            name_index: 0,
            records: vec![Record {
                name_index,
                descriptor_index,
                attributes: vec![Attribute::Unknown {
                    name_index: unknown_name,
                    info: vec![1, 2, 3],
                }],
            }],
        });
        assert!(verify(&class_file).is_ok());
    }

    #[test]
    fn test_record_with_invalid_component_attribute() {
        let mut class_file = ClassFile::default();
        let component = Record {
            name_index: class_file.constant_pool.add_utf8("field").unwrap(),
            descriptor_index: class_file.constant_pool.add_utf8("I").unwrap(),
            attributes: vec![Attribute::Code {
                name_index: 0,
                max_stack: 0,
                max_locals: 0,
                code: vec![],
                exception_table: vec![],
                attributes: vec![],
            }],
        };
        class_file.attributes.push(Attribute::Record {
            name_index: 0,
            records: vec![component],
        });

        let message = verify(&class_file).unwrap_err().to_string();
        assert!(message.contains("Invalid attribute"));
    }

    // Field descriptor validation tests

    #[test]
    fn test_valid_field_descriptors() {
        assert!(is_valid_field_descriptor("B"));
        assert!(is_valid_field_descriptor("C"));
        assert!(is_valid_field_descriptor("D"));
        assert!(is_valid_field_descriptor("F"));
        assert!(is_valid_field_descriptor("I"));
        assert!(is_valid_field_descriptor("J"));
        assert!(is_valid_field_descriptor("S"));
        assert!(is_valid_field_descriptor("Z"));
        assert!(is_valid_field_descriptor("Ljava/lang/String;"));
        assert!(is_valid_field_descriptor("Ljava/util/List;"));
        assert!(is_valid_field_descriptor("[I"));
        assert!(is_valid_field_descriptor("[[I"));
        assert!(is_valid_field_descriptor("[Ljava/lang/String;"));
        assert!(is_valid_field_descriptor("[[Ljava/lang/Object;"));
    }

    #[test]
    fn test_invalid_field_descriptors() {
        assert!(!is_valid_field_descriptor(""));
        assert!(!is_valid_field_descriptor("V")); // void is not valid for fields
        assert!(!is_valid_field_descriptor("X"));
        assert!(!is_valid_field_descriptor("Ljava/lang/String")); // missing semicolon
        assert!(!is_valid_field_descriptor("L;")); // empty class name
        assert!(is_valid_field_descriptor("Lbad-name;"));
        assert!(!is_valid_field_descriptor("[")); // array with no type
        assert!(!is_valid_field_descriptor("II")); // extra characters
    }

    #[test]
    fn test_record_all_primitive_types() {
        let mut class_file = ClassFile::default();
        let components = vec![
            create_record_component(&mut class_file, "b", "B"),
            create_record_component(&mut class_file, "c", "C"),
            create_record_component(&mut class_file, "d", "D"),
            create_record_component(&mut class_file, "f", "F"),
            create_record_component(&mut class_file, "i", "I"),
            create_record_component(&mut class_file, "j", "J"),
            create_record_component(&mut class_file, "s", "S"),
            create_record_component(&mut class_file, "z", "Z"),
        ];
        class_file.attributes.push(Attribute::Record {
            name_index: 0,
            records: components,
        });

        assert!(verify(&class_file).is_ok());
    }
}
