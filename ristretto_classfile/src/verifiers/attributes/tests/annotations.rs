use super::super::AttributeContext;
use super::super::annotations::{verify_annotation_element, verify_annotation_target};
use super::{create_class_file, verify};
use crate::attributes::{
    Annotation, AnnotationElement, AnnotationValuePair, Attribute, ExceptionTableEntry, Exports,
    ExportsFlags, InnerClass, MethodParameter, MethodParameterAccessFlags, ModuleAccessFlags,
    NestedClassAccessFlags, ParameterAnnotation, Requires, RequiresFlags, TargetType,
    TypeAnnotation,
};
use crate::class_access_flags::ClassAccessFlags;
use crate::class_file::ClassFile;
use crate::constant::Constant;
use crate::constant_pool::ConstantPool;
use crate::field::Field;
use crate::method::Method;
use crate::verifiers::error::VerifyError::{
    InvalidConstantPoolIndex, InvalidConstantPoolIndexType,
};
use crate::{BaseType, FieldAccessFlags, FieldType};

#[test]
fn test_verify_annotations() {
    let constants = vec![
        Constant::utf8("LAnnotation;"),
        Constant::utf8("name"),
        Constant::Integer(42),
    ];
    let class_file = create_class_file(constants);
    let annotation = Annotation {
        type_index: 1,
        elements: vec![AnnotationValuePair {
            name_index: 2,
            value: AnnotationElement::Int {
                const_value_index: 3,
            },
        }],
    };
    let attribute = Attribute::RuntimeVisibleAnnotations {
        name_index: 0,
        annotations: vec![annotation.clone()],
    };
    let context = AttributeContext::Class;

    assert!(verify(&class_file, std::slice::from_ref(&attribute), context).is_ok());

    let annotation_invalid_type = Annotation {
        type_index: 3,
        ..annotation.clone()
    };
    let attribute_invalid_type = Attribute::RuntimeVisibleAnnotations {
        name_index: 0,
        annotations: vec![annotation_invalid_type],
    };
    assert!(matches!(
        verify(&class_file, &[attribute_invalid_type], context),
        Err(InvalidConstantPoolIndexType(3))
    ));

    let annotation_invalid_name = Annotation {
        elements: vec![AnnotationValuePair {
            name_index: 3,
            value: AnnotationElement::Int {
                const_value_index: 3,
            },
        }],
        ..annotation
    };
    let attribute_invalid_name = Attribute::RuntimeVisibleAnnotations {
        name_index: 0,
        annotations: vec![annotation_invalid_name],
    };
    assert!(matches!(
        verify(&class_file, &[attribute_invalid_name], context),
        Err(InvalidConstantPoolIndexType(3))
    ));

    let annotation_invalid_value = Annotation {
        elements: vec![AnnotationValuePair {
            name_index: 2,
            value: AnnotationElement::Int {
                const_value_index: 1,
            },
        }],
        ..annotation
    };
    let attribute_invalid_value = Attribute::RuntimeVisibleAnnotations {
        name_index: 0,
        annotations: vec![annotation_invalid_value],
    };
    assert!(matches!(
        verify(&class_file, &[attribute_invalid_value], context),
        Err(InvalidConstantPoolIndexType(1))
    ));
}

#[test]
fn test_verify_annotation_nested_invalid_values() {
    let class_file = create_class_file(vec![
        Constant::utf8("LAnnotation;"),
        Constant::utf8("name"),
        Constant::Integer(42),
    ]);
    let annotation = Annotation {
        type_index: 1,
        elements: Vec::new(),
    };
    let context = AttributeContext::Class;
    let nested_invalid_value = Annotation {
        elements: vec![AnnotationValuePair {
            name_index: 2,
            value: AnnotationElement::Annotation {
                annotation: Annotation {
                    type_index: 3,
                    elements: Vec::new(),
                },
            },
        }],
        ..annotation
    };
    assert!(matches!(
        verify(
            &class_file,
            &[Attribute::RuntimeVisibleAnnotations {
                name_index: 0,
                annotations: vec![nested_invalid_value],
            }],
            context,
        ),
        Err(InvalidConstantPoolIndexType(3))
    ));

    let array_invalid_value = Annotation {
        elements: vec![AnnotationValuePair {
            name_index: 2,
            value: AnnotationElement::Array {
                values: vec![AnnotationElement::Int {
                    const_value_index: 1,
                }],
            },
        }],
        ..annotation
    };
    assert!(matches!(
        verify(
            &class_file,
            &[Attribute::RuntimeVisibleAnnotations {
                name_index: 0,
                annotations: vec![array_invalid_value],
            }],
            context,
        ),
        Err(InvalidConstantPoolIndexType(1))
    ));
}

