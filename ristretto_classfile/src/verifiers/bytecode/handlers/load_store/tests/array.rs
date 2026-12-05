use super::super::array::parse_array_component;
use super::super::{
    handle_aaload, handle_aastore, handle_baload, handle_bastore, handle_caload, handle_castore,
    handle_daload, handle_dastore, handle_faload, handle_fastore, handle_iaload, handle_iastore,
    handle_laload, handle_lastore, handle_saload, handle_sastore,
};
use crate::verifiers::bytecode::frame::Frame;
use crate::verifiers::bytecode::handlers::test_utils::MockContext;
use crate::verifiers::bytecode::type_system::VerificationType;
use crate::{JavaStr, JavaString};

#[test]
fn test_iaload_success() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Integer)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();

    handle_iaload(&mut frame, &ctx).unwrap();
    assert_eq!(*frame.peek().unwrap(), VerificationType::Integer);
}

#[test]
fn test_iaload_wrong_index_type_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Integer)))
        .unwrap();
    frame.push(VerificationType::Float).unwrap();

    let result = handle_iaload(&mut frame, &ctx);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected int index")
    );
}

#[test]
fn test_iaload_wrong_array_type_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Float)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();

    let result = handle_iaload(&mut frame, &ctx);
    assert!(result.is_err());
}

#[test]
fn test_iastore_success() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Integer)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push(VerificationType::Integer).unwrap();

    handle_iastore(&mut frame, &ctx).unwrap();
    assert!(frame.is_stack_empty());
}

#[test]
fn test_iastore_wrong_value_type_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Integer)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push(VerificationType::Float).unwrap();

    let result = handle_iastore(&mut frame, &ctx);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected int value")
    );
}

#[test]
fn test_iastore_wrong_index_type_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Integer)))
        .unwrap();
    frame.push(VerificationType::Float).unwrap();
    frame.push(VerificationType::Integer).unwrap();

    let result = handle_iastore(&mut frame, &ctx);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected int index")
    );
}

#[test]
fn test_aaload_success() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    let string_array = VerificationType::Array(Box::new(VerificationType::java_lang_string()));
    frame.push(string_array).unwrap();
    frame.push(VerificationType::Integer).unwrap();

    handle_aaload(&mut frame, &ctx).unwrap();
    assert_eq!(*frame.peek().unwrap(), VerificationType::java_lang_string());
}

#[test]
fn test_aaload_null_array() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame.push(VerificationType::Null).unwrap();
    frame.push(VerificationType::Integer).unwrap();

    handle_aaload(&mut frame, &ctx).unwrap();
    assert_eq!(*frame.peek().unwrap(), VerificationType::Null);
}

#[test]
fn test_aaload_wrong_index_type_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    let string_array = VerificationType::Array(Box::new(VerificationType::java_lang_string()));
    frame.push(string_array).unwrap();
    frame.push(VerificationType::Float).unwrap();

    let result = handle_aaload(&mut frame, &ctx);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected int index")
    );
}

#[test]
fn test_aaload_primitive_array_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Integer)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();

    let result = handle_aaload(&mut frame, &ctx);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected array of references")
    );
}

#[test]
fn test_parse_array_component_int() {
    assert_eq!(
        parse_array_component(&JavaStr::cow_from_str("[I")).unwrap(),
        VerificationType::Integer
    );
}

#[test]
fn test_parse_array_component_object() {
    assert_eq!(
        parse_array_component(&JavaStr::cow_from_str("[Ljava/lang/String;")).unwrap(),
        VerificationType::java_lang_string()
    );
}

#[test]
fn legacy_aaload_preserves_narrow_primitive_array_components() {
    for (descriptor, component) in [
        ("[[B", VerificationType::Byte),
        ("[[Z", VerificationType::Boolean),
        ("[[C", VerificationType::Char),
        ("[[S", VerificationType::Short),
    ] {
        let mut frame = Frame::new(0, 2);
        frame
            .push(VerificationType::Object(JavaString::from(descriptor)))
            .unwrap();
        frame.push(VerificationType::Integer).unwrap();
        handle_aaload(&mut frame, &MockContext::STRICT).unwrap();
        assert_eq!(
            frame.stack,
            vec![VerificationType::Array(Box::new(component))]
        );
    }
    let mut frame = Frame::new(0, 2);
    frame
        .push(VerificationType::Object(JavaString::from("[B")))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();
    assert!(handle_aaload(&mut frame, &MockContext::STRICT).is_err());
}

