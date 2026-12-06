use super::parse_type_descriptor;
use crate::verifiers::bytecode::frame::Frame;
use crate::verifiers::bytecode::type_system::VerificationType;
use crate::verifiers::context::VerificationContext;
use crate::verifiers::error::{Result, VerifyError};
use crate::{JavaStr, JavaString};

/// Handles `getfield` - get instance field.
///
/// Stack: ..., objectref -> ..., value
///
/// # Errors
///
/// Returns an error if the object type is incorrect.
///
/// # References
///
/// - [JVMS §6.5.getfield](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.getfield)
pub fn handle_getfield<C: VerificationContext>(
    frame: &mut Frame,
    class_name: &JavaStr,
    field_descriptor: &JavaStr,
    context: &C,
) -> Result<()> {
    let objectref = frame.pop()?;

    // Verify objectref is assignable to the field's class
    if !objectref.is_null() {
        let expected = VerificationType::Object(JavaString::from(class_name));
        if !objectref.is_assignable_to(&expected, context)? {
            return Err(VerifyError::VerifyError(format!(
                "getfield: {objectref} is not assignable to {class_name}"
            )));
        }
    }

    // Push the field type
    let field_type = parse_type_descriptor(field_descriptor)?;
    if field_type.is_category2() {
        frame.push(field_type)?;
        frame.push(VerificationType::Top)
    } else {
        frame.push(field_type)
    }
}

/// Handles `putfield` - set instance field.
///
/// Stack: ..., objectref, value -> ...
///
/// # Errors
///
/// Returns an error if the types are incorrect.
///
/// # References
///
/// - [JVMS §6.5.putfield](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.putfield)
pub fn handle_putfield<C: VerificationContext>(
    frame: &mut Frame,
    class_name: &JavaStr,
    field_descriptor: &JavaStr,
    context: &C,
) -> Result<()> {
    let field_type = parse_type_descriptor(field_descriptor)?;

    // Pop value
    let value = if field_type.is_category2() {
        frame.pop_category2()?
    } else {
        frame.pop()?
    };

    // Verify value is assignable to field type
    if !value.is_assignable_to(&field_type, context)? {
        return Err(VerifyError::VerifyError(format!(
            "putfield: {value} is not assignable to {field_type}"
        )));
    }

    // Pop objectref
    let objectref = frame.pop()?;

    // For putfield on uninitialized 'this', the objectref can be UninitializedThis
    // when setting fields in a constructor before calling super()
    if !matches!(objectref, VerificationType::UninitializedThis) && !objectref.is_null() {
        let expected = VerificationType::Object(JavaString::from(class_name));
        if !objectref.is_assignable_to(&expected, context)? {
            return Err(VerifyError::VerifyError(format!(
                "putfield: {objectref} is not assignable to {class_name}"
            )));
        }
    }

    Ok(())
}

/// Handles `getstatic` - get static field.
///
/// Stack: ... -> ..., value
///
/// # Errors
///
/// Returns an error if the descriptor is invalid.
///
/// # References
///
/// - [JVMS §6.5.getstatic](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.getstatic)
pub fn handle_getstatic(frame: &mut Frame, field_descriptor: &JavaStr) -> Result<()> {
    let field_type = parse_type_descriptor(field_descriptor)?;
    if field_type.is_category2() {
        frame.push(field_type)?;
        frame.push(VerificationType::Top)
    } else {
        frame.push(field_type)
    }
}

/// Handles `putstatic` - set static field.
///
/// Stack: ..., value -> ...
///
/// # Errors
///
/// Returns an error if the value type is incorrect.
///
/// # References
///
/// - [JVMS §6.5.putstatic](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.putstatic)
pub fn handle_putstatic<C: VerificationContext>(
    frame: &mut Frame,
    field_descriptor: &JavaStr,
    context: &C,
) -> Result<()> {
    let field_type = parse_type_descriptor(field_descriptor)?;

    let value = if field_type.is_category2() {
        frame.pop_category2()?
    } else {
        frame.pop()?
    };

    if !value.is_assignable_to(&field_type, context)? {
        return Err(VerifyError::VerifyError(format!(
            "putstatic: {value} is not assignable to {field_type}"
        )));
    }

    Ok(())
}
