use super::super::FastPathResult;
use super::{
    ReferenceClassFile, TestFastPathVerifier, create_mock_class_file, create_reference_class_file,
    fast_verifier, method_with, static_method,
};
use crate::attributes::{
    self, Attribute, ExceptionTableEntry, Instruction, StackFrame, TableSwitch,
};
use crate::method::Method;
use crate::method_access_flags::MethodAccessFlags;
use crate::verifiers::bytecode::config::VerifierConfig;
use crate::verifiers::bytecode::control_flow::CodeInfo;
use crate::verifiers::bytecode::frame::Frame;
use crate::verifiers::bytecode::handlers::test_utils::MockContext;
use crate::verifiers::bytecode::type_system::VerificationType;
use crate::{JAVA_6, JavaStr};

#[test]
fn test_fast_path_code_attribute_and_control_flow_edges() {
    let class_file = create_mock_class_file();

    let non_code_method = Method {
        access_flags: MethodAccessFlags::PUBLIC,
        name_index: 3,
        descriptor_index: 4,
        attributes: vec![Attribute::Deprecated { name_index: 5 }],
    };
    assert!(TestFastPathVerifier::extract_code_attribute(&non_code_method).is_err());

    let initial_frame = Frame::new(0, 0);
    assert!(
        TestFastPathVerifier::decode_stack_map_table(
            &[Attribute::Deprecated { name_index: 5 }],
            &initial_frame,
            &class_file,
            0,
        )
        .unwrap()
        .is_empty()
    );

    let code_info = CodeInfo::new(vec![0], 1);
    let (targets, handlers) = TestFastPathVerifier::collect_control_flow_targets(
        &[Instruction::Goto(99)],
        &[],
        &code_info,
    );
    assert!(targets.is_empty());
    assert!(handlers.is_empty());
}

#[test]
fn test_fast_path_initial_frame_edge_cases() {
    let mut class_file = create_mock_class_file();
    let context = MockContext::PERMISSIVE;
    let strict = VerifierConfig::default();

    let instance_method = method_with(
        MethodAccessFlags::PUBLIC,
        4,
        vec![Instruction::Return],
        0,
        1,
        Vec::new(),
        Vec::new(),
    );
    let frame = TestFastPathVerifier::create_initial_frame_static(
        &instance_method,
        &class_file,
        &JavaStr::cow_from_str("TestClass"),
        &JavaStr::cow_from_str("testMethod"),
        1,
        0,
    )
    .unwrap();
    assert_eq!(frame.locals[0], VerificationType::object("TestClass"));

    let wide_descriptor = class_file.constant_pool.add_utf8("(JD)V").unwrap();
    let wide_method = method_with(
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        wide_descriptor,
        vec![Instruction::Return],
        0,
        3,
        Vec::new(),
        Vec::new(),
    );
    assert!(
        TestFastPathVerifier::create_initial_frame_static(
            &wide_method,
            &class_file,
            &JavaStr::cow_from_str("TestClass"),
            &JavaStr::cow_from_str("testMethod"),
            3,
            0,
        )
        .is_err()
    );

    let int_descriptor = class_file.constant_pool.add_utf8("(I)V").unwrap();
    let too_few_locals = method_with(
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        int_descriptor,
        vec![Instruction::Return],
        0,
        0,
        Vec::new(),
        Vec::new(),
    );
    assert!(TestFastPathVerifier::new(&class_file, &too_few_locals, &context, &strict).is_err());
}

