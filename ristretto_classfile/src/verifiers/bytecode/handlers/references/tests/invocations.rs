use super::super::{
    handle_anewarray, handle_arraylength, handle_checkcast, handle_getfield, handle_instanceof,
    handle_invoke, handle_invokedynamic, handle_invokespecial, handle_newarray, handle_putfield,
    handle_putstatic, parse_type_descriptor,
};
use crate::attributes::ArrayType;
use crate::verifiers::bytecode::frame::Frame;
use crate::verifiers::bytecode::handlers::test_utils::MockContext;
use crate::verifiers::bytecode::type_system::VerificationType;
use crate::{CONSTRUCTOR_NAME, JavaStr, JavaString};

#[test]
fn test_handle_invoke_static_no_args_void_return() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    let result = handle_invoke(
        &mut frame,
        &JavaStr::cow_from_str("Test"),
        &JavaStr::cow_from_str("test"),
        &JavaStr::cow_from_str("()V"),
        true,
        &ctx,
    )
    .unwrap();
    assert!(result.is_none());
    assert!(frame.is_stack_empty());
}

#[test]
fn test_handle_invoke_static_with_int_arg() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Integer).unwrap();

    let result = handle_invoke(
        &mut frame,
        &JavaStr::cow_from_str("Test"),
        &JavaStr::cow_from_str("test"),
        &JavaStr::cow_from_str("(I)V"),
        true,
        &ctx,
    )
    .unwrap();
    assert!(result.is_none());
    assert!(frame.is_stack_empty());
}

#[test]
fn test_handle_invoke_static_with_return_value() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    let result = handle_invoke(
        &mut frame,
        &JavaStr::cow_from_str("Test"),
        &JavaStr::cow_from_str("test"),
        &JavaStr::cow_from_str("()I"),
        true,
        &ctx,
    )
    .unwrap();
    assert!(result.is_some());
    assert_eq!(*frame.peek().unwrap(), VerificationType::Integer);
}

#[test]
fn test_handle_invoke_virtual_success() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::java_lang_object()).unwrap();

    let result = handle_invoke(
        &mut frame,
        &JavaStr::cow_from_str("java/lang/Object"),
        &JavaStr::cow_from_str("toString"),
        &JavaStr::cow_from_str("()Ljava/lang/String;"),
        false,
        &ctx,
    )
    .unwrap();
    assert!(result.is_some());
}

#[test]
fn test_handle_invoke_constructor_name_fails() {
    let ctx = MockContext::STRICT;
    let mut frame = Frame::new(5, 10);
    frame
        .push(VerificationType::Object(JavaString::from("other/Class")))
        .unwrap();

    let result = handle_invoke(
        &mut frame,
        &JavaStr::cow_from_str("java/lang/String"),
        &JavaStr::cow_from_str(CONSTRUCTOR_NAME),
        &JavaStr::cow_from_str("()V"),
        false,
        &ctx,
    );
    assert!(result.is_err());
}

#[test]
fn test_handle_invoke_wrong_arg_type_fails() {
    let ctx = MockContext::STRICT;
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Float).unwrap();

    let result = handle_invoke(
        &mut frame,
        &JavaStr::cow_from_str("Test"),
        &JavaStr::cow_from_str("test"),
        &JavaStr::cow_from_str("(I)V"),
        true,
        &ctx,
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("not assignable"));
}

#[test]
fn test_handle_invoke_wrong_objectref_type_fails() {
    let ctx = MockContext::STRICT;
    let mut frame = Frame::new(5, 10);
    frame
        .push(VerificationType::Object(JavaString::from("other/Class")))
        .unwrap();

    let result = handle_invoke(
        &mut frame,
        &JavaStr::cow_from_str("java/lang/String"),
        &JavaStr::cow_from_str("toString"),
        &JavaStr::cow_from_str("()Ljava/lang/String;"),
        false,
        &ctx,
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("not assignable"));
}

