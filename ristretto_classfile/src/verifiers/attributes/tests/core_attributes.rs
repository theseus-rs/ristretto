use super::super::{AttributeContext, verify_inner_classes};
use super::{create_class_file, verify};
use crate::attributes::{
    Attribute, BootstrapMethod, InnerClass, Instruction, LineNumber, LocalVariableTable,
    LocalVariableTypeTable, MethodParameter, MethodParameterAccessFlags, ModuleAccessFlags,
    NestedClassAccessFlags, Record, Requires, RequiresFlags,
};
use crate::class_file::ClassFile;
use crate::constant::Constant;
use crate::field::Field;
use crate::method::Method;
use crate::verifiers::error::VerifyError::{
    InvalidConstantPoolIndex, InvalidConstantPoolIndexType, VerificationError,
};
use crate::{BaseType, FieldAccessFlags, FieldType, JAVA_6, JAVA_7};

#[test]
fn test_verify_constant_value() {
    let constants = vec![Constant::Integer(42)];
    let class_file = create_class_file(constants);
    let attribute = Attribute::ConstantValue {
        name_index: 0,
        constant_value_index: 1,
    };
    let field = Field {
        access_flags: FieldAccessFlags::empty(),
        name_index: 0,
        descriptor_index: 0,
        field_type: FieldType::Base(BaseType::Int),
        attributes: vec![],
    };
    let context = AttributeContext::Field(&field);

    assert!(verify(&class_file, std::slice::from_ref(&attribute), context).is_ok());

    assert_eq!(
        Ok(()),
        verify(
            &class_file,
            std::slice::from_ref(&attribute),
            AttributeContext::Class,
        )
    );

    let attribute_invalid_index = Attribute::ConstantValue {
        name_index: 0,
        constant_value_index: 2,
    };
    assert_eq!(
        Err(InvalidConstantPoolIndex(2)),
        verify(&class_file, &[attribute_invalid_index], context)
    );

    let constants_invalid = vec![Constant::Class(1)];
    let class_file_invalid = create_class_file(constants_invalid);
    assert_eq!(
        Err(InvalidConstantPoolIndexType(1)),
        verify(&class_file_invalid, &[attribute], context)
    );
}

#[test]
fn test_verify_code() {
    let constants = vec![
        Constant::utf8("()V"),
        Constant::utf8("Code"),
        Constant::utf8("(J)V"),
        Constant::utf8("LineNumberTable"),
    ];
    let class_file = create_class_file(constants);
    let method = Method {
        descriptor_index: 1,
        ..Default::default()
    };
    let attribute = Attribute::Code {
        name_index: 2,
        max_stack: 0,
        max_locals: 1,
        code: vec![Instruction::Return],
        exception_table: vec![],
        attributes: vec![],
    };
    let context = AttributeContext::Method(&method);

    assert!(verify(&class_file, std::slice::from_ref(&attribute), context).is_ok());

    let invalid_locals_method = Method {
        descriptor_index: 3,
        ..Default::default()
    };
    assert!(
        verify(
            &class_file,
            std::slice::from_ref(&attribute),
            AttributeContext::Method(&invalid_locals_method),
        )
        .is_err()
    );

    assert!(matches!(
        verify(
            &class_file,
            std::slice::from_ref(&attribute),
            AttributeContext::Class
        ),
        Ok(())
    ));

    let line_number_table = Attribute::LineNumberTable {
        name_index: 4,
        line_numbers: vec![],
    };
    let attribute_recursive = Attribute::Code {
        name_index: 2,
        max_stack: 0,
        max_locals: 1,
        code: vec![Instruction::Return],
        exception_table: vec![],
        attributes: vec![line_number_table],
    };
    assert!(verify(&class_file, &[attribute_recursive], context).is_ok());
}

#[test]
fn test_verify_stack_map_table() {
    let attribute = Attribute::StackMapTable {
        name_index: 0,
        frames: vec![],
    };
    let method = Method::default();
    let context = AttributeContext::Code(&method, 0);

    assert!(
        verify(
            &ClassFile::default(),
            std::slice::from_ref(&attribute),
            context
        )
        .is_ok()
    );

    assert!(matches!(
        verify(
            &ClassFile::default(),
            &[attribute],
            AttributeContext::Method(&method)
        ),
        Ok(())
    ));
}

