use super::FastPathVerifier;
use crate::attributes::{Attribute, ExceptionTableEntry, Instruction};
use crate::class_file::ClassFile;
use crate::constant::Constant;
use crate::constant_pool::ConstantPool;
use crate::method::Method;
use crate::method_access_flags::MethodAccessFlags;
use crate::verifiers::bytecode::config::VerifierConfig;
use crate::verifiers::bytecode::handlers::test_utils::MockContext;
use crate::{CONSTRUCTOR_NAME, Version};

mod edge_cases;
mod verification;

type TestFastPathVerifier<'a> = FastPathVerifier<'a, MockContext>;

fn create_mock_class_file() -> ClassFile<'static> {
    let mut constant_pool = ConstantPool::default();
    constant_pool.add(Constant::utf8("TestClass")).unwrap();
    let this_class_index = constant_pool.add(Constant::Class(1)).unwrap();
    constant_pool.add(Constant::utf8("testMethod")).unwrap();
    constant_pool.add(Constant::utf8("()V")).unwrap();
    constant_pool.add(Constant::utf8("Code")).unwrap();

    ClassFile {
        version: Version::Java8 { minor: 0 },
        constant_pool,
        access_flags: crate::ClassAccessFlags::PUBLIC,
        this_class: this_class_index,
        super_class: 0,
        interfaces: vec![],
        fields: vec![],
        methods: vec![],
        attributes: vec![],
        code_source_url: None,
    }
}

struct ReferenceClassFile {
    class_file: ClassFile<'static>,
    class_index: u16,
    array_class_index: u16,
    field_index: u16,
    long_field_index: u16,
    init_index: u16,
    virtual_index: u16,
    static_index: u16,
    interface_index: u16,
    dynamic_index: u16,
}

fn create_reference_class_file() -> ReferenceClassFile {
    let mut class_file = create_mock_class_file();
    let class_index = class_file.this_class;
    let array_class_index = class_file.constant_pool.add_class("[[LTestClass;").unwrap();
    let field_index = class_file
        .constant_pool
        .add_field_ref(class_index, "value", "I")
        .unwrap();
    let long_field_index = class_file
        .constant_pool
        .add_field_ref(class_index, "wide", "J")
        .unwrap();
    let init_index = class_file
        .constant_pool
        .add_method_ref(class_index, CONSTRUCTOR_NAME, "()V")
        .unwrap();
    let virtual_index = class_file
        .constant_pool
        .add_method_ref(class_index, "virtualMethod", "()I")
        .unwrap();
    let static_index = class_file
        .constant_pool
        .add_method_ref(class_index, "staticMethod", "()I")
        .unwrap();
    let interface_index = class_file
        .constant_pool
        .add_interface_method_ref(class_index, "interfaceMethod", "()I")
        .unwrap();
    let dynamic_index = class_file
        .constant_pool
        .add_invoke_dynamic(0, "dynamicMethod", "()I")
        .unwrap();

    ReferenceClassFile {
        class_file,
        class_index,
        array_class_index,
        field_index,
        long_field_index,
        init_index,
        virtual_index,
        static_index,
        interface_index,
        dynamic_index,
    }
}

fn method_with(
    access_flags: MethodAccessFlags,
    descriptor_index: u16,
    code: Vec<Instruction>,
    max_stack: u16,
    max_locals: u16,
    attributes: Vec<Attribute>,
    exception_table: Vec<ExceptionTableEntry>,
) -> Method {
    Method {
        access_flags,
        name_index: 3,
        descriptor_index,
        attributes: vec![Attribute::Code {
            name_index: 5,
            max_stack,
            max_locals,
            code,
            exception_table,
            attributes,
        }],
    }
}

fn static_method(code: Vec<Instruction>, max_stack: u16, max_locals: u16) -> Method {
    method_with(
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        4,
        code,
        max_stack,
        max_locals,
        Vec::new(),
        Vec::new(),
    )
}

fn fast_verifier<'a>(
    class_file: &'a ClassFile<'static>,
    method: &'a Method,
    context: &'a MockContext,
    config: &'a VerifierConfig,
) -> TestFastPathVerifier<'a> {
    TestFastPathVerifier::new(class_file, method, context, config).unwrap()
}
