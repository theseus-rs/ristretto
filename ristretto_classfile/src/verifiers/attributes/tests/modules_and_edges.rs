use super::super::AttributeContext;
use super::super::annotations::verify_annotations;
use super::{create_class_file, verify};
use crate::attributes::{
    Annotation, AnnotationElement, AnnotationValuePair, Attribute, BootstrapMethod, Exports,
    ExportsFlags, MethodParameter, MethodParameterAccessFlags, ModuleAccessFlags, Opens,
    OpensFlags, Provides, Record, Requires, RequiresFlags,
};
use crate::class_file::ClassFile;
use crate::constant::Constant;
use crate::method::Method;
use crate::verifiers::error::VerifyError::{
    InvalidConstantPoolIndex, InvalidConstantPoolIndexType, VerificationError,
};

#[test]
fn test_verify_module() {
    let constants = vec![
        Constant::Module(2),
        Constant::utf8("module"),
        Constant::utf8("1.0"),
        Constant::Package(5),
        Constant::utf8("package"),
        Constant::Class(7),
        Constant::utf8("Class"),
    ];
    let class_file = create_class_file(constants);
    let attribute = Attribute::Module {
        name_index: 0,
        module: Box::new(crate::attributes::ModuleAttribute {
            module_name_index: 1,
            flags: ModuleAccessFlags::empty(),
            version_index: 3,
            requires: vec![Requires {
                index: 1,
                flags: RequiresFlags::empty(),
                version_index: 3,
            }],
            exports: vec![Exports {
                index: 4,
                flags: ExportsFlags::empty(),
                to_index: vec![1],
            }],
            opens: vec![Opens {
                index: 4,
                flags: OpensFlags::empty(),
                to_index: vec![1],
            }],
            uses: vec![6],
            provides: vec![Provides {
                index: 6,
                with_index: vec![6],
            }],
        }),
    };
    let context = AttributeContext::Class;

    assert!(verify(&class_file, std::slice::from_ref(&attribute), context).is_ok());

    assert!(matches!(
        verify(
            &class_file,
            &[attribute],
            AttributeContext::Method(&Method::default())
        ),
        Ok(())
    ));
}

#[test]
fn test_verify_module_packages() {
    let constants = vec![Constant::Package(2), Constant::utf8("package")];
    let class_file = create_class_file(constants);
    let attribute = Attribute::ModulePackages {
        name_index: 0,
        package_indexes: vec![1],
    };
    let context = AttributeContext::Class;

    assert!(verify(&class_file, std::slice::from_ref(&attribute), context).is_ok());

    assert!(matches!(
        verify(
            &class_file,
            &[attribute],
            AttributeContext::Method(&Method::default())
        ),
        Ok(())
    ));
}

#[test]
fn test_verify_module_main_class() {
    let constants = vec![Constant::Class(2), Constant::utf8("Main")];
    let class_file = create_class_file(constants);
    let attribute = Attribute::ModuleMainClass {
        name_index: 0,
        main_class_index: 1,
    };
    let context = AttributeContext::Class;

    assert!(verify(&class_file, std::slice::from_ref(&attribute), context).is_ok());

    assert!(matches!(
        verify(
            &class_file,
            &[attribute],
            AttributeContext::Method(&Method::default())
        ),
        Ok(())
    ));
}

fn module_attribute(
    module_name_index: u16,
    version_index: u16,
    requires: Vec<Requires>,
    exports: Vec<Exports>,
    opens: Vec<Opens>,
    uses: Vec<u16>,
    provides: Vec<Provides>,
) -> Attribute {
    Attribute::Module {
        name_index: 0,
        module: Box::new(crate::attributes::ModuleAttribute {
            module_name_index,
            flags: ModuleAccessFlags::empty(),
            version_index,
            requires,
            exports,
            opens,
            uses,
            provides,
        }),
    }
}