#[test]
fn test_verify_exceptions() {
    let constants = vec![Constant::Class(2), Constant::utf8("Exception")];
    let class_file = create_class_file(constants);
    let attribute = Attribute::Exceptions {
        name_index: 0,
        exception_indexes: vec![1],
    };
    let method = Method::default();
    let context = AttributeContext::Method(&method);

    assert!(verify(&class_file, std::slice::from_ref(&attribute), context).is_ok());

    assert!(matches!(
        verify(
            &class_file,
            std::slice::from_ref(&attribute),
            AttributeContext::Class
        ),
        Ok(())
    ));

    let attribute_invalid_index = Attribute::Exceptions {
        name_index: 0,
        exception_indexes: vec![3],
    };
    assert!(matches!(
        verify(&class_file, &[attribute_invalid_index], context),
        Err(InvalidConstantPoolIndex(3))
    ));

    let attribute_invalid_type = Attribute::Exceptions {
        name_index: 0,
        exception_indexes: vec![2],
    };
    assert!(matches!(
        verify(&class_file, &[attribute_invalid_type], context),
        Err(InvalidConstantPoolIndexType(2))
    ));
}

#[test]
fn test_verify_inner_classes() {
    let constants = vec![
        Constant::Class(2),
        Constant::utf8("Inner"),
        Constant::Class(4),
        Constant::utf8("Outer"),
        Constant::utf8("Name"),
    ];
    let class_file = create_class_file(constants);
    let inner_class = InnerClass {
        class_info_index: 1,
        outer_class_info_index: 3,
        name_index: 5,
        access_flags: NestedClassAccessFlags::empty(),
    };
    let attribute = Attribute::InnerClasses {
        name_index: 0,
        classes: vec![inner_class.clone()],
    };
    let context = AttributeContext::Class;

    assert!(verify(&class_file, std::slice::from_ref(&attribute), context).is_ok());

    assert!(matches!(
        verify(
            &class_file,
            std::slice::from_ref(&attribute),
            AttributeContext::Method(&Method::default())
        ),
        Ok(())
    ));

    // Invalid class_info_index
    let inner_class_invalid_class = InnerClass {
        class_info_index: 5,
        ..inner_class
    };
    let attribute_invalid_class = Attribute::InnerClasses {
        name_index: 0,
        classes: vec![inner_class_invalid_class],
    };
    assert!(matches!(
        verify(&class_file, &[attribute_invalid_class], context),
        Err(InvalidConstantPoolIndexType(5))
    ));

    // Invalid outer_class_info_index
    let inner_class_invalid_outer = InnerClass {
        outer_class_info_index: 5,
        ..inner_class
    };
    let attribute_invalid_outer = Attribute::InnerClasses {
        name_index: 0,
        classes: vec![inner_class_invalid_outer],
    };
    assert!(matches!(
        verify(&class_file, &[attribute_invalid_outer], context),
        Err(InvalidConstantPoolIndexType(5))
    ));

    // Invalid name_index
    let inner_class_invalid_name = InnerClass {
        name_index: 1,
        ..inner_class
    };
    let attribute_invalid_name = Attribute::InnerClasses {
        name_index: 0,
        classes: vec![inner_class_invalid_name],
    };
    assert!(matches!(
        verify(&class_file, &[attribute_invalid_name], context),
        Err(InvalidConstantPoolIndexType(1))
    ));
}

