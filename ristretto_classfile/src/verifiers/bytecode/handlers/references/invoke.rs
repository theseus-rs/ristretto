use crate::field_type::{ParsedBase, ParsedField};
use crate::verifiers::bytecode::frame::Frame;
use crate::verifiers::bytecode::type_system::{ClassName, VerificationType};
use crate::verifiers::context::VerificationContext;
use crate::verifiers::error::{Result, VerifyError};
use crate::{BaseType, CLASS_INITIALIZER_NAME, CONSTRUCTOR_NAME, FieldType, JavaStr};

/// Scans a method descriptor without heap allocation for typical arities (<= 16 parameters),
/// pops and checks each argument in reverse order, and returns the borrowed return field type.
fn pop_and_check_args<'a, C: VerificationContext>(
    frame: &mut Frame,
    descriptor: &'a JavaStr,
    label: &str,
    context: &C,
) -> Result<Option<ParsedField<'a>>> {
    const INLINE_CAP: usize = 16;
    const DUMMY: ParsedField<'static> = ParsedField {
        dimensions: 0,
        base: ParsedBase::Primitive(BaseType::Int),
    };
    let mut inline = [DUMMY; INLINE_CAP];
    let mut inline_len = 0usize;
    let mut overflow = Vec::new();

    let (_, return_field) = FieldType::scan_method_descriptor_borrowed(descriptor, |param| {
        if let Some(slot) = inline.get_mut(inline_len) {
            *slot = param;
            inline_len += 1;
        } else {
            overflow.push(param);
        }
    })
    .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;

    let mut check_param = |param: ParsedField<'a>| -> Result<()> {
        let value = if param.is_category2() {
            frame.pop_category2()?
        } else {
            frame.pop()?
        };
        if !value.is_assignable_to_parsed_field(param, context)? {
            let param_type = VerificationType::from_parsed_field(param)?;
            return Err(VerifyError::VerifyError(format!(
                "{label}: argument {value} is not assignable to {param_type}"
            )));
        }
        Ok(())
    };

    for &param in overflow.iter().rev() {
        check_param(param)?;
    }
    if let Some(slice) = inline.get(..inline_len) {
        for &param in slice.iter().rev() {
            check_param(param)?;
        }
    }
    Ok(return_field)
}

/// Handles method invocation instructions.
///
/// Pops arguments and objectref (for non-static), pushes return value.
///
/// # Errors
///
/// Returns an error if the argument types are incorrect.
pub fn handle_invoke<C: VerificationContext>(
    frame: &mut Frame,
    class_name: &JavaStr,
    method_name: &JavaStr,
    descriptor: &JavaStr,
    is_static: bool,
    context: &C,
) -> Result<Option<VerificationType>> {
    let return_field = handle_invoke_common(
        frame,
        class_name,
        method_name,
        descriptor,
        is_static,
        context,
    )?;
    if let Some(ret) = return_field {
        let ret_type = VerificationType::from_parsed_field(ret)?;
        frame.push(ret_type.clone())?;
        if ret_type.is_category2() {
            frame.push(VerificationType::Top)?;
        }
        Ok(Some(ret_type))
    } else {
        Ok(None)
    }
}

/// Handles method invocation using `intern` for return types and avoiding redundant clones.
pub(crate) fn handle_invoke_with<'a, C: VerificationContext>(
    frame: &mut Frame,
    class_name: &JavaStr,
    method_name: &JavaStr,
    descriptor: &'a JavaStr,
    is_static: bool,
    context: &C,
    intern: &mut impl FnMut(&'a JavaStr) -> ClassName,
) -> Result<()> {
    let return_field = handle_invoke_common(
        frame,
        class_name,
        method_name,
        descriptor,
        is_static,
        context,
    )?;
    if let Some(ret) = return_field {
        let ret_type = VerificationType::from_parsed_field_with(ret, intern)?;
        if ret_type.is_category2() {
            frame.push(ret_type)?;
            frame.push(VerificationType::Top)?;
        } else {
            frame.push(ret_type)?;
        }
    }
    Ok(())
}

fn handle_invoke_common<'a, C: VerificationContext>(
    frame: &mut Frame,
    class_name: &JavaStr,
    method_name: &JavaStr,
    descriptor: &'a JavaStr,
    is_static: bool,
    context: &C,
) -> Result<Option<ParsedField<'a>>> {
    if method_name == CONSTRUCTOR_NAME || method_name == CLASS_INITIALIZER_NAME {
        return Err(VerifyError::VerifyError(
            "<init> may only be invoked by invokespecial".to_string(),
        ));
    }

    let return_field = pop_and_check_args(frame, descriptor, "invoke", context)?;

    // For non-static methods, pop objectref
    if !is_static {
        let objectref = frame.pop()?;

        if !objectref.is_null() {
            let assignable = if class_name.as_bytes().starts_with(b"[") {
                let parsed = FieldType::parse_field_descriptor_borrowed(class_name)
                    .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;
                objectref.is_assignable_to_parsed_field(parsed, context)?
            } else {
                objectref.is_assignable_to_class(class_name, context)?
            };
            if !assignable {
                return Err(VerifyError::VerifyError(format!(
                    "invoke: {objectref} is not assignable to {class_name}"
                )));
            }
        }
    }

    Ok(return_field)
}

