use super::super::{
    handle_anewarray, handle_arraylength, handle_checkcast, handle_getfield, handle_getstatic,
    handle_instanceof, handle_invoke, handle_invokedynamic, handle_invokespecial,
    handle_multianewarray, handle_new, handle_newarray, handle_putfield, handle_putstatic,
    parse_type_descriptor,
};
use crate::attributes::ArrayType;
use crate::verifiers::bytecode::frame::Frame;
use crate::verifiers::bytecode::handlers::test_utils::MockContext;
use crate::verifiers::bytecode::type_system::VerificationType;
use crate::{JavaStr, JavaString};

#[test]
fn test_handle_new_success() {
    let mut frame = Frame::new(5, 10);

    handle_new(&mut frame, 0, &JavaStr::cow_from_str("java/lang/Object")).unwrap();

    assert_eq!(*frame.peek().unwrap(), VerificationType::Uninitialized(0));
}

#[test]
fn new_rejects_a_live_stack_alias() {
    let mut frame = Frame::new(0, 2);
    frame.push(VerificationType::Uninitialized(42)).unwrap();
    assert!(handle_new(&mut frame, 42, &JavaStr::cow_from_str("java/lang/Object")).is_err());
    assert!(handle_new(&mut frame, 43, &JavaStr::cow_from_str("java/lang/Object")).is_ok());
}

#[test]
fn new_invalidates_only_locals_from_the_same_allocation() {
    let mut frame = Frame::new(3, 1);
    frame.locals = vec![
        VerificationType::Uninitialized(42),
        VerificationType::Uninitialized(43),
        VerificationType::Uninitialized(42),
    ];
    handle_new(&mut frame, 42, &JavaStr::cow_from_str("java/lang/Object")).unwrap();
    assert_eq!(
        frame.locals,
        vec![
            VerificationType::Top,
            VerificationType::Uninitialized(43),
            VerificationType::Top
        ]
    );
    assert_eq!(frame.stack, vec![VerificationType::Uninitialized(42)]);
}

#[test]
fn test_handle_new_with_offset() {
    let mut frame = Frame::new(5, 10);

    handle_new(&mut frame, 42, &JavaStr::cow_from_str("java/lang/String")).unwrap();

    assert_eq!(*frame.peek().unwrap(), VerificationType::Uninitialized(42));
}

#[test]
fn test_handle_newarray_int_success() {
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Integer).unwrap();

    handle_newarray(&mut frame, &ArrayType::Int).unwrap();

    assert_eq!(
        *frame.peek().unwrap(),
        VerificationType::Array(Box::new(VerificationType::Integer))
    );
}

#[test]
fn test_handle_newarray_long_success() {
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Integer).unwrap();

    handle_newarray(&mut frame, &ArrayType::Long).unwrap();

    assert_eq!(
        *frame.peek().unwrap(),
        VerificationType::Array(Box::new(VerificationType::Long))
    );
}

#[test]
fn test_handle_newarray_wrong_count_type_fails() {
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Float).unwrap();

    let result = handle_newarray(&mut frame, &ArrayType::Int);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected int count")
    );
}

#[test]
fn test_handle_anewarray_success() {
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Integer).unwrap();

    handle_anewarray(&mut frame, &JavaStr::cow_from_str("java/lang/String")).unwrap();

    assert_eq!(
        *frame.peek().unwrap(),
        VerificationType::Array(Box::new(VerificationType::Object(JavaString::from(
            "java/lang/String",
        ))))
    );
}

#[test]
fn test_handle_anewarray_wrong_count_type_fails() {
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Float).unwrap();

    let result = handle_anewarray(&mut frame, &JavaStr::cow_from_str("java/lang/String"));
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected int count")
    );
}

#[test]
fn test_handle_multianewarray_success() {
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Integer).unwrap();
    frame.push(VerificationType::Integer).unwrap();

    handle_multianewarray(&mut frame, &JavaStr::cow_from_str("[[I"), 2).unwrap();

    // Should have an array on the stack
    assert!(matches!(frame.peek().unwrap(), VerificationType::Array(_)));
}