#[test]
fn test_parse_array_component_nested_array() {
    assert_eq!(
        parse_array_component(&JavaStr::cow_from_str("[[I")).unwrap(),
        VerificationType::Array(Box::new(VerificationType::Integer))
    );
}

#[test]
fn test_parse_array_component_long() {
    assert_eq!(
        parse_array_component(&JavaStr::cow_from_str("[J")).unwrap(),
        VerificationType::Long
    );
}

#[test]
fn test_parse_array_component_float() {
    assert_eq!(
        parse_array_component(&JavaStr::cow_from_str("[F")).unwrap(),
        VerificationType::Float
    );
}

#[test]
fn test_parse_array_component_double() {
    assert_eq!(
        parse_array_component(&JavaStr::cow_from_str("[D")).unwrap(),
        VerificationType::Double
    );
}

#[test]
fn test_laload_success() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Long)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();

    handle_laload(&mut frame, &ctx).unwrap();
    assert_eq!(frame.stack_depth(), 2); // Long takes 2 slots
}

#[test]
fn test_laload_null_array_success() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame.push(VerificationType::Null).unwrap();
    frame.push(VerificationType::Integer).unwrap();

    handle_laload(&mut frame, &ctx).unwrap();
}

#[test]
fn test_laload_wrong_index_type_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Long)))
        .unwrap();
    frame.push(VerificationType::Float).unwrap();

    let result = handle_laload(&mut frame, &ctx);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected int index")
    );
}

#[test]
fn test_laload_wrong_array_type_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Integer)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();

    let result = handle_laload(&mut frame, &ctx);
    assert!(result.is_err());
}

#[test]
fn test_faload_success() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Float)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();

    handle_faload(&mut frame, &ctx).unwrap();
    assert_eq!(*frame.peek().unwrap(), VerificationType::Float);
}

#[test]
fn test_faload_wrong_index_type_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Float)))
        .unwrap();
    frame.push(VerificationType::Float).unwrap();

    let result = handle_faload(&mut frame, &ctx);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected int index")
    );
}

#[test]
fn test_faload_wrong_array_type_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Integer)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();

    let result = handle_faload(&mut frame, &ctx);
    assert!(result.is_err());
}

#[test]
fn test_daload_success() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Double)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();

    handle_daload(&mut frame, &ctx).unwrap();
    assert_eq!(frame.stack_depth(), 2); // Double takes 2 slots
}

#[test]
fn test_daload_wrong_index_type_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Double)))
        .unwrap();
    frame.push(VerificationType::Float).unwrap();

    let result = handle_daload(&mut frame, &ctx);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected int index")
    );
}

#[test]
fn test_daload_wrong_array_type_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Long)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();

    let result = handle_daload(&mut frame, &ctx);
    assert!(result.is_err());
}

#[test]
fn test_baload_success() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    // byte[] retains Byte components; baload pushes an Integer value.
    frame
        .push(VerificationType::Array(Box::new(VerificationType::Byte)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();

    handle_baload(&mut frame, &ctx).unwrap();
    assert_eq!(*frame.peek().unwrap(), VerificationType::Integer);
}

#[test]
fn test_baload_wrong_index_type_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Integer)))
        .unwrap();
    frame.push(VerificationType::Float).unwrap();

    let result = handle_baload(&mut frame, &ctx);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected int index")
    );
}

#[test]
fn test_baload_wrong_array_type_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Float)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();

    let result = handle_baload(&mut frame, &ctx);
    assert!(result.is_err());
}

#[test]
fn test_caload_success() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    // char[] retains Char components; caload pushes an Integer value.
    frame
        .push(VerificationType::Array(Box::new(VerificationType::Char)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();

    handle_caload(&mut frame, &ctx).unwrap();
    assert_eq!(*frame.peek().unwrap(), VerificationType::Integer);
}

#[test]
fn test_caload_wrong_index_type_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Integer)))
        .unwrap();
    frame.push(VerificationType::Float).unwrap();

    let result = handle_caload(&mut frame, &ctx);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected int index")
    );
}