#[test]
fn test_verify_parameter_annotations() {
    let attribute = Attribute::RuntimeVisibleParameterAnnotations {
        name_index: 0,
        parameter_annotations: vec![],
    };
    let method = Method::default();
    let context = AttributeContext::Method(&method);

    assert!(
        verify(
            &ClassFile::default(),
            std::slice::from_ref(&attribute),
            context
        )
        .is_ok()
    );

    assert!(matches!(
        verify(&ClassFile::default(), &[attribute], AttributeContext::Class),
        Ok(())
    ));

    let class_file = create_class_file(vec![
        Constant::utf8("LAnnotation;"),
        Constant::utf8("name"),
        Constant::Integer(42),
    ]);
    let invalid_parameter_value = Attribute::RuntimeVisibleParameterAnnotations {
        name_index: 0,
        parameter_annotations: vec![ParameterAnnotation {
            annotations: vec![Annotation {
                type_index: 1,
                elements: vec![AnnotationValuePair {
                    name_index: 2,
                    value: AnnotationElement::Int {
                        const_value_index: 1,
                    },
                }],
            }],
        }],
    };
    assert!(matches!(
        verify(&class_file, &[invalid_parameter_value], context),
        Err(InvalidConstantPoolIndexType(1))
    ));
}

#[test]
fn test_verify_annotation_default() {
    let constants = vec![Constant::Integer(42)];
    let class_file = create_class_file(constants);
    let attribute = Attribute::AnnotationDefault {
        name_index: 0,
        element: AnnotationElement::Int {
            const_value_index: 1,
        },
    };
    let method = Method::default();
    let context = AttributeContext::Method(&method);

    assert!(verify(&class_file, std::slice::from_ref(&attribute), context).is_ok());

    assert!(matches!(
        verify(&class_file, &[attribute], AttributeContext::Class),
        Ok(())
    ));
}

#[test]
fn test_verify_annotation_element_scalar_invalid_paths() {
    let empty_class = create_class_file(Vec::new());
    let int_class = create_class_file(vec![Constant::Integer(1), Constant::utf8("ok")]);

    assert!(matches!(
        verify_annotation_element(
            &empty_class,
            &AnnotationElement::Int {
                const_value_index: 1
            }
        ),
        Err(InvalidConstantPoolIndex(1))
    ));
    assert!(matches!(
        verify_annotation_element(
            &int_class,
            &AnnotationElement::Double {
                const_value_index: 2
            }
        ),
        Err(InvalidConstantPoolIndexType(2))
    ));
    assert!(matches!(
        verify_annotation_element(
            &empty_class,
            &AnnotationElement::Double {
                const_value_index: 1
            }
        ),
        Err(InvalidConstantPoolIndex(1))
    ));
    assert!(matches!(
        verify_annotation_element(
            &int_class,
            &AnnotationElement::Float {
                const_value_index: 2
            }
        ),
        Err(InvalidConstantPoolIndexType(2))
    ));
    assert!(matches!(
        verify_annotation_element(
            &empty_class,
            &AnnotationElement::Float {
                const_value_index: 1
            }
        ),
        Err(InvalidConstantPoolIndex(1))
    ));
    assert!(matches!(
        verify_annotation_element(
            &int_class,
            &AnnotationElement::Long {
                const_value_index: 2
            }
        ),
        Err(InvalidConstantPoolIndexType(2))
    ));
    assert!(matches!(
        verify_annotation_element(
            &empty_class,
            &AnnotationElement::Long {
                const_value_index: 1
            }
        ),
        Err(InvalidConstantPoolIndex(1))
    ));
    assert!(matches!(
        verify_annotation_element(
            &int_class,
            &AnnotationElement::String {
                const_value_index: 1
            }
        ),
        Err(InvalidConstantPoolIndexType(1))
    ));
    assert!(matches!(
        verify_annotation_element(
            &empty_class,
            &AnnotationElement::String {
                const_value_index: 1
            }
        ),
        Err(InvalidConstantPoolIndex(1))
    ));
}