#[test]
fn test_handle_multianewarray_wrong_count_type_fails() {
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Integer).unwrap();
    frame.push(VerificationType::Float).unwrap();

    let result = handle_multianewarray(&mut frame, &JavaStr::cow_from_str("[[I"), 2);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected int count")
    );
}

#[test]
fn test_handle_getstatic_int() {
    let mut frame = Frame::new(5, 10);

    handle_getstatic(&mut frame, &JavaStr::cow_from_str("I")).unwrap();
    assert_eq!(*frame.peek().unwrap(), VerificationType::Integer);
}

#[test]
fn test_handle_getstatic_long() {
    let mut frame = Frame::new(5, 10);

    handle_getstatic(&mut frame, &JavaStr::cow_from_str("J")).unwrap();
    assert_eq!(frame.stack_depth(), 2); // Long takes 2 slots
}

#[test]
fn test_handle_getstatic_object() {
    let mut frame = Frame::new(5, 10);

    handle_getstatic(&mut frame, &JavaStr::cow_from_str("Ljava/lang/String;")).unwrap();
    assert_eq!(
        *frame.peek().unwrap(),
        VerificationType::Object(JavaString::from("java/lang/String"))
    );
}

#[test]
fn test_handle_putstatic_int_success() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Integer).unwrap();

    handle_putstatic(&mut frame, &JavaStr::cow_from_str("I"), &ctx).unwrap();
    assert!(frame.is_stack_empty());
}

#[test]
fn test_handle_putstatic_wrong_type_fails() {
    let ctx = MockContext::STRICT;
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Float).unwrap();

    let result = handle_putstatic(&mut frame, &JavaStr::cow_from_str("I"), &ctx);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("not assignable"));
}

#[test]
fn test_handle_getfield_success() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::java_lang_object()).unwrap();

    handle_getfield(
        &mut frame,
        &JavaStr::cow_from_str("java/lang/Object"),
        &JavaStr::cow_from_str("I"),
        &ctx,
    )
    .unwrap();
    assert_eq!(*frame.peek().unwrap(), VerificationType::Integer);
}

#[test]
fn test_handle_getfield_null_success() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Null).unwrap();

    handle_getfield(
        &mut frame,
        &JavaStr::cow_from_str("java/lang/Object"),
        &JavaStr::cow_from_str("I"),
        &ctx,
    )
    .unwrap();
    assert_eq!(*frame.peek().unwrap(), VerificationType::Integer);
}

#[test]
fn test_handle_getfield_wrong_object_type_fails() {
    let ctx = MockContext::STRICT;
    let mut frame = Frame::new(5, 10);
    frame
        .push(VerificationType::Object(JavaString::from("some/Other")))
        .unwrap();

    let result = handle_getfield(
        &mut frame,
        &JavaStr::cow_from_str("java/lang/String"),
        &JavaStr::cow_from_str("I"),
        &ctx,
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("not assignable"));
}

#[test]
fn test_handle_putfield_success() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::java_lang_object()).unwrap();
    frame.push(VerificationType::Integer).unwrap();

    handle_putfield(
        &mut frame,
        &JavaStr::cow_from_str("java/lang/Object"),
        &JavaStr::cow_from_str("I"),
        &ctx,
    )
    .unwrap();
    assert!(frame.is_stack_empty());
}

#[test]
fn test_handle_putfield_wrong_value_type_fails() {
    let ctx = MockContext::STRICT;
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::java_lang_object()).unwrap();
    frame.push(VerificationType::Float).unwrap();

    let result = handle_putfield(
        &mut frame,
        &JavaStr::cow_from_str("java/lang/Object"),
        &JavaStr::cow_from_str("I"),
        &ctx,
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("not assignable"));
}

#[test]
fn test_handle_invoke_invalid_descriptor_errors() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(1, 1);
    assert!(
        handle_invoke(
            &mut frame,
            &JavaStr::cow_from_str("Test"),
            &JavaStr::cow_from_str("test"),
            &JavaStr::cow_from_str("invalid"),
            true,
            &ctx
        )
        .is_err()
    );

    let mut frame = Frame::new(1, 1);
    assert!(
        handle_invokespecial(
            &mut frame,
            &JavaStr::cow_from_str("Test"),
            &JavaStr::cow_from_str("test"),
            &JavaStr::cow_from_str("invalid"),
            &JavaStr::cow_from_str("Test"),
            &ctx
        )
        .is_err()
    );

    let mut frame = Frame::new(1, 1);
    assert!(handle_invokedynamic(&mut frame, &JavaStr::cow_from_str("invalid"), &ctx).is_err());
}

