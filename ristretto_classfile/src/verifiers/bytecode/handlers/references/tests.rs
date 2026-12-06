use super::ConstantPoolResolver;
use crate::Version;
use crate::class_file::ClassFile;
use crate::constant::Constant;
use crate::constant_pool::ConstantPool;
use crate::verifiers::error::Result;

mod invocations;
mod operations;

// Helper function to create a class file with a complete constant pool for testing
fn create_test_class_file_with_refs() -> ClassFile<'static> {
    let mut constant_pool = ConstantPool::default();

    // Index 1: Utf8 "TestClass"
    constant_pool.add(Constant::utf8("TestClass")).unwrap();
    // Index 2: Class(1); TestClass
    constant_pool.add(Constant::Class(1)).unwrap();

    // Index 3: Utf8 "testField"
    constant_pool.add(Constant::utf8("testField")).unwrap();
    // Index 4: Utf8 "I" (int descriptor)
    constant_pool.add(Constant::utf8("I")).unwrap();
    // Index 5: NameAndType(3, 4); testField:I
    constant_pool
        .add(Constant::NameAndType {
            name_index: 3,
            descriptor_index: 4,
        })
        .unwrap();
    // Index 6: Fieldref(2, 5); TestClass.testField:I
    constant_pool
        .add(Constant::FieldRef {
            class_index: 2,
            name_and_type_index: 5,
        })
        .unwrap();

    // Index 7: Utf8 "testMethod"
    constant_pool.add(Constant::utf8("testMethod")).unwrap();
    // Index 8: Utf8 "(I)V" (method descriptor)
    constant_pool.add(Constant::utf8("(I)V")).unwrap();
    // Index 9: NameAndType(7, 8); testMethod:(I)V
    constant_pool
        .add(Constant::NameAndType {
            name_index: 7,
            descriptor_index: 8,
        })
        .unwrap();
    // Index 10: Methodref(2, 9); TestClass.testMethod:(I)V
    constant_pool
        .add(Constant::MethodRef {
            class_index: 2,
            name_and_type_index: 9,
        })
        .unwrap();

    // Index 11: Utf8 "InterfaceClass"
    constant_pool.add(Constant::utf8("InterfaceClass")).unwrap();
    // Index 12: Class(11); InterfaceClass
    constant_pool.add(Constant::Class(11)).unwrap();
    // Index 13: InterfaceMethodref(12, 9); InterfaceClass.testMethod:(I)V
    constant_pool
        .add(Constant::InterfaceMethodRef {
            class_index: 12,
            name_and_type_index: 9,
        })
        .unwrap();

    // Index 14: InvokeDynamic(0, 9); bootstrap method 0, testMethod:(I)V
    constant_pool
        .add(Constant::InvokeDynamic {
            bootstrap_method_attr_index: 0,
            name_and_type_index: 9,
        })
        .unwrap();

    ClassFile {
        version: Version::Java8 { minor: 0 },
        constant_pool,
        access_flags: crate::ClassAccessFlags::PUBLIC,
        this_class: 2,
        super_class: 0,
        interfaces: vec![],
        fields: vec![],
        methods: vec![],
        attributes: vec![],
        code_source_url: None,
    }
}