fn module_edge_class_file() -> ClassFile<'static> {
    create_class_file(vec![
        Constant::Module(2),
        Constant::utf8("module"),
        Constant::utf8("1.0"),
        Constant::Package(5),
        Constant::utf8("package"),
        Constant::Class(7),
        Constant::utf8("Class"),
    ])
}

fn attribute_edge_class_file() -> ClassFile<'static> {
    create_class_file(vec![
        Constant::Module(2),
        Constant::utf8("module"),
        Constant::utf8("1.0"),
        Constant::Package(5),
        Constant::utf8("package"),
        Constant::Class(7),
        Constant::utf8("Class"),
        Constant::Integer(42),
    ])
}

fn module_with_edges(opens: Vec<Opens>, uses: Vec<u16>, provides: Vec<Provides>) -> Attribute {
    module_attribute(1, 0, Vec::new(), Vec::new(), opens, uses, provides)
}

#[test]
fn test_verify_module_name_version_invalid_paths() {
    let class_context = AttributeContext::Class;
    let class_file = module_edge_class_file();

    assert!(matches!(
        verify(
            &class_file,
            &[module_attribute(
                2,
                0,
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new()
            )],
            class_context,
        ),
        Err(InvalidConstantPoolIndexType(2))
    ));
    assert!(matches!(
        verify(
            &class_file,
            &[module_attribute(
                8,
                0,
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new()
            )],
            class_context,
        ),
        Err(InvalidConstantPoolIndex(8))
    ));
    assert!(matches!(
        verify(
            &class_file,
            &[module_attribute(
                1,
                1,
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new()
            )],
            class_context,
        ),
        Err(InvalidConstantPoolIndexType(1))
    ));
    assert!(matches!(
        verify(
            &class_file,
            &[module_attribute(
                1,
                8,
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new()
            )],
            class_context,
        ),
        Err(InvalidConstantPoolIndex(8))
    ));
}

#[test]
fn test_verify_module_requires_invalid_paths() {
    let class_context = AttributeContext::Class;
    let class_file = create_class_file(vec![
        Constant::Module(2),
        Constant::utf8("module"),
        Constant::utf8("1.0"),
        Constant::Package(5),
        Constant::utf8("package"),
        Constant::Class(7),
        Constant::utf8("Class"),
    ]);

    assert!(matches!(
        verify(
            &class_file,
            &[module_attribute(
                1,
                0,
                vec![Requires {
                    index: 2,
                    flags: RequiresFlags::empty(),
                    version_index: 0,
                }],
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
            )],
            class_context,
        ),
        Err(InvalidConstantPoolIndexType(2))
    ));
    assert!(matches!(
        verify(
            &class_file,
            &[module_attribute(
                1,
                0,
                vec![Requires {
                    index: 8,
                    flags: RequiresFlags::empty(),
                    version_index: 0,
                }],
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
            )],
            class_context,
        ),
        Err(InvalidConstantPoolIndex(8))
    ));
    assert!(matches!(
        verify(
            &class_file,
            &[module_attribute(
                1,
                0,
                vec![Requires {
                    index: 1,
                    flags: RequiresFlags::empty(),
                    version_index: 1,
                }],
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
            )],
            class_context,
        ),
        Err(InvalidConstantPoolIndexType(1))
    ));
    assert!(matches!(
        verify(
            &class_file,
            &[module_attribute(
                1,
                0,
                vec![Requires {
                    index: 1,
                    flags: RequiresFlags::empty(),
                    version_index: 8,
                }],
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
            )],
            class_context,
        ),
        Err(InvalidConstantPoolIndex(8))
    ));
}