#[test]
fn test_handle_invoke_with_long_arg() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame.push_category2(VerificationType::Long).unwrap();

    let result = handle_invoke(
        &mut frame,
        &JavaStr::cow_from_str("Test"),
        &JavaStr::cow_from_str("test"),
        &JavaStr::cow_from_str("(J)V"),
        true,
        &ctx,
    )
    .unwrap();
    assert!(result.is_none());
    assert!(frame.is_stack_empty());
}

#[test]
fn test_handle_invoke_with_long_return() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    let result = handle_invoke(
        &mut frame,
        &JavaStr::cow_from_str("Test"),
        &JavaStr::cow_from_str("test"),
        &JavaStr::cow_from_str("()J"),
        true,
        &ctx,
    )
    .unwrap();
    assert!(result.is_some());
    assert_eq!(frame.stack_depth(), 2); // Long takes 2 slots
}

#[test]
fn test_handle_invokespecial_constructor_uninitialized() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Uninitialized(0)).unwrap();

    handle_invokespecial(
        &mut frame,
        &JavaStr::cow_from_str("java/lang/Object"),
        &JavaStr::cow_from_str(CONSTRUCTOR_NAME),
        &JavaStr::cow_from_str("()V"),
        &JavaStr::cow_from_str("java/lang/Object"),
        &ctx,
    )
    .unwrap();
    // After constructor, the object should be initialized
    assert!(frame.is_stack_empty());
}

#[test]
fn test_handle_invokespecial_constructor_uninitialized_this() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::UninitializedThis).unwrap();

    handle_invokespecial(
        &mut frame,
        &JavaStr::cow_from_str("java/lang/Object"),
        &JavaStr::cow_from_str(CONSTRUCTOR_NAME),
        &JavaStr::cow_from_str("()V"),
        &JavaStr::cow_from_str("java/lang/Object"),
        &ctx,
    )
    .unwrap();
    assert!(frame.is_stack_empty());
}

#[test]
fn test_handle_invokespecial_constructor_with_args() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Uninitialized(0)).unwrap();
    frame.push(VerificationType::Integer).unwrap();

    handle_invokespecial(
        &mut frame,
        &JavaStr::cow_from_str("Test"),
        &JavaStr::cow_from_str(CONSTRUCTOR_NAME),
        &JavaStr::cow_from_str("(I)V"),
        &JavaStr::cow_from_str("Test"),
        &ctx,
    )
    .unwrap();
    assert!(frame.is_stack_empty());
}

#[test]
fn test_handle_invokespecial_constructor_wrong_objectref_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::java_lang_object()).unwrap();

    let result = handle_invokespecial(
        &mut frame,
        &JavaStr::cow_from_str("java/lang/Object"),
        &JavaStr::cow_from_str(CONSTRUCTOR_NAME),
        &JavaStr::cow_from_str("()V"),
        &JavaStr::cow_from_str("java/lang/Object"),
        &ctx,
    );
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected uninitialized")
    );
}

#[test]
fn test_handle_invokespecial_non_constructor() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::java_lang_object()).unwrap();

    handle_invokespecial(
        &mut frame,
        &JavaStr::cow_from_str("java/lang/Object"),
        &JavaStr::cow_from_str("privateMethod"),
        &JavaStr::cow_from_str("()V"),
        &JavaStr::cow_from_str("java/lang/Object"),
        &ctx,
    )
    .unwrap();
    assert!(frame.is_stack_empty());
}

#[test]
fn test_handle_invokespecial_non_constructor_with_return() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::java_lang_object()).unwrap();

    handle_invokespecial(
        &mut frame,
        &JavaStr::cow_from_str("java/lang/Object"),
        &JavaStr::cow_from_str("privateMethod"),
        &JavaStr::cow_from_str("()I"),
        &JavaStr::cow_from_str("java/lang/Object"),
        &ctx,
    )
    .unwrap();
    assert_eq!(*frame.peek().unwrap(), VerificationType::Integer);
}