#[test]
fn test_fast_path_verify_termination_and_stackmap_targets() {
    let class_file = create_mock_class_file();
    let context = MockContext::PERMISSIVE;
    let strict = VerifierConfig::default();

    let fall_off_method = static_method(vec![Instruction::Nop], 0, 0);
    let mut fall_off_verifier = fast_verifier(&class_file, &fall_off_method, &context, &strict);
    assert!(matches!(
        fall_off_verifier.verify(),
        FastPathResult::Failed(_)
    ));

    let anchor_success = method_with(
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        4,
        vec![Instruction::Nop, Instruction::Return],
        0,
        0,
        vec![Attribute::StackMapTable {
            name_index: 5,
            frames: vec![StackFrame::SameFrame { frame_type: 1 }],
        }],
        Vec::new(),
    );
    let mut anchor_success_verifier =
        fast_verifier(&class_file, &anchor_success, &context, &strict);
    assert!(matches!(
        anchor_success_verifier.verify(),
        FastPathResult::Success
    ));

    let loop_target_method = method_with(
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        4,
        vec![Instruction::Goto(0)],
        0,
        0,
        vec![Attribute::StackMapTable {
            name_index: 5,
            frames: vec![StackFrame::SameFrame { frame_type: 0 }],
        }],
        Vec::new(),
    );
    let mut loop_target_verifier =
        fast_verifier(&class_file, &loop_target_method, &context, &strict);
    assert!(matches!(
        loop_target_verifier.verify(),
        FastPathResult::Success
    ));

    let relative_return = 19;
    let duplicate_target_method = static_method(
        vec![
            Instruction::Iconst_0,
            Instruction::Tableswitch(Box::new(TableSwitch {
                default: relative_return,
                low: 0,
                high: 0,
                offsets: vec![relative_return],
            })),
            Instruction::Return,
        ],
        1,
        0,
    );
    let mut duplicate_target_verifier =
        fast_verifier(&class_file, &duplicate_target_method, &context, &strict);
    assert!(matches!(
        duplicate_target_verifier.verify(),
        FastPathResult::Failed(_)
    ));
}

#[test]
fn test_fast_path_verify_failure_and_trace_edges() {
    let class_file = create_mock_class_file();
    let context = MockContext::PERMISSIVE;
    let strict = VerifierConfig::default();

    let invalid_handler_method = method_with(
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        4,
        vec![Instruction::Nop, Instruction::Return],
        0,
        0,
        Vec::new(),
        vec![ExceptionTableEntry {
            range_pc: 1..1,
            handler_pc: 0,
            catch_type: 0,
        }],
    );
    let mut invalid_handler_verifier =
        fast_verifier(&class_file, &invalid_handler_method, &context, &strict);
    assert!(matches!(
        invalid_handler_verifier.verify(),
        FastPathResult::Failed(_)
    ));

    let trace_config = VerifierConfig::default().with_trace(true);
    let trace_method = static_method(vec![Instruction::Nop, Instruction::Return], 0, 0);
    let mut trace_verifier = fast_verifier(&class_file, &trace_method, &context, &trace_config);
    assert!(matches!(trace_verifier.verify(), FastPathResult::Success));

    let permissive = VerifierConfig::permissive();
    let fallback_mismatch = method_with(
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        4,
        vec![Instruction::Iconst_0, Instruction::Return],
        1,
        0,
        vec![Attribute::StackMapTable {
            name_index: 5,
            frames: vec![StackFrame::SameFrame { frame_type: 1 }],
        }],
        Vec::new(),
    );
    let mut fallback_verifier =
        fast_verifier(&class_file, &fallback_mismatch, &context, &permissive);
    assert!(matches!(
        fallback_verifier.verify(),
        FastPathResult::Failed(_)
    ));

    let unsupported_method = static_method(vec![Instruction::Impdep1], 0, 0);
    let mut unsupported_verifier =
        fast_verifier(&class_file, &unsupported_method, &context, &strict);
    assert!(matches!(
        unsupported_verifier.verify(),
        FastPathResult::Failed(_)
    ));
}

