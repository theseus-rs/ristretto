use super::super::FastPathResult;
use super::{
    ReferenceClassFile, TestFastPathVerifier, create_mock_class_file, create_reference_class_file,
    fast_verifier, method_with, static_method,
};
use crate::attributes::{self, ArrayType, Attribute, ExceptionTableEntry, Instruction, StackFrame};
use crate::method::Method;
use crate::method_access_flags::MethodAccessFlags;
use crate::verifiers::bytecode::config::VerifierConfig;
use crate::verifiers::bytecode::control_flow::CodeInfo;
use crate::verifiers::bytecode::frame::Frame;
use crate::verifiers::bytecode::handlers::test_utils::MockContext;
use crate::verifiers::bytecode::type_system::VerificationType;
use crate::verifiers::context::VerificationContext;
use crate::verifiers::error::VerifyError;
use crate::{CONSTRUCTOR_NAME, JAVA_6, JavaStr, JavaString};

#[test]
fn test_fast_path_simple_method() {
    let class_file = create_mock_class_file();
    let code = vec![Instruction::Return];
    let code_attribute = Attribute::Code {
        name_index: 5,
        max_stack: 1,
        max_locals: 1,
        code,
        exception_table: vec![],
        attributes: vec![],
    };

    let method = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: 3,
        descriptor_index: 4,
        attributes: vec![code_attribute],
    };

    let config = VerifierConfig::default();
    let context = MockContext::PERMISSIVE;

    let mut verifier = TestFastPathVerifier::new(&class_file, &method, &context, &config).unwrap();
    let result = verifier.verify();

    assert!(matches!(result, FastPathResult::Success));
}

#[test]
fn test_fast_path_arithmetic() {
    let class_file = create_mock_class_file();
    let code = vec![
        Instruction::Iconst_1,
        Instruction::Iconst_2,
        Instruction::Iadd,
        Instruction::Pop,
        Instruction::Return,
    ];
    let code_attribute = Attribute::Code {
        name_index: 5,
        max_stack: 2,
        max_locals: 1,
        code,
        exception_table: vec![],
        attributes: vec![],
    };

    let method = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: 3,
        descriptor_index: 4,
        attributes: vec![code_attribute],
    };

    let config = VerifierConfig::default();
    let context = MockContext::PERMISSIVE;

    let mut verifier = TestFastPathVerifier::new(&class_file, &method, &context, &config).unwrap();
    let result = verifier.verify();

    assert!(matches!(result, FastPathResult::Success));
}

#[test]
fn test_debug_trace_and_context_methods() {
    let class_file = create_mock_class_file();
    let method = static_method(vec![Instruction::Return], 0, 0);
    let config = VerifierConfig::default().with_trace(true);
    let context = MockContext::PERMISSIVE;
    let verifier = fast_verifier(&class_file, &method, &context, &config);

    let debug = format!("{verifier:?}");
    assert!(debug.contains("FastPathVerifier"));
    assert!(verifier.trace().is_enabled());
    assert!(
        context
            .is_subclass(&JavaStr::cow_from_str("A"), &JavaStr::cow_from_str("B"))
            .unwrap()
    );
    assert!(
        context
            .is_assignable(&JavaStr::cow_from_str("A"), &JavaStr::cow_from_str("B"))
            .unwrap()
    );
    assert_eq!(
        "java/lang/Object",
        context
            .common_superclass(&JavaStr::cow_from_str("A"), &JavaStr::cow_from_str("B"))
            .unwrap()
    );
    let diagnostic = verifier.create_diagnostic(7, "message");
    assert_eq!(7, diagnostic.pc);
}