#[test]
fn test_handle_invokespecial_wrong_arg_type_fails() {
    let ctx = MockContext::STRICT;
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Uninitialized(0)).unwrap();
    frame.push(VerificationType::Float).unwrap();

    let result = handle_invokespecial(
        &mut frame,
        &JavaStr::cow_from_str("Test"),
        &JavaStr::cow_from_str(CONSTRUCTOR_NAME),
        &JavaStr::cow_from_str("(I)V"),
        &JavaStr::cow_from_str("Test"),
        &ctx,
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("not assignable"));
}

#[test]
fn test_handle_invokespecial_non_constructor_wrong_objectref_fails() {
    let ctx = MockContext::STRICT;
    let mut frame = Frame::new(5, 10);
    frame
        .push(VerificationType::Object(JavaString::from("other/Class")))
        .unwrap();

    let result = handle_invokespecial(
        &mut frame,
        &JavaStr::cow_from_str("java/lang/String"),
        &JavaStr::cow_from_str("privateMethod"),
        &JavaStr::cow_from_str("()V"),
        &JavaStr::cow_from_str("java/lang/String"),
        &ctx,
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("not assignable"));
}

#[test]
fn test_handle_invokedynamic_no_args_void_return() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    handle_invokedynamic(&mut frame, &JavaStr::cow_from_str("()V"), &ctx).unwrap();
    assert!(frame.is_stack_empty());
}

#[test]
fn test_handle_invokedynamic_with_args() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Integer).unwrap();
    frame.push(VerificationType::Integer).unwrap();

    handle_invokedynamic(&mut frame, &JavaStr::cow_from_str("(II)V"), &ctx).unwrap();
    assert!(frame.is_stack_empty());
}

#[test]
fn test_handle_invokedynamic_with_return() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Integer).unwrap();

    handle_invokedynamic(&mut frame, &JavaStr::cow_from_str("(I)I"), &ctx).unwrap();
    assert_eq!(*frame.peek().unwrap(), VerificationType::Integer);
}

#[test]
fn test_handle_invokedynamic_with_long_return() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    handle_invokedynamic(&mut frame, &JavaStr::cow_from_str("()J"), &ctx).unwrap();
    assert_eq!(frame.stack_depth(), 2); // Long takes 2 slots
}

#[test]
fn test_handle_invokedynamic_wrong_arg_type_fails() {
    let ctx = MockContext::STRICT;
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Float).unwrap();

    let result = handle_invokedynamic(&mut frame, &JavaStr::cow_from_str("(I)V"), &ctx);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("not assignable"));
}

#[test]
fn test_handle_invokedynamic_with_object_arg() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::java_lang_string()).unwrap();

    handle_invokedynamic(
        &mut frame,
        &JavaStr::cow_from_str("(Ljava/lang/String;)V"),
        &ctx,
    )
    .unwrap();
    assert!(frame.is_stack_empty());
}

#[test]
fn test_handle_newarray_boolean() {
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Integer).unwrap();

    handle_newarray(&mut frame, &ArrayType::Boolean).unwrap();
    assert!(matches!(frame.peek().unwrap(), VerificationType::Array(_)));
}

#[test]
fn test_handle_newarray_byte() {
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Integer).unwrap();

    handle_newarray(&mut frame, &ArrayType::Byte).unwrap();
    assert!(matches!(frame.peek().unwrap(), VerificationType::Array(_)));
}

#[test]
fn test_handle_newarray_char() {
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Integer).unwrap();

    handle_newarray(&mut frame, &ArrayType::Char).unwrap();
    assert!(matches!(frame.peek().unwrap(), VerificationType::Array(_)));
}

#[test]
fn test_handle_newarray_short() {
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Integer).unwrap();

    handle_newarray(&mut frame, &ArrayType::Short).unwrap();
    assert!(matches!(frame.peek().unwrap(), VerificationType::Array(_)));
}

#[test]
fn test_handle_newarray_float() {
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Integer).unwrap();

    handle_newarray(&mut frame, &ArrayType::Float).unwrap();
    assert_eq!(
        *frame.peek().unwrap(),
        VerificationType::Array(Box::new(VerificationType::Float))
    );
}