#[test]
fn test_saload_success() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    // short[] retains Short components; saload pushes an Integer value.
    frame
        .push(VerificationType::Array(Box::new(VerificationType::Short)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();

    handle_saload(&mut frame, &ctx).unwrap();
    assert_eq!(*frame.peek().unwrap(), VerificationType::Integer);
}

#[test]
fn test_saload_wrong_index_type_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Integer)))
        .unwrap();
    frame.push(VerificationType::Float).unwrap();

    let result = handle_saload(&mut frame, &ctx);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected int index")
    );
}

#[test]
fn test_lastore_success() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Long)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push_category2(VerificationType::Long).unwrap();

    handle_lastore(&mut frame, &ctx).unwrap();
    assert!(frame.is_stack_empty());
}

#[test]
fn test_lastore_wrong_value_type_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Long)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push_category2(VerificationType::Double).unwrap();

    let result = handle_lastore(&mut frame, &ctx);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected long value")
    );
}

#[test]
fn test_lastore_wrong_index_type_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Long)))
        .unwrap();
    frame.push(VerificationType::Float).unwrap();
    frame.push_category2(VerificationType::Long).unwrap();

    let result = handle_lastore(&mut frame, &ctx);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected int index")
    );
}

#[test]
fn test_fastore_success() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Float)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push(VerificationType::Float).unwrap();

    handle_fastore(&mut frame, &ctx).unwrap();
    assert!(frame.is_stack_empty());
}

#[test]
fn test_fastore_wrong_value_type_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Float)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push(VerificationType::Integer).unwrap();

    let result = handle_fastore(&mut frame, &ctx);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected float value")
    );
}

#[test]
fn test_fastore_wrong_index_type_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Float)))
        .unwrap();
    frame.push(VerificationType::Float).unwrap();
    frame.push(VerificationType::Float).unwrap();

    let result = handle_fastore(&mut frame, &ctx);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected int index")
    );
}

#[test]
fn test_dastore_success() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Double)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push_category2(VerificationType::Double).unwrap();

    handle_dastore(&mut frame, &ctx).unwrap();
    assert!(frame.is_stack_empty());
}

#[test]
fn test_dastore_wrong_value_type_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Double)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push_category2(VerificationType::Long).unwrap();

    let result = handle_dastore(&mut frame, &ctx);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected double value")
    );
}

#[test]
fn test_dastore_wrong_index_type_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Double)))
        .unwrap();
    frame.push(VerificationType::Float).unwrap();
    frame.push_category2(VerificationType::Double).unwrap();

    let result = handle_dastore(&mut frame, &ctx);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected int index")
    );
}

#[test]
fn test_aastore_success() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    let string_array = VerificationType::Array(Box::new(VerificationType::java_lang_string()));
    frame.push(string_array).unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push(VerificationType::java_lang_string()).unwrap();

    handle_aastore(&mut frame, &ctx).unwrap();
    assert!(frame.is_stack_empty());
}

#[test]
fn test_aastore_null_value_success() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    let string_array = VerificationType::Array(Box::new(VerificationType::java_lang_string()));
    frame.push(string_array).unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push(VerificationType::Null).unwrap();

    handle_aastore(&mut frame, &ctx).unwrap();
    assert!(frame.is_stack_empty());
}

#[test]
fn test_aastore_null_array_success() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame.push(VerificationType::Null).unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push(VerificationType::java_lang_string()).unwrap();

    handle_aastore(&mut frame, &ctx).unwrap();
    assert!(frame.is_stack_empty());
}

#[test]
fn test_aastore_wrong_value_type_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    let string_array = VerificationType::Array(Box::new(VerificationType::java_lang_string()));
    frame.push(string_array).unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push(VerificationType::Integer).unwrap();

    let result = handle_aastore(&mut frame, &ctx);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected reference value")
    );
}

#[test]
fn test_aastore_wrong_index_type_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    let string_array = VerificationType::Array(Box::new(VerificationType::java_lang_string()));
    frame.push(string_array).unwrap();
    frame.push(VerificationType::Float).unwrap();
    frame.push(VerificationType::java_lang_string()).unwrap();

    let result = handle_aastore(&mut frame, &ctx);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected int index")
    );
}

#[test]
fn test_aastore_primitive_array_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Integer)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push(VerificationType::java_lang_string()).unwrap();

    let result = handle_aastore(&mut frame, &ctx);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected array of references")
    );
}