#[test]
fn test_verify_module_exports_invalid_paths() {
    let class_context = AttributeContext::Class;
    let class_file = module_edge_class_file();

    assert!(matches!(
        verify(
            &class_file,
            &[module_attribute(
                1,
                0,
                Vec::new(),
                vec![Exports {
                    index: 1,
                    flags: ExportsFlags::empty(),
                    to_index: Vec::new(),
                }],
                Vec::new(),
                Vec::new(),
                Vec::new(),
            )],
            class_context,
        ),
        Err(InvalidConstantPoolIndexType(1))
    ));
    assert!(matches!(
        verify(
            &class_file,
            &[module_attribute(
                1,
                0,
                Vec::new(),
                vec![Exports {
                    index: 8,
                    flags: ExportsFlags::empty(),
                    to_index: Vec::new(),
                }],
                Vec::new(),
                Vec::new(),
                Vec::new(),
            )],
            class_context,
        ),
        Err(InvalidConstantPoolIndex(8))
    ));
    assert!(matches!(
        verify(
            &class_file,
            &[module_attribute(
                1,
                0,
                Vec::new(),
                vec![Exports {
                    index: 4,
                    flags: ExportsFlags::empty(),
                    to_index: vec![2],
                }],
                Vec::new(),
                Vec::new(),
                Vec::new(),
            )],
            class_context,
        ),
        Err(InvalidConstantPoolIndexType(2))
    ));
    assert!(matches!(
        verify(
            &class_file,
            &[module_attribute(
                1,
                0,
                Vec::new(),
                vec![Exports {
                    index: 4,
                    flags: ExportsFlags::empty(),
                    to_index: vec![8],
                }],
                Vec::new(),
                Vec::new(),
                Vec::new(),
            )],
            class_context,
        ),
        Err(InvalidConstantPoolIndex(8))
    ));
}

#[test]
fn test_verify_module_uses_packages_main_class_invalid_paths() {
    let class_context = AttributeContext::Class;
    let class_file = module_edge_class_file();
    assert!(matches!(
        verify(
            &class_file,
            &[module_attribute(
                1,
                0,
                Vec::new(),
                Vec::new(),
                Vec::new(),
                vec![2],
                Vec::new()
            )],
            class_context,
        ),
        Err(InvalidConstantPoolIndexType(2))
    ));
    assert!(matches!(
        verify(
            &class_file,
            &[module_attribute(
                1,
                0,
                Vec::new(),
                Vec::new(),
                Vec::new(),
                vec![8],
                Vec::new()
            )],
            class_context,
        ),
        Err(InvalidConstantPoolIndex(8))
    ));

    assert!(matches!(
        verify(
            &class_file,
            &[Attribute::ModulePackages {
                name_index: 0,
                package_indexes: vec![2],
            }],
            class_context,
        ),
        Err(InvalidConstantPoolIndexType(2))
    ));
    assert!(matches!(
        verify(
            &class_file,
            &[Attribute::ModulePackages {
                name_index: 0,
                package_indexes: vec![8],
            }],
            class_context,
        ),
        Err(InvalidConstantPoolIndex(8))
    ));
    assert!(matches!(
        verify(
            &class_file,
            &[Attribute::ModuleMainClass {
                name_index: 0,
                main_class_index: 2,
            }],
            class_context,
        ),
        Err(InvalidConstantPoolIndexType(2))
    ));
    assert!(matches!(
        verify(
            &class_file,
            &[Attribute::ModuleMainClass {
                name_index: 0,
                main_class_index: 8,
            }],
            class_context,
        ),
        Err(InvalidConstantPoolIndex(8))
    ));
}