#[test]
fn test_handle_newarray_double() {
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Integer).unwrap();

    handle_newarray(&mut frame, &ArrayType::Double).unwrap();
    assert_eq!(
        *frame.peek().unwrap(),
        VerificationType::Array(Box::new(VerificationType::Double))
    );
}

#[test]
fn test_handle_anewarray_nested_array() {
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Integer).unwrap();

    handle_anewarray(&mut frame, &JavaStr::cow_from_str("[I")).unwrap();

    assert_eq!(
        *frame.peek().unwrap(),
        VerificationType::Array(Box::new(VerificationType::Array(Box::new(
            VerificationType::Integer,
        ))))
    );
}

#[test]
fn test_handle_arraylength_legacy_array_representation() {
    let mut frame = Frame::new(5, 10);
    // Legacy representation: Object with name starting with '['
    frame
        .push(VerificationType::Object(JavaString::from("[I")))
        .unwrap();

    handle_arraylength(&mut frame).unwrap();
    assert_eq!(*frame.peek().unwrap(), VerificationType::Integer);
}

#[test]
fn test_handle_arraylength_primitive_fails() {
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Integer).unwrap();

    let result = handle_arraylength(&mut frame);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("expected array"));
}

#[test]
fn test_category2_fields_invokes_and_array_checkcast() {
    let ctx = MockContext::PERMISSIVE;

    let mut getfield = Frame::new(5, 10);
    getfield.push(VerificationType::Null).unwrap();
    handle_getfield(
        &mut getfield,
        &JavaStr::cow_from_str("TestClass"),
        &JavaStr::cow_from_str("J"),
        &ctx,
    )
    .unwrap();
    assert_eq!(getfield.pop_category2().unwrap(), VerificationType::Long);

    let mut putfield = Frame::new(5, 10);
    putfield.push(VerificationType::Null).unwrap();
    putfield.push_category2(VerificationType::Long).unwrap();
    handle_putfield(
        &mut putfield,
        &JavaStr::cow_from_str("TestClass"),
        &JavaStr::cow_from_str("J"),
        &ctx,
    )
    .unwrap();
    assert!(putfield.is_stack_empty());

    let mut putstatic = Frame::new(5, 10);
    putstatic.push_category2(VerificationType::Long).unwrap();
    handle_putstatic(&mut putstatic, &JavaStr::cow_from_str("J"), &ctx).unwrap();
    assert!(putstatic.is_stack_empty());

    let mut special_argument = Frame::new(5, 10);
    special_argument
        .push(VerificationType::UninitializedThis)
        .unwrap();
    special_argument
        .push_category2(VerificationType::Long)
        .unwrap();
    handle_invokespecial(
        &mut special_argument,
        &JavaStr::cow_from_str("TestClass"),
        &JavaStr::cow_from_str(CONSTRUCTOR_NAME),
        &JavaStr::cow_from_str("(J)V"),
        &JavaStr::cow_from_str("TestClass"),
        &ctx,
    )
    .unwrap();
    assert!(special_argument.is_stack_empty());

    let mut special_return = Frame::new(5, 10);
    special_return.push(VerificationType::Null).unwrap();
    handle_invokespecial(
        &mut special_return,
        &JavaStr::cow_from_str("TestClass"),
        &JavaStr::cow_from_str("special"),
        &JavaStr::cow_from_str("()J"),
        &JavaStr::cow_from_str("TestClass"),
        &ctx,
    )
    .unwrap();
    assert_eq!(
        special_return.pop_category2().unwrap(),
        VerificationType::Long
    );

    let mut dynamic = Frame::new(5, 10);
    dynamic.push_category2(VerificationType::Long).unwrap();
    handle_invokedynamic(&mut dynamic, &JavaStr::cow_from_str("(J)J"), &ctx).unwrap();
    assert_eq!(dynamic.pop_category2().unwrap(), VerificationType::Long);

    let mut cast = Frame::new(5, 10);
    cast.push(VerificationType::Null).unwrap();
    handle_checkcast(&mut cast, &JavaStr::cow_from_str("[I")).unwrap();
    assert_eq!(
        *cast.peek().unwrap(),
        VerificationType::Array(Box::new(VerificationType::Integer))
    );
}