#[test]
fn test_fast_path_execute_instruction_edges() {
    let class_file = create_mock_class_file();
    let context = MockContext::PERMISSIVE;
    let strict = VerifierConfig::default();
    let trace_method = static_method(vec![Instruction::Nop, Instruction::Return], 0, 0);

    let verifier = fast_verifier(&class_file, &trace_method, &context, &strict);
    let mut load = Frame::new(1, 1);
    load.locals[0] = VerificationType::Integer;
    assert!(
        verifier
            .dispatch_standard_instruction(&Instruction::Iload_0, &mut load)
            .unwrap()
    );
    assert!(
        verifier
            .execute_instruction(0, 0, &Instruction::Ret(0), Frame::new(1, 1))
            .is_err()
    );
    assert!(
        verifier
            .execute_instruction(0, 0, &Instruction::Return, Frame::new(0, 0))
            .is_ok()
    );
    let mut conversion = Frame::new(0, 2);
    conversion.push(VerificationType::Integer).unwrap();
    assert!(
        verifier
            .execute_instruction(0, 0, &Instruction::I2l, conversion)
            .is_ok()
    );
    let mut comparison = Frame::new(0, 4);
    comparison.push_category2(VerificationType::Long).unwrap();
    comparison.push_category2(VerificationType::Long).unwrap();
    assert!(
        verifier
            .execute_instruction(0, 0, &Instruction::Lcmp, comparison)
            .is_ok()
    );

    let throw_method = static_method(vec![Instruction::Athrow], 1, 0);
    let throw_verifier = fast_verifier(&class_file, &throw_method, &context, &strict);
    let mut throw_frame = Frame::new(0, 1);
    throw_frame
        .push(VerificationType::java_lang_throwable())
        .unwrap();
    assert!(
        throw_verifier
            .execute_instruction(0, 0, &Instruction::Athrow, throw_frame)
            .is_ok()
    );

    let ReferenceClassFile {
        class_file: reference_class_file,
        class_index,
        ..
    } = create_reference_class_file();
    let reference_method = static_method(
        vec![Instruction::New(class_index), Instruction::Return],
        1,
        0,
    );
    let reference_verifier =
        fast_verifier(&reference_class_file, &reference_method, &context, &strict);
    assert!(
        reference_verifier
            .execute_instruction(0, 0, &Instruction::New(class_index), Frame::new(0, 1))
            .is_ok()
    );
}

#[test]
fn test_fast_path_successor_and_frame_compatibility_edges() {
    let mut class_file = create_mock_class_file();
    class_file.version = JAVA_6;
    let context = MockContext::PERMISSIVE;
    let strict = VerifierConfig::default();
    let permissive = VerifierConfig::permissive();
    let trace_method = static_method(vec![Instruction::Nop, Instruction::Return], 0, 0);

    let mut strict_merge = fast_verifier(&class_file, &trace_method, &context, &strict);
    strict_merge.jump_targets.insert(1);
    let mut anchors = vec![None, None];
    assert!(
        strict_merge
            .handle_successor(1, 1, &Frame::new(0, 0), &mut anchors)
            .is_err()
    );

    let mut merge_verifier = fast_verifier(&class_file, &trace_method, &context, &permissive);
    merge_verifier.jump_targets.insert(1);
    let mut existing = Frame::new(1, 0);
    existing.locals[0] = VerificationType::object("A");
    let mut next = Frame::new(1, 0);
    next.locals[0] = VerificationType::object("B");
    let mut anchors = vec![None, Some(existing)];
    merge_verifier
        .handle_successor(1, 1, &next, &mut anchors)
        .unwrap();
    let mut anchors = vec![None, None];
    merge_verifier
        .handle_successor(1, 1, &next, &mut anchors)
        .unwrap();
    assert!(anchors[1].is_some());

    let mut compatible = Frame::new(1, 1);
    compatible.locals[0] = VerificationType::Integer;
    compatible.stack.push(VerificationType::Integer);
    let mut expected_compatible = Frame::new(1, 1);
    expected_compatible.locals[0] = VerificationType::Integer;
    expected_compatible.stack.push(VerificationType::Integer);
    merge_verifier
        .validate_frame_compatibility(&compatible, &expected_compatible, 1)
        .unwrap();

    let mut computed = Frame::new(1, 1);
    computed.stack.push(VerificationType::Integer);
    let mut expected = Frame::new(1, 1);
    expected.stack.push(VerificationType::Float);
    assert!(
        merge_verifier
            .validate_frame_compatibility(&computed, &expected, 1)
            .is_err()
    );

    let mut computed = Frame::new(1, 0);
    computed.locals[0] = VerificationType::Integer;
    let mut expected = Frame::new(1, 0);
    expected.locals[0] = VerificationType::Float;
    assert!(
        merge_verifier
            .validate_frame_compatibility(&computed, &expected, 1)
            .is_err()
    );
}

