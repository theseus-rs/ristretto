use super::parse_type_descriptor_with;
use crate::verifiers::bytecode::frame::Frame;
use crate::verifiers::bytecode::type_system::{ClassName, VerificationType};
use crate::verifiers::context::VerificationContext;
use crate::verifiers::error::{Result, VerifyError};
use crate::{FieldType, JavaStr};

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
    handle_getfield_with(
        frame,
        class_name,
        field_descriptor,
        context,
        &mut ClassName::from_java_str,
    )
}

/// Handles `getfield` using `intern` to cache resulting class names.
pub(crate) fn handle_getfield_with<'a, C: VerificationContext>(
    frame: &mut Frame,
    class_name: &JavaStr,
    field_descriptor: &'a JavaStr,
    context: &C,
    intern: &mut impl FnMut(&'a JavaStr) -> ClassName,
) -> Result<()> {
    let objectref = frame.pop()?;

    // Verify objectref is assignable to the field's class
    if !objectref.is_null() && !objectref.is_assignable_to_class(class_name, context)? {
        return Err(VerifyError::VerifyError(format!(
            "getfield: {objectref} is not assignable to {class_name}"
        )));
    }

    // Push the field type
    let field_type = parse_type_descriptor_with(field_descriptor, intern)?;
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
    let parsed = FieldType::parse_field_descriptor_borrowed(field_descriptor)
        .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;

    // Pop value
    let value = if parsed.is_category2() {
        frame.pop_category2()?
    } else {
        frame.pop()?
    };

    // Verify value is assignable to field type (zero allocation)
    if !value.is_assignable_to_parsed_field(parsed, context)? {
        let field_type = VerificationType::from_parsed_field(parsed)?;
        return Err(VerifyError::VerifyError(format!(
            "putfield: {value} is not assignable to {field_type}"
        )));
    }

    // Pop objectref
    let objectref = frame.pop()?;

    // For putfield on uninitialized 'this', the objectref can be UninitializedThis
    // when setting fields in a constructor before calling super()
    if !matches!(objectref, VerificationType::UninitializedThis)
        && !objectref.is_null()
        && !objectref.is_assignable_to_class(class_name, context)?
    {
        return Err(VerifyError::VerifyError(format!(
            "putfield: {objectref} is not assignable to {class_name}"
        )));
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
    handle_getstatic_with(frame, field_descriptor, &mut ClassName::from_java_str)
}

/// Handles `getstatic` using `intern` to cache resulting class names.
pub(crate) fn handle_getstatic_with<'a>(
    frame: &mut Frame,
    field_descriptor: &'a JavaStr,
    intern: &mut impl FnMut(&'a JavaStr) -> ClassName,
) -> Result<()> {
    let field_type = parse_type_descriptor_with(field_descriptor, intern)?;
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
    let parsed = FieldType::parse_field_descriptor_borrowed(field_descriptor)
        .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;

    let value = if parsed.is_category2() {
        frame.pop_category2()?
    } else {
        frame.pop()?
    };

    if !value.is_assignable_to_parsed_field(parsed, context)? {
        let field_type = VerificationType::from_parsed_field(parsed)?;
        return Err(VerifyError::VerifyError(format!(
            "putstatic: {value} is not assignable to {field_type}"
        )));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verifiers::bytecode::handlers::test_utils::MockContext;

    #[test]
    fn covers_putfield_and_putstatic_invalid_descriptor() {
        let ctx = MockContext::PERMISSIVE;
        let cls = JavaStr::cow_from_str("Test");
        let bad = JavaStr::cow_from_str("??");
        let mut frame = Frame::new(1, 4);
        assert!(matches!(
            handle_putfield(&mut frame, &cls, &bad, &ctx),
            Err(VerifyError::ClassFormatError(_))
        ));
        assert!(matches!(
            handle_putstatic(&mut frame, &bad, &ctx),
            Err(VerifyError::ClassFormatError(_))
        ));
    }
}