#[test]
fn test_aastore_not_array_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame.push(VerificationType::java_lang_object()).unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push(VerificationType::java_lang_string()).unwrap();

    let result = handle_aastore(&mut frame, &ctx);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected array reference")
    );
}

#[test]
fn test_bastore_success() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    // byte[] retains Byte components; bastore consumes an Integer value.
    frame
        .push(VerificationType::Array(Box::new(VerificationType::Byte)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push(VerificationType::Integer).unwrap();

    handle_bastore(&mut frame, &ctx).unwrap();
    assert!(frame.is_stack_empty());
}

#[test]
fn test_bastore_wrong_value_type_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Integer)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push(VerificationType::Float).unwrap();

    let result = handle_bastore(&mut frame, &ctx);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected int value")
    );
}

#[test]
fn test_bastore_wrong_index_type_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Integer)))
        .unwrap();
    frame.push(VerificationType::Float).unwrap();
    frame.push(VerificationType::Integer).unwrap();

    let result = handle_bastore(&mut frame, &ctx);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected int index")
    );
}

#[test]
fn test_castore_success() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    // char[] retains Char components; castore consumes an Integer value.
    frame
        .push(VerificationType::Array(Box::new(VerificationType::Char)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push(VerificationType::Integer).unwrap();

    handle_castore(&mut frame, &ctx).unwrap();
    assert!(frame.is_stack_empty());
}

#[test]
fn test_castore_wrong_value_type_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Integer)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push(VerificationType::Float).unwrap();

    let result = handle_castore(&mut frame, &ctx);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected int value")
    );
}

#[test]
fn test_castore_wrong_index_type_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Integer)))
        .unwrap();
    frame.push(VerificationType::Float).unwrap();
    frame.push(VerificationType::Integer).unwrap();

    let result = handle_castore(&mut frame, &ctx);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected int index")
    );
}

#[test]
fn test_sastore_success() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    // short[] retains Short components; sastore consumes an Integer value.
    frame
        .push(VerificationType::Array(Box::new(VerificationType::Short)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push(VerificationType::Integer).unwrap();

    handle_sastore(&mut frame, &ctx).unwrap();
    assert!(frame.is_stack_empty());
}

#[test]
fn test_sastore_wrong_value_type_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Integer)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push(VerificationType::Float).unwrap();

    let result = handle_sastore(&mut frame, &ctx);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected int value")
    );
}

#[test]
fn test_sastore_wrong_index_type_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Integer)))
        .unwrap();
    frame.push(VerificationType::Float).unwrap();
    frame.push(VerificationType::Integer).unwrap();

    let result = handle_sastore(&mut frame, &ctx);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected int index")
    );
}

#[test]
fn test_parse_array_component_byte() {
    assert_eq!(
        parse_array_component(&JavaStr::cow_from_str("[B")).unwrap(),
        VerificationType::Integer
    );
}

#[test]
fn test_parse_array_component_char() {
    assert_eq!(
        parse_array_component(&JavaStr::cow_from_str("[C")).unwrap(),
        VerificationType::Integer
    );
}

#[test]
fn test_parse_array_component_short() {
    assert_eq!(
        parse_array_component(&JavaStr::cow_from_str("[S")).unwrap(),
        VerificationType::Integer
    );
}

#[test]
fn test_parse_array_component_boolean() {
    assert_eq!(
        parse_array_component(&JavaStr::cow_from_str("[Z")).unwrap(),
        VerificationType::Integer
    );
}

#[test]
fn test_parse_array_component_invalid_no_bracket() {
    let result = parse_array_component(&JavaStr::cow_from_str("I"));
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("Invalid array descriptor")
    );
}

#[test]
fn test_parse_array_component_invalid_object_no_semicolon() {
    let result = parse_array_component(&JavaStr::cow_from_str("[Ljava/lang/String"));
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("Invalid array descriptor")
    );
}

#[test]
fn test_parse_array_component_unknown_type() {
    let result = parse_array_component(&JavaStr::cow_from_str("[X"));
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("Invalid array descriptor")
    );
}