#[test]
fn test_fast_path_constructor_and_parameter_initial_frames() {
    let mut class_file = create_mock_class_file();
    let init_name = class_file.constant_pool.add_utf8(CONSTRUCTOR_NAME).unwrap();
    let descriptor = class_file
        .constant_pool
        .add_utf8("(JDLTestClass;)V")
        .unwrap();
    let method = method_with(
        MethodAccessFlags::PUBLIC,
        descriptor,
        vec![Instruction::Return],
        0,
        7,
        Vec::new(),
        Vec::new(),
    );
    let config = VerifierConfig::default();
    let context = MockContext::PERMISSIVE;

    let mut constructor = method.clone();
    constructor.name_index = init_name;
    let frame = TestFastPathVerifier::create_initial_frame_static(
        &constructor,
        &class_file,
        &JavaStr::cow_from_str("TestClass"),
        &JavaStr::cow_from_str(CONSTRUCTOR_NAME),
        7,
        1,
    )
    .unwrap();
    assert_eq!(frame.locals[0], VerificationType::UninitializedThis);
    assert_eq!(frame.locals[1], VerificationType::Long);
    assert_eq!(frame.locals[2], VerificationType::Top);
    assert_eq!(frame.locals[3], VerificationType::Double);
    assert_eq!(frame.locals[4], VerificationType::Top);
    assert_eq!(
        frame.locals[5],
        VerificationType::Object(JavaString::from("TestClass"))
    );

    let small = TestFastPathVerifier::create_initial_frame_static(
        &method,
        &class_file,
        &JavaStr::cow_from_str("TestClass"),
        &JavaStr::cow_from_str("testMethod"),
        2,
        1,
    );
    assert!(small.is_err());

    let verifier = fast_verifier(&class_file, &constructor, &context, &config);
    assert_eq!(
        verifier.create_initial_frame().unwrap().locals[0],
        VerificationType::UninitializedThis
    );
}

#[test]
fn test_fast_path_stackmap_and_control_flow_outcomes() {
    let mut class_file = create_mock_class_file();
    class_file.version = JAVA_6;
    let context = MockContext::PERMISSIVE;
    let strict = VerifierConfig::default();
    let permissive = VerifierConfig::permissive();
    let code = vec![Instruction::Goto(4), Instruction::Nop, Instruction::Return];
    let method = static_method(code, 0, 0);

    let mut strict_verifier = fast_verifier(&class_file, &method, &context, &strict);
    assert!(matches!(
        strict_verifier.verify(),
        FastPathResult::Failed(_)
    ));

    let mut permissive_verifier = fast_verifier(&class_file, &method, &context, &permissive);
    assert!(matches!(
        permissive_verifier.verify(),
        FastPathResult::NeedsFallback(_)
    ));

    let stackmap_method = method_with(
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        4,
        vec![Instruction::Goto(3), Instruction::Return],
        0,
        0,
        vec![Attribute::StackMapTable {
            name_index: 5,
            frames: vec![StackFrame::SameFrame { frame_type: 3 }],
        }],
        Vec::new(),
    );
    let mut verifier = fast_verifier(&class_file, &stackmap_method, &context, &strict);
    assert!(matches!(verifier.verify(), FastPathResult::Success));

    let seeded_stackmap_method = method_with(
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        4,
        vec![Instruction::Nop, Instruction::Return],
        0,
        0,
        vec![Attribute::StackMapTable {
            name_index: 5,
            frames: vec![StackFrame::SameFrame { frame_type: 0 }],
        }],
        Vec::new(),
    );
    let mut inferred_frame_verifier =
        fast_verifier(&class_file, &seeded_stackmap_method, &context, &permissive);
    inferred_frame_verifier.jump_targets.insert(1);
    assert!(matches!(
        inferred_frame_verifier.verify(),
        FastPathResult::Success
    ));

    assert!(TestFastPathVerifier::is_fallback_eligible(
        &VerifyError::VerifyError("merge point missing".to_string())
    ));
    assert!(TestFastPathVerifier::is_fallback_eligible(
        &VerifyError::VerifyError(
            "Merge point at offset 1 requires StackMapTable frame".to_string()
        )
    ));
    assert!(TestFastPathVerifier::is_fallback_eligible(
        &VerifyError::VerifyError("Missing frame".to_string())
    ));
    assert!(TestFastPathVerifier::is_fallback_eligible(
        &VerifyError::VerifyError("StackMapTable missing".to_string())
    ));
    assert!(!TestFastPathVerifier::is_fallback_eligible(
        &VerifyError::VerifyError("StackMapTable mismatch".to_string())
    ));
    assert!(!TestFastPathVerifier::is_fallback_eligible(
        &VerifyError::ClassFormatError("bad".to_string())
    ));
}