#[test]
fn test_verify_annotation_element_enum_class_invalid_paths() {
    let empty_class = create_class_file(Vec::new());
    let int_class = create_class_file(vec![Constant::Integer(1), Constant::utf8("LType;")]);

    assert!(matches!(
        verify_annotation_element(
            &int_class,
            &AnnotationElement::Enum {
                type_name_index: 1,
                const_name_index: 2,
            },
        ),
        Err(InvalidConstantPoolIndexType(1))
    ));
    assert!(matches!(
        verify_annotation_element(
            &empty_class,
            &AnnotationElement::Enum {
                type_name_index: 1,
                const_name_index: 1,
            },
        ),
        Err(InvalidConstantPoolIndex(1))
    ));
    assert!(matches!(
        verify_annotation_element(
            &int_class,
            &AnnotationElement::Enum {
                type_name_index: 2,
                const_name_index: 1,
            },
        ),
        Err(InvalidConstantPoolIndexType(1))
    ));
    assert!(matches!(
        verify_annotation_element(
            &create_class_file(vec![Constant::utf8("LEnum;")]),
            &AnnotationElement::Enum {
                type_name_index: 1,
                const_name_index: 2,
            },
        ),
        Err(InvalidConstantPoolIndex(2))
    ));
    assert!(matches!(
        verify_annotation_element(
            &int_class,
            &AnnotationElement::Class {
                class_info_index: 1
            }
        ),
        Err(InvalidConstantPoolIndexType(1))
    ));
    assert!(matches!(
        verify_annotation_element(
            &empty_class,
            &AnnotationElement::Class {
                class_info_index: 1
            }
        ),
        Err(InvalidConstantPoolIndex(1))
    ));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "covers invalid annotation payloads in a valid field context"
)]
fn test_verify_type_annotation_invalid_paths() {
    let field = Field {
        access_flags: FieldAccessFlags::empty(),
        name_index: 0,
        descriptor_index: 0,
        field_type: FieldType::Base(BaseType::Int),
        attributes: vec![],
    };
    let class_context = AttributeContext::Field(&field);
    let empty_class = create_class_file(Vec::new());
    let int_class = create_class_file(vec![Constant::Integer(1), Constant::utf8("LType;")]);

    let bad_type_annotation = TypeAnnotation {
        target_type: TargetType::Empty { target_type: 0x13 },
        type_path: Vec::new(),
        type_index: 1,
        elements: Vec::new(),
    };
    assert!(matches!(
        verify(
            &int_class,
            &[Attribute::RuntimeVisibleTypeAnnotations {
                name_index: 0,
                type_annotations: vec![bad_type_annotation.clone()],
            }],
            class_context,
        ),
        Err(InvalidConstantPoolIndexType(1))
    ));
    assert!(matches!(
        verify(
            &empty_class,
            &[Attribute::RuntimeVisibleTypeAnnotations {
                name_index: 0,
                type_annotations: vec![bad_type_annotation.clone()],
            }],
            class_context,
        ),
        Err(InvalidConstantPoolIndex(1))
    ));

    let bad_pair_name = TypeAnnotation {
        type_index: 2,
        elements: vec![AnnotationValuePair {
            name_index: 1,
            value: AnnotationElement::Int {
                const_value_index: 1,
            },
        }],
        ..bad_type_annotation
    };
    assert!(matches!(
        verify(
            &int_class,
            &[Attribute::RuntimeVisibleTypeAnnotations {
                name_index: 0,
                type_annotations: vec![bad_pair_name],
            }],
            class_context,
        ),
        Err(InvalidConstantPoolIndexType(1))
    ));

    let missing_pair_name = TypeAnnotation {
        target_type: TargetType::Empty { target_type: 0x13 },
        type_path: Vec::new(),
        type_index: 1,
        elements: vec![AnnotationValuePair {
            name_index: 2,
            value: AnnotationElement::Int {
                const_value_index: 1,
            },
        }],
    };
    assert!(matches!(
        verify(
            &create_class_file(vec![Constant::utf8("LType;")]),
            &[Attribute::RuntimeVisibleTypeAnnotations {
                name_index: 0,
                type_annotations: vec![missing_pair_name],
            }],
            class_context,
        ),
        Err(InvalidConstantPoolIndex(2))
    ));

    let mut value_class = int_class.clone();
    let value_name = value_class.constant_pool.add_utf8("value").unwrap();
    let bad_pair_value = TypeAnnotation {
        target_type: TargetType::Empty { target_type: 0x13 },
        type_path: Vec::new(),
        type_index: 2,
        elements: vec![AnnotationValuePair {
            name_index: value_name,
            value: AnnotationElement::Int {
                const_value_index: 2,
            },
        }],
    };
    assert!(matches!(
        verify(
            &value_class,
            &[Attribute::RuntimeVisibleTypeAnnotations {
                name_index: 0,
                type_annotations: vec![bad_pair_value],
            }],
            class_context,
        ),
        Err(InvalidConstantPoolIndexType(2))
    ));
}