/// Handles `invokespecial` including constructor calls.
///
/// # Errors
///
/// Returns an error if the argument types are incorrect.
pub fn handle_invokespecial<C: VerificationContext>(
    frame: &mut Frame,
    class_name: &JavaStr,
    method_name: &JavaStr,
    descriptor: &JavaStr,
    current_class: &JavaStr,
    context: &C,
) -> Result<()> {
    handle_invokespecial_with(
        frame,
        class_name,
        method_name,
        descriptor,
        current_class,
        context,
        &mut ClassName::from_java_str,
    )
}

/// Handles `invokespecial` using `intern` to cache initialized class and return types.
pub(crate) fn handle_invokespecial_with<'a, C: VerificationContext>(
    frame: &mut Frame,
    class_name: &'a JavaStr,
    method_name: &JavaStr,
    descriptor: &'a JavaStr,
    current_class: &'a JavaStr,
    context: &C,
    intern: &mut impl FnMut(&'a JavaStr) -> ClassName,
) -> Result<()> {
    let return_field = pop_and_check_args(frame, descriptor, "invokespecial", context)?;

    // Pop objectref
    let objectref = frame.pop()?;

    if method_name == CONSTRUCTOR_NAME {
        // Constructor call; initialize the object
        match &objectref {
            VerificationType::Uninitialized(offset) => {
                let initialized = VerificationType::Object(intern(class_name));
                frame.initialize_object(&VerificationType::Uninitialized(*offset), &initialized);
            }
            VerificationType::UninitializedThis => {
                let initialized = VerificationType::Object(intern(current_class));
                frame.initialize_object(&VerificationType::UninitializedThis, &initialized);
            }
            _ => {
                return Err(VerifyError::VerifyError(format!(
                    "invokespecial <init>: expected uninitialized object, got {objectref}"
                )));
            }
        }
    } else if !objectref.is_null() && !objectref.is_assignable_to_class(class_name, context)? {
        return Err(VerifyError::VerifyError(format!(
            "invokespecial: {objectref} is not assignable to {class_name}"
        )));
    }

    // Push return type
    if let Some(ret) = return_field {
        let ret_type = VerificationType::from_parsed_field_with(ret, intern)?;
        if ret_type.is_category2() {
            frame.push(ret_type)?;
            frame.push(VerificationType::Top)?;
        } else {
            frame.push(ret_type)?;
        }
    }

    Ok(())
}

/// Handles `invokedynamic`.
///
/// # Errors
///
/// Returns an error if the argument types are incorrect.
///
/// # References
///
/// - [JVMS §6.5.invokedynamic](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.invokedynamic)
pub fn handle_invokedynamic<C: VerificationContext>(
    frame: &mut Frame,
    descriptor: &JavaStr,
    context: &C,
) -> Result<()> {
    handle_invokedynamic_with(frame, descriptor, context, &mut ClassName::from_java_str)
}

/// Handles `invokedynamic` using `intern` to cache return class names.
pub(crate) fn handle_invokedynamic_with<'a, C: VerificationContext>(
    frame: &mut Frame,
    descriptor: &'a JavaStr,
    context: &C,
    intern: &mut impl FnMut(&'a JavaStr) -> ClassName,
) -> Result<()> {
    let return_field = pop_and_check_args(frame, descriptor, "invokedynamic", context)?;

    // Push return type
    if let Some(ret) = return_field {
        let ret_type = VerificationType::from_parsed_field_with(ret, intern)?;
        if ret_type.is_category2() {
            frame.push(ret_type)?;
            frame.push(VerificationType::Top)?;
        } else {
            frame.push(ret_type)?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verifiers::bytecode::handlers::test_utils::MockContext;

    #[test]
    fn covers_invoke_overflow_args_and_invalid_array_receiver_class() {
        let ctx = MockContext::PERMISSIVE;
        let desc = JavaStr::cow_from_str("(IIIIIIIIIIIIIIIIII)V");
        let cls = JavaStr::cow_from_str("Test");
        let name = JavaStr::cow_from_str("many");

        let mut frame = Frame::new(1, 20);
        for _ in 0..18 {
            frame.push(VerificationType::Integer).unwrap();
        }
        assert!(handle_invoke(&mut frame, &cls, &name, &desc, true, &ctx).is_ok());

        // Type mismatch in overflow arg (>16)
        let mut bad_frame = Frame::new(1, 20);
        for _ in 0..17 {
            bad_frame.push(VerificationType::Integer).unwrap();
        }
        bad_frame.push(VerificationType::Float).unwrap();
        assert!(handle_invoke(&mut bad_frame, &cls, &name, &desc, true, &ctx).is_err());

        // Invalid array class name "[Q" for non-static invoke
        let bad_arr_cls = JavaStr::cow_from_str("[Q");
        let void_desc = JavaStr::cow_from_str("()V");
        let mut obj_frame = Frame::new(1, 2);
        obj_frame
            .push(VerificationType::java_lang_object())
            .unwrap();
        assert!(
            handle_invoke(&mut obj_frame, &bad_arr_cls, &name, &void_desc, false, &ctx).is_err()
        );
    }
}