#[test]
fn test_fast_path_frame_compatibility_and_successor_paths() {
    let class_file = create_mock_class_file();
    let method = static_method(vec![Instruction::Return], 0, 0);
    let config = VerifierConfig::permissive();
    let context = MockContext::PERMISSIVE;
    let verifier = fast_verifier(&class_file, &method, &context, &config);

    let mut computed = Frame::new(2, 2);
    computed.push(VerificationType::Integer).unwrap();
    let mut expected = Frame::new(2, 2);
    assert!(
        verifier
            .validate_frame_compatibility(&computed, &expected, 0)
            .is_err()
    );

    expected
        .push(VerificationType::Object(JavaString::from(
            "java/lang/Object",
        )))
        .unwrap();
    assert!(
        verifier
            .validate_frame_compatibility(&computed, &expected, 0)
            .is_err()
    );

    let mut local_computed = Frame::new(1, 1);
    local_computed.locals[0] = VerificationType::Object(JavaString::from("A"));
    let mut local_expected = Frame::new(1, 1);
    local_expected.locals[0] = VerificationType::Integer;
    assert!(
        verifier
            .validate_frame_compatibility(&local_computed, &local_expected, 0)
            .is_err()
    );

    local_expected.locals[0] = VerificationType::Top;
    assert!(
        verifier
            .validate_frame_compatibility(&local_computed, &local_expected, 0)
            .is_ok()
    );

    let mut anchors = vec![None, None];
    verifier
        .handle_successor(1, 1, &Frame::new(0, 0), &mut anchors)
        .unwrap();
    assert!(anchors[1].is_some());
}

#[test]
fn test_fast_path_reference_instruction_dispatch_array_creation() {
    let ReferenceClassFile {
        class_file,
        class_index,
        array_class_index,
        ..
    } = create_reference_class_file();
    let method = static_method(vec![Instruction::Return], 8, 4);
    let config = VerifierConfig::default();
    let context = MockContext::PERMISSIVE;
    let verifier = fast_verifier(&class_file, &method, &context, &config);

    let mut frame = Frame::new(4, 8);
    assert!(
        verifier
            .handle_reference_instruction(0, &Instruction::New(class_index), &mut frame)
            .unwrap()
    );
    assert_eq!(frame.pop().unwrap(), VerificationType::Uninitialized(0));

    frame.push(VerificationType::Integer).unwrap();
    verifier
        .handle_reference_instruction(0, &Instruction::Newarray(ArrayType::Int), &mut frame)
        .unwrap();
    assert!(matches!(frame.pop().unwrap(), VerificationType::Array(_)));

    frame.push(VerificationType::Integer).unwrap();
    verifier
        .handle_reference_instruction(0, &Instruction::Anewarray(class_index), &mut frame)
        .unwrap();
    assert!(matches!(frame.pop().unwrap(), VerificationType::Array(_)));

    frame.push(VerificationType::Integer).unwrap();
    frame.push(VerificationType::Integer).unwrap();
    verifier
        .handle_reference_instruction(
            0,
            &Instruction::Multianewarray(array_class_index, 2),
            &mut frame,
        )
        .unwrap();
    assert!(matches!(frame.pop().unwrap(), VerificationType::Array(_)));
}

#[test]
fn test_fast_path_reference_instruction_dispatch_field_access() {
    let ReferenceClassFile {
        class_file,
        field_index,
        long_field_index,
        ..
    } = create_reference_class_file();
    let method = static_method(vec![Instruction::Return], 8, 4);
    let config = VerifierConfig::default();
    let context = MockContext::PERMISSIVE;
    let verifier = fast_verifier(&class_file, &method, &context, &config);

    let mut frame = Frame::new(4, 8);
    frame.push(VerificationType::Null).unwrap();
    verifier
        .handle_reference_instruction(0, &Instruction::Getfield(field_index), &mut frame)
        .unwrap();
    assert_eq!(frame.pop().unwrap(), VerificationType::Integer);

    frame.push(VerificationType::Null).unwrap();
    frame.push(VerificationType::Integer).unwrap();
    verifier
        .handle_reference_instruction(0, &Instruction::Putfield(field_index), &mut frame)
        .unwrap();

    verifier
        .handle_reference_instruction(0, &Instruction::Getstatic(long_field_index), &mut frame)
        .unwrap();
    assert_eq!(frame.pop_category2().unwrap(), VerificationType::Long);

    frame.push(VerificationType::Integer).unwrap();
    verifier
        .handle_reference_instruction(0, &Instruction::Putstatic(field_index), &mut frame)
        .unwrap();
}