#[test]
fn test_reference_assignability_failures() {
    let ctx = MockContext::STRICT;

    let mut getfield = Frame::new(5, 10);
    getfield
        .push(VerificationType::Object(JavaString::from("OtherClass")))
        .unwrap();
    assert!(
        handle_getfield(
            &mut getfield,
            &JavaStr::cow_from_str("TestClass"),
            &JavaStr::cow_from_str("I"),
            &ctx
        )
        .is_err()
    );

    let mut putfield = Frame::new(5, 10);
    putfield
        .push(VerificationType::Object(JavaString::from("OtherClass")))
        .unwrap();
    putfield.push(VerificationType::Integer).unwrap();
    assert!(
        handle_putfield(
            &mut putfield,
            &JavaStr::cow_from_str("TestClass"),
            &JavaStr::cow_from_str("I"),
            &ctx
        )
        .is_err()
    );

    let mut invoke = Frame::new(5, 10);
    invoke
        .push(VerificationType::Object(JavaString::from("OtherClass")))
        .unwrap();
    assert!(
        handle_invoke(
            &mut invoke,
            &JavaStr::cow_from_str("TestClass"),
            &JavaStr::cow_from_str("method"),
            &JavaStr::cow_from_str("()V"),
            false,
            &ctx
        )
        .is_err()
    );
}

#[test]
fn test_parse_type_descriptor_invalid_fails() {
    let result = parse_type_descriptor(&JavaStr::cow_from_str("X"));
    assert!(result.is_err());
}

#[test]
fn test_parse_type_descriptor_byte() {
    assert_eq!(
        parse_type_descriptor(&JavaStr::cow_from_str("B")).unwrap(),
        VerificationType::Integer
    );
}

#[test]
fn test_parse_type_descriptor_char() {
    assert_eq!(
        parse_type_descriptor(&JavaStr::cow_from_str("C")).unwrap(),
        VerificationType::Integer
    );
}

#[test]
fn test_parse_type_descriptor_short() {
    assert_eq!(
        parse_type_descriptor(&JavaStr::cow_from_str("S")).unwrap(),
        VerificationType::Integer
    );
}

#[test]
fn test_parse_type_descriptor_boolean() {
    assert_eq!(
        parse_type_descriptor(&JavaStr::cow_from_str("Z")).unwrap(),
        VerificationType::Integer
    );
}

#[test]
fn test_invoke_array_clone_uses_array_receiver_type() {
    for descriptor in ["[I", "[Ljava/lang/String;", "[[I"] {
        let mut frame = Frame::new(0, 1);
        frame
            .push(parse_type_descriptor(&JavaStr::cow_from_str(descriptor)).unwrap())
            .unwrap();
        assert!(
            handle_invoke(
                &mut frame,
                &JavaStr::cow_from_str(descriptor),
                &JavaStr::cow_from_str("clone"),
                &JavaStr::cow_from_str("()Ljava/lang/Object;"),
                false,
                &MockContext::STRICT
            )
            .is_ok()
        );
        let mut frame = Frame::new(0, 1);
        frame
            .push(VerificationType::Object(JavaString::from(
                "java/lang/Object",
            )))
            .unwrap();
        assert!(
            handle_invoke(
                &mut frame,
                &JavaStr::cow_from_str(descriptor),
                &JavaStr::cow_from_str("clone"),
                &JavaStr::cow_from_str("()Ljava/lang/Object;"),
                false,
                &MockContext::STRICT
            )
            .is_err()
        );
    }
}

#[test]
fn test_instanceof_rejects_uninitialized_operands() {
    for value in [
        VerificationType::Uninitialized(7),
        VerificationType::UninitializedThis,
    ] {
        let mut frame = Frame::new(0, 1);
        frame.push(value).unwrap();
        assert!(handle_instanceof(&mut frame).is_err());
    }
}