struct AnnotationTestFixture {
    class_file: ClassFile<'static>,
    method: Method,
    annotation: Annotation,
    element_name: u16,
    int_value: u16,
    class_name: u16,
    module_name: u16,
    module_version: u16,
    package_name: u16,
    nested: Annotation,
}

fn annotation_value(name_index: u16, value: AnnotationElement) -> AnnotationValuePair {
    AnnotationValuePair { name_index, value }
}

fn annotation_elements(
    element_name: u16,
    int_value: u16,
    double_value: u16,
    float_value: u16,
    long_value: u16,
    string_value: u16,
    nested: &Annotation,
) -> Vec<AnnotationValuePair> {
    vec![
        annotation_value(
            element_name,
            AnnotationElement::Byte {
                const_value_index: int_value,
            },
        ),
        annotation_value(
            element_name,
            AnnotationElement::Char {
                const_value_index: int_value,
            },
        ),
        annotation_value(
            element_name,
            AnnotationElement::Short {
                const_value_index: int_value,
            },
        ),
        annotation_value(
            element_name,
            AnnotationElement::Boolean {
                const_value_index: int_value,
            },
        ),
        annotation_value(
            element_name,
            AnnotationElement::Double {
                const_value_index: double_value,
            },
        ),
        annotation_value(
            element_name,
            AnnotationElement::Float {
                const_value_index: float_value,
            },
        ),
        annotation_value(
            element_name,
            AnnotationElement::Long {
                const_value_index: long_value,
            },
        ),
        annotation_value(
            element_name,
            AnnotationElement::String {
                const_value_index: string_value,
            },
        ),
        annotation_value(
            element_name,
            AnnotationElement::Enum {
                type_name_index: string_value,
                const_name_index: element_name,
            },
        ),
        annotation_value(
            element_name,
            AnnotationElement::Class {
                class_info_index: string_value,
            },
        ),
        annotation_value(
            element_name,
            AnnotationElement::Annotation {
                annotation: nested.clone(),
            },
        ),
        annotation_value(
            element_name,
            AnnotationElement::Array {
                values: vec![AnnotationElement::Int {
                    const_value_index: int_value,
                }],
            },
        ),
    ]
}