#[test]
fn test_fast_path_reference_instruction_dispatch_invokes() {
    let ReferenceClassFile {
        class_file,
        init_index,
        virtual_index,
        static_index,
        interface_index,
        dynamic_index,
        ..
    } = create_reference_class_file();
    let method = static_method(vec![Instruction::Return], 8, 4);
    let config = VerifierConfig::default();
    let context = MockContext::PERMISSIVE;
    let verifier = fast_verifier(&class_file, &method, &context, &config);

    let mut frame = Frame::new(4, 8);
    frame.push(VerificationType::Null).unwrap();
    verifier
        .handle_reference_instruction(0, &Instruction::Invokevirtual(virtual_index), &mut frame)
        .unwrap();
    assert_eq!(frame.pop().unwrap(), VerificationType::Integer);

    verifier
        .handle_reference_instruction(0, &Instruction::Invokestatic(static_index), &mut frame)
        .unwrap();
    assert_eq!(frame.pop().unwrap(), VerificationType::Integer);

    frame.push(VerificationType::Null).unwrap();
    verifier
        .handle_reference_instruction(
            0,
            &Instruction::Invokeinterface(interface_index, 1),
            &mut frame,
        )
        .unwrap();
    assert_eq!(frame.pop().unwrap(), VerificationType::Integer);

    frame.push(VerificationType::Uninitialized(0)).unwrap();
    verifier
        .handle_reference_instruction(0, &Instruction::Invokespecial(init_index), &mut frame)
        .unwrap();

    verifier
        .handle_reference_instruction(0, &Instruction::Invokedynamic(dynamic_index), &mut frame)
        .unwrap();
    assert_eq!(frame.pop().unwrap(), VerificationType::Integer);
}

#[test]
fn test_fast_path_reference_instruction_dispatch_type_ops() {
    let ReferenceClassFile {
        class_file,
        class_index,
        ..
    } = create_reference_class_file();
    let method = static_method(vec![Instruction::Return], 8, 4);
    let config = VerifierConfig::default();
    let context = MockContext::PERMISSIVE;
    let verifier = fast_verifier(&class_file, &method, &context, &config);

    let mut frame = Frame::new(4, 8);
    frame.push(VerificationType::Null).unwrap();
    verifier
        .handle_reference_instruction(0, &Instruction::Checkcast(class_index), &mut frame)
        .unwrap();
    assert!(matches!(frame.pop().unwrap(), VerificationType::Object(_)));

    frame.push(VerificationType::Null).unwrap();
    verifier
        .handle_reference_instruction(0, &Instruction::Instanceof(class_index), &mut frame)
        .unwrap();
    assert_eq!(frame.pop().unwrap(), VerificationType::Integer);

    frame
        .push(VerificationType::Object(JavaString::from("[I")))
        .unwrap();
    verifier
        .handle_reference_instruction(0, &Instruction::Arraylength, &mut frame)
        .unwrap();
    assert_eq!(frame.pop().unwrap(), VerificationType::Integer);

    assert!(
        !verifier
            .handle_reference_instruction(0, &Instruction::Return, &mut frame)
            .unwrap()
    );
}

