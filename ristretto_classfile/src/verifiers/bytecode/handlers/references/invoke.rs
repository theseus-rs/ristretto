use super::parse_type_descriptor;
use crate::verifiers::bytecode::frame::Frame;
use crate::verifiers::bytecode::type_system::VerificationType;
use crate::verifiers::context::VerificationContext;
use crate::verifiers::error::{Result, VerifyError};
use crate::{CLASS_INITIALIZER_NAME, CONSTRUCTOR_NAME, FieldType, JavaStr, JavaString};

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
    if method_name == CONSTRUCTOR_NAME || method_name == CLASS_INITIALIZER_NAME {
        return Err(VerifyError::VerifyError(
            "<init> may only be invoked by invokespecial".to_string(),
        ));
    }

    let (params, return_type) = FieldType::parse_method_descriptor(descriptor)
        .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;

    // Pop arguments in reverse order
    for param in params.iter().rev() {
        let param_type = VerificationType::from_field_type(param);
        let value = if param_type.is_category2() {
            frame.pop_category2()?
        } else {
            frame.pop()?
        };

        if !value.is_assignable_to(&param_type, context)? {
            return Err(VerifyError::VerifyError(format!(
                "invoke: argument {value} is not assignable to {param_type}"
            )));
        }
    }

    // For non-static methods, pop objectref
    if !is_static {
        let objectref = frame.pop()?;

        let expected = if class_name.as_bytes().starts_with(b"[") {
            parse_type_descriptor(class_name)?
        } else {
            VerificationType::Object(JavaString::from(class_name))
        };
        if !objectref.is_null() && !objectref.is_assignable_to(&expected, context)? {
            return Err(VerifyError::VerifyError(format!(
                "invoke: {objectref} is not assignable to {class_name}"
            )));
        }
    }

    // Push return type
    if let Some(ret) = return_type {
        let ret_type = VerificationType::from_field_type(&ret);
        frame.push(ret_type.clone())?;
        if ret_type.is_category2() {
            frame.push(VerificationType::Top)?;
        }
        Ok(Some(ret_type))
    } else {
        Ok(None)
    }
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
    let (params, return_type) = FieldType::parse_method_descriptor(descriptor)
        .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;

    // Pop arguments in reverse order
    for param in params.iter().rev() {
        let param_type = VerificationType::from_field_type(param);
        let value = if param_type.is_category2() {
            frame.pop_category2()?
        } else {
            frame.pop()?
        };

        if !value.is_assignable_to(&param_type, context)? {
            return Err(VerifyError::VerifyError(format!(
                "invokespecial: argument {value} is not assignable to {param_type}"
            )));
        }
    }

    // Pop objectref
    let objectref = frame.pop()?;

    if method_name == CONSTRUCTOR_NAME {
        // Constructor call; initialize the object
        match &objectref {
            VerificationType::Uninitialized(offset) => {
                let initialized = VerificationType::Object(JavaString::from(class_name));
                frame.initialize_object(&VerificationType::Uninitialized(*offset), &initialized);
            }
            VerificationType::UninitializedThis => {
                let initialized = VerificationType::Object(JavaString::from(current_class));
                frame.initialize_object(&VerificationType::UninitializedThis, &initialized);
            }
            _ => {
                return Err(VerifyError::VerifyError(format!(
                    "invokespecial <init>: expected uninitialized object, got {objectref}"
                )));
            }
        }
    } else {
        // Non-constructor special method
        let expected = VerificationType::Object(JavaString::from(class_name));
        if !objectref.is_null() && !objectref.is_assignable_to(&expected, context)? {
            return Err(VerifyError::VerifyError(format!(
                "invokespecial: {objectref} is not assignable to {class_name}"
            )));
        }
    }

    // Push return type
    if let Some(ret) = return_type {
        let ret_type = VerificationType::from_field_type(&ret);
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
    let (params, return_type) = FieldType::parse_method_descriptor(descriptor)
        .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;

    // Pop arguments in reverse order
    for param in params.iter().rev() {
        let param_type = VerificationType::from_field_type(param);
        let value = if param_type.is_category2() {
            frame.pop_category2()?
        } else {
            frame.pop()?
        };

        if !value.is_assignable_to(&param_type, context)? {
            return Err(VerifyError::VerifyError(format!(
                "invokedynamic: argument {value} is not assignable to {param_type}"
            )));
        }
    }

    // Push return type
    if let Some(ret) = return_type {
        let ret_type = VerificationType::from_field_type(&ret);
        if ret_type.is_category2() {
            frame.push(ret_type)?;
            frame.push(VerificationType::Top)?;
        } else {
            frame.push(ret_type)?;
        }
    }

    Ok(())
}