#[test]
fn test_fast_path_stackmap_anchor_and_invalid_handler_edges() {
    let class_file = create_mock_class_file();
    let context = MockContext::PERMISSIVE;
    let strict = VerifierConfig::default();

    let no_decoded_anchor_method = static_method(vec![Instruction::Nop, Instruction::Return], 0, 0);
    let mut no_decoded_anchor_verifier =
        fast_verifier(&class_file, &no_decoded_anchor_method, &context, &strict);
    no_decoded_anchor_verifier.jump_targets.insert(1);
    let initial_frame = no_decoded_anchor_verifier.initial_frame.clone();
    assert!(
        no_decoded_anchor_verifier
            .verify_with_stackmaps(&initial_frame)
            .is_err()
    );

    let invalid_pc_method = method_with(
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        4,
        vec![Instruction::Nop],
        1,
        1,
        Vec::new(),
        vec![ExceptionTableEntry {
            range_pc: 0..1,
            handler_pc: 99,
            catch_type: 0,
        }],
    );
    let invalid_pc_verifier = fast_verifier(&class_file, &invalid_pc_method, &context, &strict);
    let mut anchors = vec![None];
    assert!(
        invalid_pc_verifier
            .process_exception_handlers(0, &Frame::new(1, 1), &mut anchors, &mut Vec::new())
            .is_err()
    );
    let mut invalid_pc_verify = fast_verifier(&class_file, &invalid_pc_method, &context, &strict);
    assert!(matches!(
        invalid_pc_verify.verify(),
        FastPathResult::Failed(_)
    ));
}

#[test]
fn test_fast_path_exception_handler_validates_invokespecial() {
    let mut class_file = create_mock_class_file();
    let ordinary_method = class_file
        .constant_pool
        .add_method_ref(class_file.this_class, "ordinary", "()V")
        .unwrap();
    let throwable = class_file
        .constant_pool
        .add_class("java/lang/Throwable")
        .unwrap();
    let context = MockContext::PERMISSIVE;
    let config = VerifierConfig::default();
    for (index, valid) in [(0, false), (ordinary_method, true)] {
        let method = method_with(
            MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            4,
            vec![Instruction::Invokespecial(index), Instruction::Return],
            1,
            1,
            vec![Attribute::StackMapTable {
                name_index: 5,
                frames: vec![StackFrame::FullFrame {
                    frame_type: 255,
                    offset_delta: 3,
                    locals: vec![attributes::VerificationType::Integer],
                    stack: vec![attributes::VerificationType::Object {
                        cpool_index: throwable,
                    }],
                }],
            }],
            vec![ExceptionTableEntry {
                range_pc: 0..3,
                handler_pc: 3,
                catch_type: 0,
            }],
        );
        let verifier = fast_verifier(&class_file, &method, &context, &config);
        let mut current = Frame::new(1, 1);
        current.locals = vec![VerificationType::Integer];
        let mut anchors = vec![None, None];
        let mut worklist = Vec::new();
        let result = verifier.process_exception_handlers(0, &current, &mut anchors, &mut worklist);
        if valid {
            result.unwrap();
            assert_eq!(anchors[1].as_ref().unwrap().locals, current.locals);
            assert_eq!(worklist, vec![1]);
        } else {
            assert!(result.is_err());
            assert!(anchors.iter().all(Option::is_none));
            assert_eq!(worklist, [] as [usize; 0]);
        }
    }
}