#[test]
fn test_verify_enclosing_method() {
    let constants = vec![
        Constant::Class(2),
        Constant::utf8("Class"),
        Constant::NameAndType {
            name_index: 4,
            descriptor_index: 5,
        },
        Constant::utf8("method"),
        Constant::utf8("()V"),
    ];
    let class_file = create_class_file(constants);
    let attribute = Attribute::EnclosingMethod {
        name_index: 0,
        class_index: 1,
        method_index: 3,
    };
    let context = AttributeContext::Class;

    assert!(verify(&class_file, std::slice::from_ref(&attribute), context).is_ok());

    assert!(matches!(
        verify(
            &class_file,
            std::slice::from_ref(&attribute),
            AttributeContext::Method(&Method::default())
        ),
        Ok(())
    ));

    let attribute_invalid_class = Attribute::EnclosingMethod {
        name_index: 0,
        class_index: 3,
        method_index: 3,
    };
    assert!(matches!(
        verify(&class_file, &[attribute_invalid_class], context),
        Err(InvalidConstantPoolIndexType(3))
    ));

    let attribute_invalid_method = Attribute::EnclosingMethod {
        name_index: 0,
        class_index: 1,
        method_index: 1,
    };
    assert!(matches!(
        verify(&class_file, &[attribute_invalid_method], context),
        Err(InvalidConstantPoolIndexType(1))
    ));
}

#[test]
fn test_verify_synthetic() {
    let attribute = Attribute::Synthetic { name_index: 0 };
    let context = AttributeContext::Class;

    assert!(
        verify(
            &ClassFile::default(),
            std::slice::from_ref(&attribute),
            context
        )
        .is_ok()
    );

    let method = Method::default();
    assert!(matches!(
        verify(
            &ClassFile::default(),
            &[attribute],
            AttributeContext::Code(&method, 0)
        ),
        Ok(())
    ));
}

#[test]
fn test_verify_signature() {
    let constants = vec![Constant::utf8("Signature")];
    let class_file = create_class_file(constants);
    let attribute = Attribute::Signature {
        name_index: 0,
        signature_index: 1,
    };
    let context = AttributeContext::Class;

    assert!(verify(&class_file, std::slice::from_ref(&attribute), context).is_ok());

    let method = Method::default();
    assert!(matches!(
        verify(
            &class_file,
            std::slice::from_ref(&attribute),
            AttributeContext::Code(&method, 0)
        ),
        Ok(())
    ));

    let attribute_invalid = Attribute::Signature {
        name_index: 0,
        signature_index: 2,
    };
    assert!(matches!(
        verify(&class_file, &[attribute_invalid], context),
        Err(InvalidConstantPoolIndex(2))
    ));
}

#[test]
fn test_verify_source_file() {
    let constants = vec![Constant::utf8("Source.java")];
    let class_file = create_class_file(constants);
    let attribute = Attribute::SourceFile {
        name_index: 0,
        source_file_index: 1,
    };
    let context = AttributeContext::Class;

    assert!(verify(&class_file, std::slice::from_ref(&attribute), context).is_ok());

    assert!(matches!(
        verify(
            &class_file,
            std::slice::from_ref(&attribute),
            AttributeContext::Method(&Method::default())
        ),
        Ok(())
    ));

    let attribute_invalid = Attribute::SourceFile {
        name_index: 0,
        source_file_index: 2,
    };
    assert!(matches!(
        verify(&class_file, &[attribute_invalid], context),
        Err(InvalidConstantPoolIndex(2))
    ));
}

#[test]
fn test_verify_source_debug_extension() {
    let attribute = Attribute::SourceDebugExtension {
        name_index: 0,
        debug_extension: "debug".to_string(),
    };
    let context = AttributeContext::Class;

    assert!(
        verify(
            &ClassFile::default(),
            std::slice::from_ref(&attribute),
            context
        )
        .is_ok()
    );

    assert!(matches!(
        verify(
            &ClassFile::default(),
            &[attribute],
            AttributeContext::Method(&Method::default())
        ),
        Ok(())
    ));
}