#[test]
fn test_handle_checkcast_success() {
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::java_lang_object()).unwrap();

    handle_checkcast(&mut frame, &JavaStr::cow_from_str("java/lang/String")).unwrap();

    assert_eq!(
        *frame.peek().unwrap(),
        VerificationType::Object(JavaString::from("java/lang/String"))
    );
}

#[test]
fn test_handle_checkcast_null_success() {
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Null).unwrap();

    handle_checkcast(&mut frame, &JavaStr::cow_from_str("java/lang/String")).unwrap();

    // After checkcast, the type is known to be the cast type
    assert_eq!(
        *frame.peek().unwrap(),
        VerificationType::Object(JavaString::from("java/lang/String"))
    );
}

#[test]
fn test_handle_checkcast_non_reference_fails() {
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Integer).unwrap();

    let result = handle_checkcast(&mut frame, &JavaStr::cow_from_str("java/lang/String"));
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected reference")
    );
}

#[test]
fn test_handle_instanceof_success() {
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::java_lang_object()).unwrap();

    handle_instanceof(&mut frame).unwrap();

    assert_eq!(*frame.peek().unwrap(), VerificationType::Integer);
}

#[test]
fn test_handle_instanceof_null_success() {
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Null).unwrap();

    handle_instanceof(&mut frame).unwrap();

    assert_eq!(*frame.peek().unwrap(), VerificationType::Integer);
}

#[test]
fn test_handle_instanceof_non_reference_fails() {
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Integer).unwrap();

    let result = handle_instanceof(&mut frame);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected reference")
    );
}

#[test]
fn test_handle_arraylength_success() {
    let mut frame = Frame::new(5, 10);
    frame
        .push(VerificationType::Array(Box::new(VerificationType::Integer)))
        .unwrap();

    handle_arraylength(&mut frame).unwrap();

    assert_eq!(*frame.peek().unwrap(), VerificationType::Integer);
}

#[test]
fn test_handle_arraylength_null_success() {
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Null).unwrap();

    handle_arraylength(&mut frame).unwrap();

    assert_eq!(*frame.peek().unwrap(), VerificationType::Integer);
}

#[test]
fn test_handle_arraylength_non_array_fails() {
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::java_lang_object()).unwrap();

    let result = handle_arraylength(&mut frame);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("expected array"));
}

#[test]
fn test_parse_type_descriptor_int() {
    assert_eq!(
        parse_type_descriptor(&JavaStr::cow_from_str("I")).unwrap(),
        VerificationType::Integer
    );
}

#[test]
fn test_parse_type_descriptor_long() {
    assert_eq!(
        parse_type_descriptor(&JavaStr::cow_from_str("J")).unwrap(),
        VerificationType::Long
    );
}

#[test]
fn test_parse_type_descriptor_float() {
    assert_eq!(
        parse_type_descriptor(&JavaStr::cow_from_str("F")).unwrap(),
        VerificationType::Float
    );
}

#[test]
fn test_parse_type_descriptor_double() {
    assert_eq!(
        parse_type_descriptor(&JavaStr::cow_from_str("D")).unwrap(),
        VerificationType::Double
    );
}

#[test]
fn test_parse_type_descriptor_object() {
    assert_eq!(
        parse_type_descriptor(&JavaStr::cow_from_str("Ljava/lang/String;")).unwrap(),
        VerificationType::Object(JavaString::from("java/lang/String"))
    );
}

#[test]
fn test_parse_type_descriptor_array() {
    assert_eq!(
        parse_type_descriptor(&JavaStr::cow_from_str("[I")).unwrap(),
        VerificationType::Array(Box::new(VerificationType::Integer))
    );
}

#[test]
fn test_parse_type_descriptor_nested_array() {
    assert_eq!(
        parse_type_descriptor(&JavaStr::cow_from_str("[[I")).unwrap(),
        VerificationType::Array(Box::new(VerificationType::Array(Box::new(
            VerificationType::Integer
        ))))
    );
}