fn create_annotation_test_fixture() -> AnnotationTestFixture {
    let mut constant_pool = ConstantPool::default();
    let annotation_type = constant_pool.add_utf8("LAnnotation;").unwrap();
    let element_name = constant_pool.add_utf8("value").unwrap();
    let int_value = constant_pool.add(Constant::Integer(1)).unwrap();
    let double_value = constant_pool.add(Constant::Double(2.0)).unwrap();
    let float_value = constant_pool.add(Constant::Float(3.0)).unwrap();
    let long_value = constant_pool.add(Constant::Long(4)).unwrap();
    let string_value = constant_pool
        .add_utf8("Ljava/lang/annotation/RetentionPolicy;")
        .unwrap();
    let module_name = constant_pool.add_module("module").unwrap();
    let module_version = constant_pool.add_utf8("1.0").unwrap();
    let package_name = constant_pool.add_package("package").unwrap();
    let class_name = constant_pool.add_class("Outer$Inner").unwrap();
    let method_name = constant_pool.add_utf8("method").unwrap();
    let method_descriptor = constant_pool.add_utf8("()V").unwrap();
    let class_file = ClassFile {
        constant_pool,
        ..Default::default()
    };
    let method = Method {
        name_index: method_name,
        descriptor_index: method_descriptor,
        ..Default::default()
    };
    let nested = Annotation {
        type_index: annotation_type,
        elements: Vec::new(),
    };
    let annotation = Annotation {
        type_index: annotation_type,
        elements: annotation_elements(
            element_name,
            int_value,
            double_value,
            float_value,
            long_value,
            string_value,
            &nested,
        ),
    };
    AnnotationTestFixture {
        class_file,
        method,
        annotation,
        element_name,
        int_value,
        class_name,
        module_name,
        module_version,
        package_name,
        nested,
    }
}

#[test]
fn test_verify_valid_annotation_attribute_paths() {
    let AnnotationTestFixture {
        class_file,
        method,
        annotation,
        nested,
        element_name,
        int_value,
        ..
    } = create_annotation_test_fixture();

    assert!(
        verify(
            &class_file,
            &[Attribute::RuntimeInvisibleAnnotations {
                name_index: 0,
                annotations: vec![annotation.clone()],
            }],
            AttributeContext::Class,
        )
        .is_ok()
    );
    assert!(
        verify(
            &class_file,
            &[Attribute::RuntimeInvisibleParameterAnnotations {
                name_index: 0,
                parameter_annotations: vec![ParameterAnnotation {
                    annotations: vec![annotation.clone()],
                }],
            }],
            AttributeContext::Method(&method),
        )
        .is_ok()
    );
    assert!(
        verify(
            &class_file,
            &[Attribute::RuntimeInvisibleTypeAnnotations {
                name_index: 0,
                type_annotations: vec![TypeAnnotation {
                    target_type: TargetType::Offset {
                        target_type: 0x43,
                        offset: 0
                    },
                    type_path: Vec::new(),
                    type_index: annotation.type_index,
                    elements: vec![AnnotationValuePair {
                        name_index: element_name,
                        value: AnnotationElement::Int {
                            const_value_index: int_value,
                        },
                    }],
                }],
            }],
            AttributeContext::Code(&method, 1),
        )
        .is_ok()
    );
    assert!(
        verify(
            &class_file,
            &[Attribute::AnnotationDefault {
                name_index: 0,
                element: AnnotationElement::Annotation { annotation: nested },
            }],
            AttributeContext::Method(&method),
        )
        .is_ok()
    );
}

#[test]
fn test_verify_valid_method_class_module_paths() {
    let AnnotationTestFixture {
        class_file,
        method,
        element_name,
        class_name,
        module_name,
        module_version,
        package_name,
        ..
    } = create_annotation_test_fixture();

    assert!(
        verify(
            &class_file,
            &[Attribute::MethodParameters {
                name_index: 0,
                parameters: vec![MethodParameter {
                    name_index: element_name,
                    access_flags: MethodParameterAccessFlags::empty(),
                }],
            }],
            AttributeContext::Method(&method),
        )
        .is_ok()
    );
    assert!(
        verify(
            &class_file,
            &[Attribute::InnerClasses {
                name_index: 0,
                classes: vec![InnerClass {
                    class_info_index: class_name,
                    outer_class_info_index: 0,
                    name_index: element_name,
                    access_flags: NestedClassAccessFlags::empty(),
                }],
            }],
            AttributeContext::Class,
        )
        .is_ok()
    );
    assert!(
        verify(
            &class_file,
            &[Attribute::EnclosingMethod {
                name_index: 0,
                class_index: class_name,
                method_index: 0,
            }],
            AttributeContext::Class,
        )
        .is_ok()
    );
    assert!(
        verify(
            &class_file,
            &[Attribute::Module {
                name_index: 0,
                module: Box::new(crate::attributes::ModuleAttribute {
                    module_name_index: module_name,
                    flags: ModuleAccessFlags::empty(),
                    version_index: module_version,
                    requires: vec![Requires {
                        index: module_name,
                        flags: RequiresFlags::empty(),
                        version_index: module_version,
                    }],
                    exports: vec![Exports {
                        index: package_name,
                        flags: ExportsFlags::empty(),
                        to_index: Vec::new(),
                    }],
                    opens: Vec::new(),
                    uses: Vec::new(),
                    provides: Vec::new()
                })
            }],
            AttributeContext::Class,
        )
        .is_ok()
    );
}