#[test]
fn test_verify_line_number_table() {
    let attribute = Attribute::LineNumberTable {
        name_index: 0,
        line_numbers: vec![LineNumber {
            start_pc: 0,
            line_number: 1,
        }],
    };
    let method = Method::default();
    let context = AttributeContext::Code(&method, 10);

    assert!(
        verify(
            &ClassFile::default(),
            std::slice::from_ref(&attribute),
            context
        )
        .is_ok()
    );

    // A misplaced LineNumberTable is ignored at method level.
    assert!(
        verify(
            &ClassFile::default(),
            std::slice::from_ref(&attribute),
            AttributeContext::Method(&method)
        )
        .is_ok()
    );

    // A misplaced debug attribute is also ignored at class level.
    assert!(matches!(
        verify(
            &ClassFile::default(),
            std::slice::from_ref(&attribute),
            AttributeContext::Class
        ),
        Ok(())
    ));

    let attribute_invalid = Attribute::LineNumberTable {
        name_index: 0,
        line_numbers: vec![LineNumber {
            start_pc: 10,
            line_number: 1,
        }],
    };
    assert!(matches!(
        verify(&ClassFile::default(), &[attribute_invalid], context),
        Err(VerificationError { .. })
    ));
}

#[test]
fn test_verify_local_variable_table() {
    let constants = vec![Constant::utf8("name"), Constant::utf8("descriptor")];
    let class_file = create_class_file(constants);
    let attribute = Attribute::LocalVariableTable {
        name_index: 0,
        variables: vec![LocalVariableTable {
            start_pc: 0,
            length: 1,
            name_index: 1,
            descriptor_index: 2,
            index: 0,
        }],
    };
    let method = Method::default();
    let context = AttributeContext::Code(&method, 10);

    assert!(verify(&class_file, std::slice::from_ref(&attribute), context).is_ok());

    // A misplaced LocalVariableTable is ignored at method level.
    assert!(
        verify(
            &class_file,
            std::slice::from_ref(&attribute),
            AttributeContext::Method(&method)
        )
        .is_ok()
    );

    // A misplaced debug attribute is also ignored at class level.
    assert!(matches!(
        verify(
            &class_file,
            std::slice::from_ref(&attribute),
            AttributeContext::Class
        ),
        Ok(())
    ));

    let attribute_range = Attribute::LocalVariableTable {
        name_index: 0,
        variables: vec![LocalVariableTable {
            start_pc: 9,
            length: 2,
            name_index: 1,
            descriptor_index: 2,
            index: 0,
        }],
    };
    assert!(matches!(
        verify(&class_file, &[attribute_range], context),
        Err(VerificationError { .. })
    ));

    let attribute_name = Attribute::LocalVariableTable {
        name_index: 0,
        variables: vec![LocalVariableTable {
            start_pc: 0,
            length: 1,
            name_index: 3,
            descriptor_index: 2,
            index: 0,
        }],
    };
    assert!(matches!(
        verify(&class_file, &[attribute_name], context),
        Err(InvalidConstantPoolIndex(3))
    ));

    let attribute_desc = Attribute::LocalVariableTable {
        name_index: 0,
        variables: vec![LocalVariableTable {
            start_pc: 0,
            length: 1,
            name_index: 1,
            descriptor_index: 3,
            index: 0,
        }],
    };
    assert!(matches!(
        verify(&class_file, &[attribute_desc], context),
        Err(InvalidConstantPoolIndex(3))
    ));
}

#[test]
fn test_verify_local_variable_type_table() {
    let constants = vec![Constant::utf8("name"), Constant::utf8("signature")];
    let class_file = create_class_file(constants);
    let attribute = Attribute::LocalVariableTypeTable {
        name_index: 0,
        variable_types: vec![LocalVariableTypeTable {
            start_pc: 0,
            length: 1,
            name_index: 1,
            signature_index: 2,
            index: 0,
        }],
    };
    let method = Method::default();
    let context = AttributeContext::Code(&method, 10);

    assert!(verify(&class_file, std::slice::from_ref(&attribute), context).is_ok());

    // A misplaced LocalVariableTypeTable is ignored at method level.
    assert!(
        verify(
            &class_file,
            std::slice::from_ref(&attribute),
            AttributeContext::Method(&method)
        )
        .is_ok()
    );

    // A misplaced debug attribute is also ignored at class level.
    assert!(matches!(
        verify(
            &class_file,
            std::slice::from_ref(&attribute),
            AttributeContext::Class
        ),
        Ok(())
    ));

    let attribute_range = Attribute::LocalVariableTypeTable {
        name_index: 0,
        variable_types: vec![LocalVariableTypeTable {
            start_pc: 9,
            length: 2,
            name_index: 1,
            signature_index: 2,
            index: 0,
        }],
    };
    assert!(matches!(
        verify(&class_file, &[attribute_range], context),
        Err(VerificationError { .. })
    ));

    let attribute_name = Attribute::LocalVariableTypeTable {
        name_index: 0,
        variable_types: vec![LocalVariableTypeTable {
            start_pc: 0,
            length: 1,
            name_index: 3,
            signature_index: 2,
            index: 0,
        }],
    };
    assert!(matches!(
        verify(&class_file, &[attribute_name], context),
        Err(InvalidConstantPoolIndex(3))
    ));

    let attribute_sig = Attribute::LocalVariableTypeTable {
        name_index: 0,
        variable_types: vec![LocalVariableTypeTable {
            start_pc: 0,
            length: 1,
            name_index: 1,
            signature_index: 3,
            index: 0,
        }],
    };
    assert!(matches!(
        verify(&class_file, &[attribute_sig], context),
        Err(InvalidConstantPoolIndex(3))
    ));
}