#[test]
fn test_verify_annotation_and_bootstrap_index_edges() {
    let class_context = AttributeContext::Class;
    let class_file = attribute_edge_class_file();

    let annotation = |type_index, name_index| Annotation {
        type_index,
        elements: vec![AnnotationValuePair {
            name_index,
            value: AnnotationElement::Int {
                const_value_index: 8,
            },
        }],
    };
    assert!(matches!(
        verify_annotations(&class_file, &[annotation(9, 2)]),
        Err(InvalidConstantPoolIndex(9))
    ));
    assert!(matches!(
        verify_annotations(
            &create_class_file(vec![Constant::Integer(1), Constant::utf8("LAnnotation;")]),
            &[annotation(2, 9)],
        ),
        Err(InvalidConstantPoolIndex(9))
    ));

    let missing_bootstrap = Attribute::BootstrapMethods {
        name_index: 0,
        methods: vec![BootstrapMethod {
            bootstrap_method_ref: 9,
            arguments: Vec::new(),
        }],
    };
    assert!(matches!(
        verify(&class_file, &[missing_bootstrap], class_context),
        Err(InvalidConstantPoolIndex(9))
    ));

    let method = Method::default();
    let bad_parameter = Attribute::MethodParameters {
        name_index: 0,
        parameters: vec![MethodParameter {
            name_index: 8,
            access_flags: MethodParameterAccessFlags::empty(),
        }],
    };
    assert!(matches!(
        verify(
            &class_file,
            &[bad_parameter],
            AttributeContext::Method(&method),
        ),
        Err(InvalidConstantPoolIndexType(8))
    ));
}

#[test]
fn test_verify_module_opens_invalid_paths() {
    let class_context = AttributeContext::Class;
    let class_file = attribute_edge_class_file();

    assert!(matches!(
        verify(
            &class_file,
            &[module_with_edges(
                vec![Opens {
                    index: 8,
                    flags: OpensFlags::empty(),
                    to_index: Vec::new(),
                }],
                Vec::new(),
                Vec::new()
            )],
            class_context,
        ),
        Err(InvalidConstantPoolIndexType(8))
    ));
    assert!(matches!(
        verify(
            &class_file,
            &[module_with_edges(
                vec![Opens {
                    index: 9,
                    flags: OpensFlags::empty(),
                    to_index: Vec::new(),
                }],
                Vec::new(),
                Vec::new()
            )],
            class_context,
        ),
        Err(InvalidConstantPoolIndex(9))
    ));
    assert!(matches!(
        verify(
            &class_file,
            &[module_with_edges(
                vec![Opens {
                    index: 4,
                    flags: OpensFlags::empty(),
                    to_index: vec![8],
                }],
                Vec::new(),
                Vec::new()
            )],
            class_context,
        ),
        Err(InvalidConstantPoolIndexType(8))
    ));
    assert!(matches!(
        verify(
            &class_file,
            &[module_with_edges(
                vec![Opens {
                    index: 4,
                    flags: OpensFlags::empty(),
                    to_index: vec![9],
                }],
                Vec::new(),
                Vec::new()
            )],
            class_context,
        ),
        Err(InvalidConstantPoolIndex(9))
    ));
}

#[test]
fn test_verify_module_provides_invalid_paths() {
    let class_context = AttributeContext::Class;
    let class_file = attribute_edge_class_file();

    assert!(matches!(
        verify(
            &class_file,
            &[module_with_edges(
                Vec::new(),
                Vec::new(),
                vec![Provides {
                    index: 8,
                    with_index: Vec::new(),
                }]
            )],
            class_context,
        ),
        Err(InvalidConstantPoolIndexType(8))
    ));
    assert!(matches!(
        verify(
            &class_file,
            &[module_with_edges(
                Vec::new(),
                Vec::new(),
                vec![Provides {
                    index: 9,
                    with_index: Vec::new(),
                }]
            )],
            class_context,
        ),
        Err(InvalidConstantPoolIndex(9))
    ));
    assert!(matches!(
        verify(
            &class_file,
            &[module_with_edges(
                Vec::new(),
                Vec::new(),
                vec![Provides {
                    index: 6,
                    with_index: vec![8],
                }]
            )],
            class_context,
        ),
        Err(InvalidConstantPoolIndexType(8))
    ));
    assert!(matches!(
        verify(
            &class_file,
            &[module_with_edges(
                Vec::new(),
                Vec::new(),
                vec![Provides {
                    index: 6,
                    with_index: vec![9],
                }]
            )],
            class_context,
        ),
        Err(InvalidConstantPoolIndex(9))
    ));
}