#[test]
fn test_aaload_legacy_array_preserves_lone_surrogates() {
    let name = JavaString::from_mutf8(b"[LA\xed\xa0\x80;".to_vec()).unwrap();
    let mut frame = Frame::new(0, 2);
    frame.push(VerificationType::Object(name)).unwrap();
    frame.push(VerificationType::Integer).unwrap();
    handle_aaload(&mut frame, &MockContext::PERMISSIVE).unwrap();
    assert_eq!(
        frame.pop().unwrap(),
        VerificationType::Object(JavaString::from_mutf8(b"A\xed\xa0\x80".to_vec()).unwrap())
    );
}

#[test]
fn test_aaload_legacy_array_representation() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    // Legacy representation: Object with name starting with '['
    frame
        .push(VerificationType::Object(JavaString::from(
            "[Ljava/lang/String;",
        )))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();

    handle_aaload(&mut frame, &ctx).unwrap();
}

#[test]
fn test_aaload_not_array_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame.push(VerificationType::java_lang_object()).unwrap();
    frame.push(VerificationType::Integer).unwrap();

    let result = handle_aaload(&mut frame, &ctx);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected array reference")
    );
}

#[test]
fn test_iaload_not_array_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame.push(VerificationType::java_lang_object()).unwrap();
    frame.push(VerificationType::Integer).unwrap();

    let result = handle_iaload(&mut frame, &ctx);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected array reference")
    );
}

#[test]
fn test_iastore_not_array_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame.push(VerificationType::java_lang_object()).unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push(VerificationType::Integer).unwrap();

    let result = handle_iastore(&mut frame, &ctx);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected array reference")
    );
}

#[test]
fn test_iastore_wrong_array_type_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Float)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push(VerificationType::Integer).unwrap();

    let result = handle_iastore(&mut frame, &ctx);
    assert!(result.is_err());
}

#[test]
fn test_baload_not_array_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame.push(VerificationType::java_lang_object()).unwrap();
    frame.push(VerificationType::Integer).unwrap();

    let result = handle_baload(&mut frame, &ctx);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected array reference")
    );
}

#[test]
fn test_bastore_not_array_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame.push(VerificationType::java_lang_object()).unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push(VerificationType::Integer).unwrap();

    let result = handle_bastore(&mut frame, &ctx);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected array reference")
    );
}

#[test]
fn test_bastore_wrong_array_type_fails() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);

    frame
        .push(VerificationType::Array(Box::new(VerificationType::Float)))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push(VerificationType::Integer).unwrap();

    let result = handle_bastore(&mut frame, &ctx);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("expected byte[] or boolean[]")
    );
}

#[test]
fn test_aastore_legacy_array_representation() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame
        .push(VerificationType::Object(JavaString::from(
            "[Ljava/lang/Object;",
        )))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push(VerificationType::java_lang_string()).unwrap();

    assert!(handle_aastore(&mut frame, &ctx).is_ok());
}

#[test]
fn test_byte_or_boolean_array_accepts_null() {
    let ctx = MockContext::PERMISSIVE;
    let mut frame = Frame::new(5, 10);
    frame.push(VerificationType::Null).unwrap();
    frame.push(VerificationType::Integer).unwrap();
    assert!(handle_baload(&mut frame, &ctx).is_ok());
}

#[test]
fn test_aastore_initialized_reference_constraints() {
    for value in [
        VerificationType::Uninitialized(0),
        VerificationType::UninitializedThis,
    ] {
        for array in [
            VerificationType::Null,
            VerificationType::Array(Box::new(VerificationType::java_lang_object())),
        ] {
            let mut frame = Frame::new(0, 3);
            frame.push(array).unwrap();
            frame.push(VerificationType::Integer).unwrap();
            frame.push(value.clone()).unwrap();
            assert!(handle_aastore(&mut frame, &MockContext::PERMISSIVE).is_err());
        }
    }
    // An initialized Object may be stored into String[]; a mismatch is a runtime exception.
    let mut frame = Frame::new(0, 3);
    frame
        .push(VerificationType::Array(Box::new(
            VerificationType::java_lang_string(),
        )))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push(VerificationType::java_lang_object()).unwrap();
    assert!(handle_aastore(&mut frame, &MockContext::STRICT).is_ok());
    let mut frame = Frame::new(0, 3);
    frame
        .push(VerificationType::Object(JavaString::from("[I")))
        .unwrap();
    frame.push(VerificationType::Integer).unwrap();
    frame.push(VerificationType::Null).unwrap();
    assert!(handle_aastore(&mut frame, &MockContext::PERMISSIVE).is_err());
}