#[test]
fn test_fast_path_exception_handlers_and_stackmap_decode_errors() {
    let mut class_file = create_mock_class_file();
    let catch_index = class_file
        .constant_pool
        .add_class("java/lang/Exception")
        .unwrap();
    let code = vec![Instruction::Nop, Instruction::Return];
    let method = method_with(
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        4,
        code,
        1,
        1,
        vec![Attribute::StackMapTable {
            name_index: 5,
            frames: vec![StackFrame::FullFrame {
                frame_type: 255,
                offset_delta: 1,
                locals: vec![attributes::VerificationType::Integer],
                stack: vec![attributes::VerificationType::Object {
                    cpool_index: catch_index,
                }],
            }],
        }],
        vec![ExceptionTableEntry {
            range_pc: 0..1,
            handler_pc: 1,
            catch_type: catch_index,
        }],
    );
    let config = VerifierConfig::default();
    let context = MockContext::PERMISSIVE;
    let verifier = fast_verifier(&class_file, &method, &context, &config);
    let mut anchors = vec![None, None];
    let mut worklist = Vec::new();
    let mut frame = Frame::new(1, 1);
    frame.locals[0] = VerificationType::Integer;

    verifier
        .process_exception_handlers(0, &frame, &mut anchors, &mut worklist)
        .unwrap();
    assert!(anchors[1].is_some());
    assert_eq!(worklist, vec![1]);

    let invalid = method_with(
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        4,
        vec![Instruction::Return],
        1,
        0,
        vec![Attribute::StackMapTable {
            name_index: 5,
            frames: vec![StackFrame::SameFrame { frame_type: 2 }],
        }],
        Vec::new(),
    );
    assert!(TestFastPathVerifier::new(&class_file, &invalid, &context, &config).is_err());

    let missing_code = Method {
        access_flags: MethodAccessFlags::PUBLIC,
        name_index: 3,
        descriptor_index: 4,
        attributes: vec![],
    };
    assert!(TestFastPathVerifier::new(&class_file, &missing_code, &context, &config).is_err());
}

#[test]
fn test_fast_path_class_format_error_edges() {
    let mut class_file = create_mock_class_file();
    let invalid_descriptor = class_file.constant_pool.add_utf8("invalid").unwrap();
    let context = MockContext::PERMISSIVE;
    let config = VerifierConfig::default();

    let bad_code = static_method(vec![Instruction::Goto(i16::MAX)], 0, 0);
    assert!(TestFastPathVerifier::new(&class_file, &bad_code, &context, &config).is_err());
    assert!(CodeInfo::from_code(&[Instruction::Goto(i16::MAX)]).is_err());

    let bad_descriptor_for_new = method_with(
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        invalid_descriptor,
        vec![Instruction::Return],
        0,
        0,
        Vec::new(),
        Vec::new(),
    );
    assert!(
        TestFastPathVerifier::new(&class_file, &bad_descriptor_for_new, &context, &config).is_err()
    );

    let method = static_method(vec![Instruction::Return], 0, 0);
    let mut bad_class_file = class_file.clone();
    bad_class_file.this_class = 999;
    assert!(TestFastPathVerifier::extract_method_info(&bad_class_file, &method).is_err());

    let mut bad_name = method.clone();
    bad_name.name_index = 999;
    assert!(TestFastPathVerifier::extract_method_info(&class_file, &bad_name).is_err());

    let mut bad_descriptor_index = method;
    bad_descriptor_index.descriptor_index = 999;
    assert!(TestFastPathVerifier::extract_method_info(&class_file, &bad_descriptor_index).is_err());
    assert!(
        TestFastPathVerifier::create_initial_frame_static(
            &bad_descriptor_index,
            &class_file,
            &JavaStr::cow_from_str("TestClass"),
            &JavaStr::cow_from_str("testMethod"),
            0,
            0,
        )
        .is_err()
    );

    let bad_descriptor_text = method_with(
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        invalid_descriptor,
        vec![Instruction::Return],
        0,
        0,
        Vec::new(),
        Vec::new(),
    );
    assert!(
        TestFastPathVerifier::create_initial_frame_static(
            &bad_descriptor_text,
            &class_file,
            &JavaStr::cow_from_str("TestClass"),
            &JavaStr::cow_from_str("testMethod"),
            0,
            0,
        )
        .is_err()
    );

    let invalid_catch = method_with(
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        4,
        vec![Instruction::Nop],
        1,
        1,
        Vec::new(),
        vec![ExceptionTableEntry {
            range_pc: 0..1,
            handler_pc: 0,
            catch_type: 999,
        }],
    );
    let verifier = fast_verifier(&class_file, &invalid_catch, &context, &config);
    let mut anchors = vec![None];
    let mut worklist = Vec::new();
    assert!(
        verifier
            .process_exception_handlers(0, &Frame::new(1, 1), &mut anchors, &mut worklist)
            .is_err()
    );
}