#[test]
fn test_fast_path_exception_handler_catch_all_edges() {
    let mut class_file = create_mock_class_file();
    let throwable = class_file
        .constant_pool
        .add_class("java/lang/Throwable")
        .unwrap();
    let context = MockContext::PERMISSIVE;
    let strict = VerifierConfig::default();

    let catch_all_method = method_with(
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        4,
        vec![Instruction::Nop],
        1,
        1,
        vec![Attribute::StackMapTable {
            name_index: 5,
            frames: vec![StackFrame::FullFrame {
                frame_type: 255,
                offset_delta: 0,
                locals: vec![],
                stack: vec![attributes::VerificationType::Object {
                    cpool_index: throwable,
                }],
            }],
        }],
        vec![ExceptionTableEntry {
            range_pc: 0..1,
            handler_pc: 0,
            catch_type: 0,
        }],
    );
    let catch_all_verifier = fast_verifier(&class_file, &catch_all_method, &context, &strict);
    let mut anchors = vec![None];
    let mut worklist = Vec::new();
    catch_all_verifier
        .process_exception_handlers(0, &Frame::new(1, 1), &mut anchors, &mut worklist)
        .unwrap();
    assert!(anchors[0].is_some());
    assert_eq!(worklist, vec![0]);

    let no_match_method = method_with(
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        4,
        vec![Instruction::Nop, Instruction::Return],
        1,
        1,
        Vec::new(),
        vec![ExceptionTableEntry {
            range_pc: 1..2,
            handler_pc: 0,
            catch_type: 0,
        }],
    );
    let no_match_verifier = fast_verifier(&class_file, &no_match_method, &context, &strict);
    let mut anchors = vec![None, None];
    let mut worklist = Vec::new();
    no_match_verifier
        .process_exception_handlers(0, &Frame::new(1, 1), &mut anchors, &mut worklist)
        .unwrap();
    assert_eq!(worklist, [] as [usize; 0]);
}

#[test]
fn test_fast_path_exception_handler_stackmap_edges() {
    let class_file = create_mock_class_file();
    let context = MockContext::PERMISSIVE;
    let strict = VerifierConfig::default();

    let bad_handler_stack = method_with(
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        4,
        vec![Instruction::Nop],
        1,
        1,
        vec![Attribute::StackMapTable {
            name_index: 5,
            frames: vec![StackFrame::SameFrame { frame_type: 0 }],
        }],
        vec![ExceptionTableEntry {
            range_pc: 0..1,
            handler_pc: 0,
            catch_type: 0,
        }],
    );
    let bad_handler_verifier = fast_verifier(&class_file, &bad_handler_stack, &context, &strict);
    let mut bad_handler_anchors = [None];
    assert!(
        bad_handler_verifier
            .process_exception_handlers(
                0,
                &Frame::new(1, 1),
                &mut bad_handler_anchors,
                &mut Vec::new()
            )
            .is_err()
    );

    let good_handler_stack = method_with(
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        4,
        vec![Instruction::Nop],
        1,
        1,
        vec![Attribute::StackMapTable {
            name_index: 5,
            frames: vec![StackFrame::FullFrame {
                frame_type: 255,
                offset_delta: 0,
                locals: Vec::new(),
                stack: vec![attributes::VerificationType::Object {
                    cpool_index: class_file.this_class,
                }],
            }],
        }],
        vec![ExceptionTableEntry {
            range_pc: 0..1,
            handler_pc: 0,
            catch_type: 0,
        }],
    );
    let good_handler_verifier = fast_verifier(&class_file, &good_handler_stack, &context, &strict);
    let mut anchors = vec![None];
    let mut worklist = Vec::new();
    good_handler_verifier
        .process_exception_handlers(0, &Frame::new(1, 1), &mut anchors, &mut worklist)
        .unwrap();
    assert!(anchors[0].is_some());
    assert_eq!(worklist, vec![0]);
}