#[test]
fn test_verify_deprecated() {
    let attribute = Attribute::Deprecated { name_index: 0 };
    let context = AttributeContext::Class;

    assert!(
        verify(
            &ClassFile::default(),
            std::slice::from_ref(&attribute),
            context
        )
        .is_ok()
    );

    let method = Method::default();
    assert!(matches!(
        verify(
            &ClassFile::default(),
            &[attribute],
            AttributeContext::Code(&method, 0)
        ),
        Ok(())
    ));
}

#[test]
fn test_verify_unknown_attribute() {
    let attribute = Attribute::Unknown {
        name_index: 0,
        info: vec![],
    };
    let context = AttributeContext::Class;
    assert!(verify(&ClassFile::default(), &[attribute], context).is_ok());
}

#[test]
fn test_verify_bootstrap_methods() {
    let constants = vec![
        Constant::MethodHandle {
            reference_kind: crate::ReferenceKind::InvokeStatic,
            reference_index: 2,
        },
        Constant::Integer(42),
    ];
    let class_file = create_class_file(constants);
    let attribute = Attribute::BootstrapMethods {
        name_index: 0,
        methods: vec![BootstrapMethod {
            bootstrap_method_ref: 1,
            arguments: vec![2],
        }],
    };
    let context = AttributeContext::Class;

    assert!(verify(&class_file, std::slice::from_ref(&attribute), context).is_ok());

    assert!(matches!(
        verify(
            &class_file,
            std::slice::from_ref(&attribute),
            AttributeContext::Method(&Method::default())
        ),
        Ok(())
    ));

    let attribute_invalid_ref = Attribute::BootstrapMethods {
        name_index: 0,
        methods: vec![BootstrapMethod {
            bootstrap_method_ref: 2,
            arguments: vec![2],
        }],
    };
    assert!(matches!(
        verify(&class_file, &[attribute_invalid_ref], context),
        Err(InvalidConstantPoolIndexType(2))
    ));

    let attribute_invalid_arg = Attribute::BootstrapMethods {
        name_index: 0,
        methods: vec![BootstrapMethod {
            bootstrap_method_ref: 1,
            arguments: vec![3],
        }],
    };
    assert!(matches!(
        verify(&class_file, &[attribute_invalid_arg], context),
        Err(InvalidConstantPoolIndex(3))
    ));
}

#[test]
fn test_verify_method_parameters() {
    let constants = vec![Constant::utf8("param")];
    let class_file = create_class_file(constants);
    let attribute = Attribute::MethodParameters {
        name_index: 0,
        parameters: vec![MethodParameter {
            name_index: 1,
            access_flags: MethodParameterAccessFlags::empty(),
        }],
    };
    let method = Method::default();
    let context = AttributeContext::Method(&method);

    assert!(verify(&class_file, std::slice::from_ref(&attribute), context).is_ok());

    assert!(matches!(
        verify(
            &class_file,
            std::slice::from_ref(&attribute),
            AttributeContext::Class
        ),
        Ok(())
    ));

    let attribute_invalid = Attribute::MethodParameters {
        name_index: 0,
        parameters: vec![MethodParameter {
            name_index: 2,
            access_flags: MethodParameterAccessFlags::empty(),
        }],
    };
    assert!(matches!(
        verify(&class_file, &[attribute_invalid], context),
        Err(InvalidConstantPoolIndex(2))
    ));
}