#[test]
fn type_annotation_targets_match_location_and_table_bounds() {
    let class = ClassFile {
        super_class: 1,
        interfaces: vec![2],
        ..ClassFile::default()
    };
    let method = Method {
        attributes: vec![Attribute::Code {
            name_index: 0,
            max_stack: 1,
            max_locals: 0,
            code: vec![],
            attributes: vec![],
            exception_table: vec![ExceptionTableEntry {
                range_pc: 0..1,
                handler_pc: 0,
                catch_type: 0,
            }],
        }],
        ..Method::default()
    };
    let field = Field {
        access_flags: FieldAccessFlags::empty(),
        name_index: 0,
        descriptor_index: 0,
        field_type: FieldType::Base(BaseType::Int),
        attributes: vec![],
    };
    for (context, target) in [
        (
            AttributeContext::Class,
            TargetType::SuperType {
                target_type: 0x10,
                supertype_index: u16::MAX,
            },
        ),
        (
            AttributeContext::Field(&field),
            TargetType::Empty { target_type: 0x13 },
        ),
        (
            AttributeContext::Method(&method),
            TargetType::Empty { target_type: 0x14 },
        ),
        (
            AttributeContext::Code(&method, 1),
            TargetType::Offset {
                target_type: 0x43,
                offset: 0,
            },
        ),
    ] {
        assert!(verify_annotation_target(&class, context, &target).is_ok());
        assert!(
            verify_annotation_target(&class, context, &TargetType::Empty { target_type: 0xFF })
                .is_err()
        );
    }
    for (index, valid) in [(0, true), (1, false), (u16::MAX, true)] {
        assert_eq!(
            verify_annotation_target(
                &class,
                AttributeContext::Class,
                &TargetType::SuperType {
                    target_type: 0x10,
                    supertype_index: index
                }
            )
            .is_ok(),
            valid
        );
    }
    for (index, valid) in [(0, true), (1, false)] {
        assert_eq!(
            verify_annotation_target(
                &class,
                AttributeContext::Code(&method, 1),
                &TargetType::Catch {
                    target_type: 0x42,
                    exception_table_index: index
                }
            )
            .is_ok(),
            valid
        );
    }
    assert!(
        verify_annotation_target(
            &class,
            AttributeContext::Class,
            &TargetType::Catch {
                target_type: 0x42,
                exception_table_index: 0
            }
        )
        .is_err()
    );
}

#[test]
fn annotation_superclass_and_throws_targets_have_real_entries() {
    let target = TargetType::SuperType {
        target_type: 0x10,
        supertype_index: u16::MAX,
    };
    let root = ClassFile::default();
    assert!(verify_annotation_target(&root, AttributeContext::Class, &target).is_err());
    let interface = ClassFile {
        super_class: 1,
        access_flags: ClassAccessFlags::INTERFACE,
        ..ClassFile::default()
    };
    assert!(verify_annotation_target(&interface, AttributeContext::Class, &target).is_err());
    let method = Method {
        attributes: vec![Attribute::Exceptions {
            name_index: 0,
            exception_indexes: vec![1],
        }],
        ..Method::default()
    };
    for (index, valid) in [(0, true), (1, false)] {
        assert_eq!(
            verify_annotation_target(
                &root,
                AttributeContext::Method(&method),
                &TargetType::Throws {
                    target_type: 0x17,
                    throws_type_index: index
                }
            )
            .is_ok(),
            valid
        );
    }
}