#[test]
fn test_handler_frame_cannot_supply_normal_fallthrough_stack() {
    let class = create_mock_class_file();
    let method = method_with(
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        4,
        vec![Instruction::Nop, Instruction::Astore_0, Instruction::Return],
        1,
        1,
        vec![Attribute::StackMapTable {
            name_index: 5,
            frames: vec![StackFrame::SameFrame { frame_type: 0 }],
        }],
        vec![ExceptionTableEntry {
            range_pc: 0..1,
            handler_pc: 1,
            catch_type: 0,
        }],
    );
    let context = MockContext::PERMISSIVE;
    let strict = VerifierConfig::default();
    assert!(matches!(
        fast_verifier(&class, &method, &context, &strict).verify(),
        FastPathResult::Failed(_)
    ));
    let permissive = VerifierConfig::permissive();
    assert!(matches!(
        fast_verifier(&class, &method, &context, &permissive).verify(),
        FastPathResult::Failed(_)
    ));
}

#[test]
fn test_missing_post_transfer_frame_rejects_permissive_modern_verification() {
    let class = create_mock_class_file();
    let method = method_with(
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        4,
        vec![Instruction::Return, Instruction::Nop, Instruction::Return],
        0,
        0,
        vec![Attribute::StackMapTable {
            name_index: 5,
            frames: vec![StackFrame::SameFrame { frame_type: 0 }],
        }],
        vec![],
    );
    let context = MockContext::PERMISSIVE;
    let strict = VerifierConfig::default();
    assert!(matches!(
        fast_verifier(&class, &method, &context, &strict).verify(),
        FastPathResult::Failed(_)
    ));
    let permissive = VerifierConfig::permissive();
    assert!(matches!(
        fast_verifier(&class, &method, &context, &permissive).verify(),
        FastPathResult::Failed(_)
    ));
}