fn assert_resolver_error<T>(
    mutate: impl FnOnce(&mut ClassFile<'static>),
    resolve: impl FnOnce(&ConstantPoolResolver<'_>) -> Result<T>,
) {
    let mut class_file = create_test_class_file_with_refs();
    mutate(&mut class_file);
    let resolver = ConstantPoolResolver::new(&class_file);
    assert!(resolve(&resolver).is_err());
}

#[test]
fn test_constant_pool_resolver_new() {
    let class_file = create_test_class_file_with_refs();
    let resolver = ConstantPoolResolver::new(&class_file);
    assert_eq!(resolver.class_file, &class_file);
}

#[test]
fn test_resolve_field_ref_success() {
    let class_file = create_test_class_file_with_refs();
    let resolver = ConstantPoolResolver::new(&class_file);

    let (class_name, field_name, descriptor) = resolver.resolve_field_ref(6).unwrap();

    assert_eq!(class_name, "TestClass");
    assert_eq!(field_name, "testField");
    assert_eq!(descriptor, "I");
}

#[test]
fn test_resolve_field_ref_invalid_index_fails() {
    let class_file = create_test_class_file_with_refs();
    let resolver = ConstantPoolResolver::new(&class_file);

    let result = resolver.resolve_field_ref(999);
    assert!(result.is_err());
}

#[test]
fn test_resolve_field_ref_wrong_constant_type_fails() {
    let class_file = create_test_class_file_with_refs();
    let resolver = ConstantPoolResolver::new(&class_file);

    // Index 10 is a Methodref, not a Fieldref
    let result = resolver.resolve_field_ref(10);
    assert!(result.is_err());
}

#[test]
fn test_resolve_method_ref_success() {
    let class_file = create_test_class_file_with_refs();
    let resolver = ConstantPoolResolver::new(&class_file);

    let (class_name, method_name, descriptor) = resolver.resolve_method_ref(10).unwrap();

    assert_eq!(class_name, "TestClass");
    assert_eq!(method_name, "testMethod");
    assert_eq!(descriptor, "(I)V");
}

#[test]
fn test_resolve_method_ref_interface_method_success() {
    let class_file = create_test_class_file_with_refs();
    let resolver = ConstantPoolResolver::new(&class_file);

    let (class_name, method_name, descriptor) = resolver.resolve_method_ref(13).unwrap();

    assert_eq!(class_name, "InterfaceClass");
    assert_eq!(method_name, "testMethod");
    assert_eq!(descriptor, "(I)V");
}

#[test]
fn test_resolve_method_ref_invalid_index_fails() {
    let class_file = create_test_class_file_with_refs();
    let resolver = ConstantPoolResolver::new(&class_file);

    let result = resolver.resolve_method_ref(999);
    assert!(result.is_err());
}

#[test]
fn test_resolve_method_ref_wrong_constant_type_fails() {
    let class_file = create_test_class_file_with_refs();
    let resolver = ConstantPoolResolver::new(&class_file);

    // Index 6 is a Fieldref, not a Methodref
    let result = resolver.resolve_method_ref(6);
    assert!(result.is_err());
}

#[test]
fn test_resolve_class_success() {
    let class_file = create_test_class_file_with_refs();
    let resolver = ConstantPoolResolver::new(&class_file);

    let class_name = resolver.resolve_class(2).unwrap();
    assert_eq!(class_name, "TestClass");
}

#[test]
fn test_resolve_class_interface_success() {
    let class_file = create_test_class_file_with_refs();
    let resolver = ConstantPoolResolver::new(&class_file);

    let class_name = resolver.resolve_class(12).unwrap();
    assert_eq!(class_name, "InterfaceClass");
}

#[test]
fn test_resolve_class_invalid_index_fails() {
    let class_file = create_test_class_file_with_refs();
    let resolver = ConstantPoolResolver::new(&class_file);

    let result = resolver.resolve_class(999);
    assert!(result.is_err());
}

#[test]
fn test_resolve_class_wrong_constant_type_fails() {
    let class_file = create_test_class_file_with_refs();
    let resolver = ConstantPoolResolver::new(&class_file);

    // Index 1 is a Utf8, not a Class
    let result = resolver.resolve_class(1);
    assert!(result.is_err());
}

#[test]
fn test_resolve_invoke_dynamic_success() {
    let class_file = create_test_class_file_with_refs();
    let resolver = ConstantPoolResolver::new(&class_file);

    let descriptor = resolver.resolve_invoke_dynamic(14).unwrap();
    assert_eq!(descriptor, "(I)V");
}

#[test]
fn test_resolve_invoke_dynamic_invalid_index_fails() {
    let class_file = create_test_class_file_with_refs();
    let resolver = ConstantPoolResolver::new(&class_file);

    let result = resolver.resolve_invoke_dynamic(999);
    assert!(result.is_err());
}

#[test]
fn test_resolve_invoke_dynamic_wrong_constant_type_fails() {
    let class_file = create_test_class_file_with_refs();
    let resolver = ConstantPoolResolver::new(&class_file);

    // Index 10 is a Methodref, not an InvokeDynamic
    let result = resolver.resolve_invoke_dynamic(10);
    assert!(result.is_err());
}

#[test]
fn test_resolver_malformed_field_ref_components_fail() {
    assert_resolver_error(
        |class_file| {
            class_file
                .constant_pool
                .set(
                    6,
                    Constant::FieldRef {
                        class_index: 999,
                        name_and_type_index: 5,
                    },
                )
                .unwrap();
        },
        |resolver| resolver.resolve_field_ref(6),
    );
    assert_resolver_error(
        |class_file| {
            class_file
                .constant_pool
                .set(
                    6,
                    Constant::FieldRef {
                        class_index: 2,
                        name_and_type_index: 999,
                    },
                )
                .unwrap();
        },
        |resolver| resolver.resolve_field_ref(6),
    );
    assert_resolver_error(
        |class_file| {
            class_file
                .constant_pool
                .set(
                    5,
                    Constant::NameAndType {
                        name_index: 999,
                        descriptor_index: 4,
                    },
                )
                .unwrap();
        },
        |resolver| resolver.resolve_field_ref(6),
    );
    assert_resolver_error(
        |class_file| {
            class_file
                .constant_pool
                .set(
                    5,
                    Constant::NameAndType {
                        name_index: 3,
                        descriptor_index: 999,
                    },
                )
                .unwrap();
        },
        |resolver| resolver.resolve_field_ref(6),
    );
}

#[test]
fn test_resolver_malformed_method_ref_components_fail() {
    assert_resolver_error(
        |class_file| {
            class_file
                .constant_pool
                .set(
                    10,
                    Constant::MethodRef {
                        class_index: 999,
                        name_and_type_index: 9,
                    },
                )
                .unwrap();
        },
        |resolver| resolver.resolve_method_ref(10),
    );
    assert_resolver_error(
        |class_file| {
            class_file
                .constant_pool
                .set(
                    10,
                    Constant::MethodRef {
                        class_index: 2,
                        name_and_type_index: 999,
                    },
                )
                .unwrap();
        },
        |resolver| resolver.resolve_method_ref(10),
    );
    assert_resolver_error(
        |class_file| {
            class_file
                .constant_pool
                .set(
                    9,
                    Constant::NameAndType {
                        name_index: 999,
                        descriptor_index: 8,
                    },
                )
                .unwrap();
        },
        |resolver| resolver.resolve_method_ref(10),
    );
    assert_resolver_error(
        |class_file| {
            class_file
                .constant_pool
                .set(
                    9,
                    Constant::NameAndType {
                        name_index: 7,
                        descriptor_index: 999,
                    },
                )
                .unwrap();
        },
        |resolver| resolver.resolve_method_ref(10),
    );
}

#[test]
fn test_resolver_malformed_invoke_dynamic_components_fail() {
    assert_resolver_error(
        |class_file| {
            class_file
                .constant_pool
                .set(
                    14,
                    Constant::InvokeDynamic {
                        bootstrap_method_attr_index: 0,
                        name_and_type_index: 999,
                    },
                )
                .unwrap();
        },
        |resolver| resolver.resolve_invoke_dynamic(14),
    );
    assert_resolver_error(
        |class_file| {
            class_file
                .constant_pool
                .set(
                    9,
                    Constant::NameAndType {
                        name_index: 7,
                        descriptor_index: 999,
                    },
                )
                .unwrap();
        },
        |resolver| resolver.resolve_invoke_dynamic(14),
    );
}