#[test]
fn test_verify_optional_zero_indexes() {
    let class_file = create_class_file(vec![
        Constant::Class(2),
        Constant::utf8("Inner"),
        Constant::Module(4),
        Constant::utf8("module"),
    ]);
    let class_context = AttributeContext::Class;

    assert!(
        verify(
            &class_file,
            &[Attribute::InnerClasses {
                name_index: 0,
                classes: vec![InnerClass {
                    class_info_index: 1,
                    outer_class_info_index: 0,
                    name_index: 0,
                    access_flags: NestedClassAccessFlags::empty(),
                }],
            }],
            class_context,
        )
        .is_ok()
    );

    let method = Method::default();
    assert!(
        verify(
            &class_file,
            &[Attribute::MethodParameters {
                name_index: 0,
                parameters: vec![MethodParameter {
                    name_index: 0,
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
            &[Attribute::Module {
                name_index: 0,
                module: Box::new(crate::attributes::ModuleAttribute {
                    module_name_index: 3,
                    flags: ModuleAccessFlags::empty(),
                    version_index: 0,
                    requires: vec![Requires {
                        index: 3,
                        flags: RequiresFlags::empty(),
                        version_index: 0,
                    }],
                    exports: Vec::new(),
                    opens: Vec::new(),
                    uses: Vec::new(),
                    provides: Vec::new()
                })
            }],
            class_context,
        )
        .is_ok()
    );
}

#[test]
fn test_verify_nest_host() {
    let constants = vec![Constant::Class(2), Constant::utf8("Host")];
    let class_file = create_class_file(constants);
    let attribute = Attribute::NestHost {
        name_index: 0,
        host_class_index: 1,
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
fn test_verify_nest_members() {
    let constants = vec![Constant::Class(2), Constant::utf8("Member")];
    let class_file = create_class_file(constants);
    let attribute = Attribute::NestMembers {
        name_index: 0,
        class_indexes: vec![1],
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
fn test_verify_record() {
    let constants = vec![Constant::utf8("name"), Constant::utf8("I")];
    let class_file = create_class_file(constants);
    let attribute = Attribute::Record {
        name_index: 0,
        records: vec![Record {
            name_index: 1,
            descriptor_index: 2,
            attributes: vec![],
        }],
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
fn test_verify_permitted_subclasses() {
    let constants = vec![Constant::Class(2), Constant::utf8("Sub")];
    let class_file = create_class_file(constants);
    let attribute = Attribute::PermittedSubclasses {
        name_index: 0,
        class_indexes: vec![1],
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
fn test_verify_inner_class_enclosing_invalid_paths() {
    let class_context = AttributeContext::Class;

    let empty_class = create_class_file(Vec::new());
    let class_file = create_class_file(vec![
        Constant::Class(2),
        Constant::utf8("Class"),
        Constant::NameAndType {
            name_index: 2,
            descriptor_index: 2,
        },
    ]);

    let missing_inner_class = Attribute::InnerClasses {
        name_index: 0,
        classes: vec![InnerClass {
            class_info_index: 1,
            outer_class_info_index: 0,
            name_index: 0,
            access_flags: NestedClassAccessFlags::empty(),
        }],
    };
    assert!(matches!(
        verify(&empty_class, &[missing_inner_class], class_context),
        Err(InvalidConstantPoolIndex(1))
    ));

    let missing_outer_class = Attribute::InnerClasses {
        name_index: 0,
        classes: vec![InnerClass {
            class_info_index: 1,
            outer_class_info_index: 4,
            name_index: 0,
            access_flags: NestedClassAccessFlags::empty(),
        }],
    };
    assert!(matches!(
        verify(&class_file, &[missing_outer_class], class_context),
        Err(InvalidConstantPoolIndex(4))
    ));

    let missing_inner_name = Attribute::InnerClasses {
        name_index: 0,
        classes: vec![InnerClass {
            class_info_index: 1,
            outer_class_info_index: 0,
            name_index: 4,
            access_flags: NestedClassAccessFlags::empty(),
        }],
    };
    assert!(matches!(
        verify(&class_file, &[missing_inner_name], class_context),
        Err(InvalidConstantPoolIndex(4))
    ));

    assert!(matches!(
        verify(
            &empty_class,
            &[Attribute::EnclosingMethod {
                name_index: 0,
                class_index: 1,
                method_index: 0,
            }],
            class_context,
        ),
        Err(InvalidConstantPoolIndex(1))
    ));
    assert!(matches!(
        verify(
            &class_file,
            &[Attribute::EnclosingMethod {
                name_index: 0,
                class_index: 1,
                method_index: 4,
            }],
            class_context,
        ),
        Err(InvalidConstantPoolIndex(4))
    ));
}

#[test]
fn test_verify_signature_source_local_var_invalid_paths() {
    let method = Method::default();
    let class_context = AttributeContext::Class;
    let code_context = AttributeContext::Code(&method, 10);
    let int_class = create_class_file(vec![Constant::Integer(1), Constant::utf8("ok")]);

    assert!(matches!(
        verify(
            &int_class,
            &[Attribute::Signature {
                name_index: 0,
                signature_index: 1,
            }],
            class_context,
        ),
        Err(InvalidConstantPoolIndexType(1))
    ));
    assert!(matches!(
        verify(
            &int_class,
            &[Attribute::SourceFile {
                name_index: 0,
                source_file_index: 1,
            }],
            class_context,
        ),
        Err(InvalidConstantPoolIndexType(1))
    ));

    assert!(matches!(
        verify(
            &int_class,
            &[Attribute::LocalVariableTable {
                name_index: 0,
                variables: vec![LocalVariableTable {
                    start_pc: 0,
                    length: 1,
                    name_index: 1,
                    descriptor_index: 2,
                    index: 0,
                }],
            }],
            code_context,
        ),
        Err(InvalidConstantPoolIndexType(1))
    ));
    assert!(matches!(
        verify(
            &int_class,
            &[Attribute::LocalVariableTable {
                name_index: 0,
                variables: vec![LocalVariableTable {
                    start_pc: 0,
                    length: 1,
                    name_index: 2,
                    descriptor_index: 1,
                    index: 0,
                }],
            }],
            code_context,
        ),
        Err(InvalidConstantPoolIndexType(1))
    ));

    assert!(matches!(
        verify(
            &int_class,
            &[Attribute::LocalVariableTypeTable {
                name_index: 0,
                variable_types: vec![LocalVariableTypeTable {
                    start_pc: 0,
                    length: 1,
                    name_index: 1,
                    signature_index: 2,
                    index: 0,
                }],
            }],
            code_context,
        ),
        Err(InvalidConstantPoolIndexType(1))
    ));
    assert!(matches!(
        verify(
            &int_class,
            &[Attribute::LocalVariableTypeTable {
                name_index: 0,
                variable_types: vec![LocalVariableTypeTable {
                    start_pc: 0,
                    length: 1,
                    name_index: 2,
                    signature_index: 1,
                    index: 0,
                }],
            }],
            code_context,
        ),
        Err(InvalidConstantPoolIndexType(1))
    ));
}

#[test]
fn anonymous_inner_class_outer_index_is_version_sensitive() {
    let mut class_file = create_class_file(vec![
        Constant::utf8("Inner"),
        Constant::Class(1),
        Constant::utf8("Outer"),
        Constant::Class(3),
    ]);
    let inner = InnerClass {
        class_info_index: 2,
        outer_class_info_index: 4,
        name_index: 0,
        access_flags: NestedClassAccessFlags::empty(),
    };
    class_file.version = JAVA_7;
    assert!(verify_inner_classes(&class_file, std::slice::from_ref(&inner)).is_err());
    class_file.version = JAVA_6;
    assert!(verify_inner_classes(&class_file, &[inner]).is_ok());
}