#[test]
#[expect(clippy::too_many_lines)]
fn test_java6_stackmap_errors_fallback_unhandled_op_and_handler_edges() {
    let mut class6 = create_mock_class_file();
    class6.version = JAVA_6;
    let string_cls = class6.constant_pool.add_class("java/lang/String").unwrap();
    let permissive = VerifierConfig::permissive();
    let strict_cfg = VerifierConfig::default();

    // 1. Java 6 validate_format rejects malformed Object cpool index inside StackMapTable
    let bad_obj_method = method_with(
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        4,
        vec![Instruction::Nop, Instruction::Return],
        1,
        1,
        vec![Attribute::StackMapTable {
            name_index: 5,
            frames: vec![StackFrame::SameLocals1StackItemFrame {
                frame_type: 64,
                stack: [attributes::VerificationType::Object { cpool_index: 999 }],
            }],
        }],
        vec![],
    );
    assert!(
        TestFastPathVerifier::new(
            &class6,
            &bad_obj_method,
            &MockContext::PERMISSIVE,
            &strict_cfg
        )
        .is_err()
    );

    // 2. Java 6 stale stack map offset -> FastPathVerifier::new retains stack_map_error, verify() returns Failed
    let stale_smt_method = method_with(
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        4,
        vec![Instruction::Nop, Instruction::Return],
        1,
        1,
        vec![Attribute::StackMapTable {
            name_index: 5,
            frames: vec![StackFrame::SameFrame { frame_type: 50 }],
        }],
        vec![],
    );
    let mut stale_v = fast_verifier(
        &class6,
        &stale_smt_method,
        &MockContext::PERMISSIVE,
        &permissive,
    );
    assert!(matches!(stale_v.verify(), FastPathResult::Failed(_)));

    // 3. Java 6 permissive: missing frame after control transfer -> NeedsFallback
    let post_transfer = method_with(
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        4,
        vec![Instruction::Return, Instruction::Nop, Instruction::Return],
        0,
        0,
        vec![Attribute::StackMapTable {
            name_index: 5,
            frames: vec![StackFrame::SameFrame { frame_type: 0 }],
        }],
        vec![],
    );
    assert!(matches!(
        fast_verifier(
            &class6,
            &post_transfer,
            &MockContext::PERMISSIVE,
            &permissive
        )
        .verify(),
        FastPathResult::NeedsFallback(_)
    ));

    // 4. execute_instruction with unhandled instruction (Wide) -> Err
    let simple = static_method(vec![Instruction::Return], 1, 1);
    let simple_v = fast_verifier(&class6, &simple, &MockContext::PERMISSIVE, &strict_cfg);
    assert!(
        simple_v
            .execute_instruction(0, 0, &Instruction::Wide, Frame::new(1, 1))
            .is_err()
    );

    // 5. process_exception_handlers: non-Throwable catch_type (STRICT context) & missing StackMapTable frame
    let non_throwable_handler = method_with(
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        4,
        vec![Instruction::Nop, Instruction::Return],
        1,
        1,
        vec![Attribute::StackMapTable {
            name_index: 5,
            frames: vec![StackFrame::FullFrame {
                frame_type: 255,
                offset_delta: 1,
                locals: vec![],
                stack: vec![attributes::VerificationType::Object {
                    cpool_index: string_cls,
                }],
            }],
        }],
        vec![ExceptionTableEntry {
            range_pc: 0..1,
            handler_pc: 1,
            catch_type: string_cls,
        }],
    );
    let strict_v = fast_verifier(
        &class6,
        &non_throwable_handler,
        &MockContext::STRICT,
        &strict_cfg,
    );
    assert!(
        strict_v
            .process_exception_handlers(0, &Frame::new(1, 1), &mut [None, None], &mut Vec::new())
            .is_err()
    );

    let missing_handler_frame = method_with(
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        4,
        vec![Instruction::Nop, Instruction::Return],
        1,
        1,
        vec![],
        vec![ExceptionTableEntry {
            range_pc: 0..1,
            handler_pc: 1,
            catch_type: 0,
        }],
    );
    let missing_v = fast_verifier(
        &class6,
        &missing_handler_frame,
        &MockContext::PERMISSIVE,
        &strict_cfg,
    );
    assert!(
        missing_v
            .process_exception_handlers(0, &Frame::new(1, 1), &mut [None, None], &mut Vec::new())
            .is_err()
    );

    // 6. Frame at offset 0 incompatible with initial frame (stackmap_walk.rs lines 48-49)
    let bad_entry_frame = method_with(
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        4,
        vec![Instruction::Return],
        1,
        1,
        vec![Attribute::StackMapTable {
            name_index: 5,
            frames: vec![StackFrame::FullFrame {
                frame_type: 255,
                offset_delta: 0,
                locals: vec![],
                stack: vec![attributes::VerificationType::Integer],
            }],
        }],
        vec![],
    );
    assert!(matches!(
        fast_verifier(
            &class6,
            &bad_entry_frame,
            &MockContext::PERMISSIVE,
            &strict_cfg
        )
        .verify(),
        FastPathResult::Failed(_)
    ));

    // 7. Java 6 permissive merge without StackMapTable triggers reset_visited on widened frame
    // 0: iconst_0; 1: istore_0; 2: iconst_0; 3: ifeq +5 (->8); 6: fconst_0; 7: fstore_0; 8: return
    let merge_no_smt = method_with(
        MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        4,
        vec![
            Instruction::Iconst_0, // 0
            Instruction::Istore_0, // 1
            Instruction::Iconst_0, // 2
            Instruction::Ifeq(5),  // 3..6 -> 8
            Instruction::Fconst_0, // 6
            Instruction::Fstore_0, // 7
            Instruction::Return,   // 8
        ],
        2,
        2,
        vec![Attribute::StackMapTable {
            name_index: 5,
            frames: vec![StackFrame::SameFrame { frame_type: 0 }],
        }],
        vec![],
    );
    let mut merge_v = fast_verifier(
        &class6,
        &merge_no_smt,
        &MockContext::PERMISSIVE,
        &permissive,
    );
    assert!(matches!(merge_v.verify(), FastPathResult::Success));
}