#[test]
fn test_verify_nest_invalid_paths() {
    let class_context = AttributeContext::Class;
    let class_file = attribute_edge_class_file();

    assert!(matches!(
        verify(
            &class_file,
            &[Attribute::NestHost {
                name_index: 0,
                host_class_index: 8,
            }],
            class_context,
        ),
        Err(InvalidConstantPoolIndexType(8))
    ));
    assert!(matches!(
        verify(
            &class_file,
            &[Attribute::NestHost {
                name_index: 0,
                host_class_index: 9,
            }],
            class_context,
        ),
        Err(InvalidConstantPoolIndex(9))
    ));
    assert!(matches!(
        verify(
            &class_file,
            &[Attribute::NestMembers {
                name_index: 0,
                class_indexes: vec![8],
            }],
            class_context,
        ),
        Err(InvalidConstantPoolIndexType(8))
    ));
    assert!(matches!(
        verify(
            &class_file,
            &[Attribute::NestMembers {
                name_index: 0,
                class_indexes: vec![9],
            }],
            class_context,
        ),
        Err(InvalidConstantPoolIndex(9))
    ));
}

#[test]
fn test_verify_record_invalid_paths() {
    let class_context = AttributeContext::Class;
    let mut class_file = attribute_edge_class_file();

    let record_attribute = |record: Record| Attribute::Record {
        name_index: 0,
        records: vec![record],
    };
    assert!(matches!(
        verify(
            &class_file,
            &[record_attribute(Record {
                name_index: 8,
                descriptor_index: 2,
                attributes: Vec::new(),
            })],
            class_context,
        ),
        Err(InvalidConstantPoolIndexType(8))
    ));
    assert!(matches!(
        verify(
            &class_file,
            &[record_attribute(Record {
                name_index: 9,
                descriptor_index: 2,
                attributes: Vec::new(),
            })],
            class_context,
        ),
        Err(InvalidConstantPoolIndex(9))
    ));
    assert!(matches!(
        verify(
            &class_file,
            &[record_attribute(Record {
                name_index: 2,
                descriptor_index: 8,
                attributes: Vec::new(),
            })],
            class_context,
        ),
        Err(InvalidConstantPoolIndexType(8))
    ));
    assert!(matches!(
        verify(
            &class_file,
            &[record_attribute(Record {
                name_index: 2,
                descriptor_index: 9,
                attributes: Vec::new(),
            })],
            class_context,
        ),
        Err(InvalidConstantPoolIndex(9))
    ));
    let descriptor_index = class_file.constant_pool.add_utf8("I").unwrap();
    assert!(matches!(
        verify(
            &class_file,
            &[record_attribute(Record {
                name_index: 2,
                descriptor_index,
                attributes: vec![Attribute::Code {
                    name_index: 0,
                    max_stack: 0,
                    max_locals: 0,
                    code: Vec::new(),
                    exception_table: Vec::new(),
                    attributes: Vec::new(),
                }],
            })],
            class_context,
        ),
        Err(VerificationError { .. })
    ));
}

#[test]
fn test_verify_permitted_subclasses_invalid_paths() {
    let class_context = AttributeContext::Class;
    let class_file = attribute_edge_class_file();

    assert!(matches!(
        verify(
            &class_file,
            &[Attribute::PermittedSubclasses {
                name_index: 0,
                class_indexes: vec![8],
            }],
            class_context,
        ),
        Err(InvalidConstantPoolIndexType(8))
    ));
    assert!(matches!(
        verify(
            &class_file,
            &[Attribute::PermittedSubclasses {
                name_index: 0,
                class_indexes: vec![9],
            }],
            class_context,
        ),
        Err(InvalidConstantPoolIndex(9))
    ));
}
