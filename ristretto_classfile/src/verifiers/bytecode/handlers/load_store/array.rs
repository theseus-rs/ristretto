use crate::verifiers::bytecode::frame::Frame;
use crate::verifiers::bytecode::type_system::VerificationType;
use crate::verifiers::context::VerificationContext;
use crate::verifiers::error::{Result, VerifyError};
use crate::{FieldType, JavaStr};

/// Handles `iaload` - load int from array.
///
/// Stack: ..., arrayref, index -> ..., value
///
/// # Errors
///
/// Returns an error if the stack types are incorrect.
///
/// # References
///
/// - [JVMS §6.5.iaload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iaload)
pub fn handle_iaload<C: VerificationContext>(frame: &mut Frame, _context: &C) -> Result<()> {
    // Pop index (must be int)
    let index_type = frame.pop()?;
    if index_type != VerificationType::Integer {
        return Err(VerifyError::VerifyError(format!(
            "iaload: expected int index, got {index_type}"
        )));
    }

    // Pop arrayref (must be int[])
    let array_type = frame.pop()?;
    verify_array_of(&array_type, &VerificationType::Integer, "iaload")?;

    // Push int result
    frame.push(VerificationType::Integer)
}

/// Handles `laload` - load long from array.
///
/// # Errors
///
/// Returns an error if the stack types are incorrect.
///
/// # References
///
/// - [JVMS §6.5.laload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.laload)
pub fn handle_laload<C: VerificationContext>(frame: &mut Frame, _context: &C) -> Result<()> {
    let index_type = frame.pop()?;
    if index_type != VerificationType::Integer {
        return Err(VerifyError::VerifyError(format!(
            "laload: expected int index, got {index_type}"
        )));
    }

    let array_type = frame.pop()?;
    verify_array_of(&array_type, &VerificationType::Long, "laload")?;

    frame.push_category2(VerificationType::Long)
}

/// Handles `faload` - load float from array.
///
/// # Errors
///
/// Returns an error if the stack types are incorrect.
///
/// # References
///
/// - [JVMS §6.5.faload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.faload)
pub fn handle_faload<C: VerificationContext>(frame: &mut Frame, _context: &C) -> Result<()> {
    let index_type = frame.pop()?;
    if index_type != VerificationType::Integer {
        return Err(VerifyError::VerifyError(format!(
            "faload: expected int index, got {index_type}"
        )));
    }

    let array_type = frame.pop()?;
    verify_array_of(&array_type, &VerificationType::Float, "faload")?;

    frame.push(VerificationType::Float)
}

/// Handles `daload` - load double from array.
///
/// # Errors
///
/// Returns an error if the stack types are incorrect.
///
/// # References
///
/// - [JVMS §6.5.daload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.daload)
pub fn handle_daload<C: VerificationContext>(frame: &mut Frame, _context: &C) -> Result<()> {
    let index_type = frame.pop()?;
    if index_type != VerificationType::Integer {
        return Err(VerifyError::VerifyError(format!(
            "daload: expected int index, got {index_type}"
        )));
    }

    let array_type = frame.pop()?;
    verify_array_of(&array_type, &VerificationType::Double, "daload")?;

    frame.push_category2(VerificationType::Double)
}

/// Handles `aaload` - load reference from array.
///
/// # Errors
///
/// Returns an error if the stack types are incorrect.
///
/// # References
///
/// - [JVMS §6.5.aaload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.aaload)
pub fn handle_aaload<C: VerificationContext>(frame: &mut Frame, _context: &C) -> Result<()> {
    let index_type = frame.pop()?;
    if index_type != VerificationType::Integer {
        return Err(VerifyError::VerifyError(format!(
            "aaload: expected int index, got {index_type}"
        )));
    }

    let array_type = frame.pop()?;

    // Handle null reference
    if array_type == VerificationType::Null {
        frame.push(VerificationType::Null)?;
        return Ok(());
    }

    // Must be an array of references
    match &array_type {
        VerificationType::Array(component) => {
            if !component.is_reference() && !component.is_null() {
                return Err(VerifyError::VerifyError(format!(
                    "aaload: expected array of references, got array of {component}"
                )));
            }
            frame.push(component.as_ref().clone())
        }
        VerificationType::Object(name) if name.as_bytes().first() == Some(&b'[') => {
            // Legacy array representation; parse component type
            let component = parse_array_component(name)?;
            if !component.is_initialized_reference() {
                return Err(VerifyError::VerifyError(
                    "aaload: expected array of references".to_string(),
                ));
            }
            frame.push(component)
        }
        _ => Err(VerifyError::VerifyError(format!(
            "aaload: expected array reference, got {array_type}"
        ))),
    }
}

/// Handles `baload` - load byte/boolean from array.
///
/// # Errors
///
/// Returns an error if the stack types are incorrect.
///
/// # References
///
/// - [JVMS §6.5.baload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.baload)
pub fn handle_baload<C: VerificationContext>(frame: &mut Frame, _context: &C) -> Result<()> {
    let index_type = frame.pop()?;
    if index_type != VerificationType::Integer {
        return Err(VerifyError::VerifyError(format!(
            "baload: expected int index, got {index_type}"
        )));
    }

    let array_type = frame.pop()?;
    // baload works on both byte[] and boolean[]
    verify_byte_or_boolean_array(&array_type, "baload")?;

    frame.push(VerificationType::Integer) // byte/boolean -> int on stack
}

/// Handles `caload` - load char from array.
///
/// # Errors
///
/// Returns an error if the stack types are incorrect.
///
/// # References
///
/// - [JVMS §6.5.caload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.caload)
pub fn handle_caload<C: VerificationContext>(frame: &mut Frame, _context: &C) -> Result<()> {
    let index_type = frame.pop()?;
    if index_type != VerificationType::Integer {
        return Err(VerifyError::VerifyError(format!(
            "caload: expected int index, got {index_type}"
        )));
    }

    let array_type = frame.pop()?;
    verify_array_of(&array_type, &VerificationType::Char, "caload")?;

    // The array has Char components, but the loaded value is Integer on the stack.
    frame.push(VerificationType::Integer)
}

/// Handles `saload` - load short from array.
///
/// # Errors
///
/// Returns an error if the stack types are incorrect.
///
/// # References
///
/// - [JVMS §6.5.saload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.saload)
pub fn handle_saload<C: VerificationContext>(frame: &mut Frame, _context: &C) -> Result<()> {
    let index_type = frame.pop()?;
    if index_type != VerificationType::Integer {
        return Err(VerifyError::VerifyError(format!(
            "saload: expected int index, got {index_type}"
        )));
    }

    let array_type = frame.pop()?;
    verify_array_of(&array_type, &VerificationType::Short, "saload")?;

    // The array has Short components, but the loaded value is Integer on the stack.
    frame.push(VerificationType::Integer)
}

/// Handles `iastore` - store int into array.
///
/// Stack: ..., arrayref, index, value -> ...
///
/// # Errors
///
/// Returns an error if the stack types are incorrect.
///
/// # References
///
/// - [JVMS §6.5.iastore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iastore)
pub fn handle_iastore<C: VerificationContext>(frame: &mut Frame, _context: &C) -> Result<()> {
    let value = frame.pop()?;
    if value != VerificationType::Integer {
        return Err(VerifyError::VerifyError(format!(
            "iastore: expected int value, got {value}"
        )));
    }

    let index = frame.pop()?;
    if index != VerificationType::Integer {
        return Err(VerifyError::VerifyError(format!(
            "iastore: expected int index, got {index}"
        )));
    }

    let array_type = frame.pop()?;
    verify_array_of(&array_type, &VerificationType::Integer, "iastore")
}

/// Handles `lastore` - store long into array.
///
/// # Errors
///
/// Returns an error if the stack types are incorrect.
///
/// # References
///
/// - [JVMS §6.5.lastore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lastore)
pub fn handle_lastore<C: VerificationContext>(frame: &mut Frame, _context: &C) -> Result<()> {
    let value = frame.pop_category2()?;
    if value != VerificationType::Long {
        return Err(VerifyError::VerifyError(format!(
            "lastore: expected long value, got {value}"
        )));
    }

    let index = frame.pop()?;
    if index != VerificationType::Integer {
        return Err(VerifyError::VerifyError(format!(
            "lastore: expected int index, got {index}"
        )));
    }

    let array_type = frame.pop()?;
    verify_array_of(&array_type, &VerificationType::Long, "lastore")
}

/// Handles `fastore` - store float into array.
///
/// # Errors
///
/// Returns an error if the stack types are incorrect.
///
/// # References
///
/// - [JVMS §6.5.fastore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fastore)
pub fn handle_fastore<C: VerificationContext>(frame: &mut Frame, _context: &C) -> Result<()> {
    let value = frame.pop()?;
    if value != VerificationType::Float {
        return Err(VerifyError::VerifyError(format!(
            "fastore: expected float value, got {value}"
        )));
    }

    let index = frame.pop()?;
    if index != VerificationType::Integer {
        return Err(VerifyError::VerifyError(format!(
            "fastore: expected int index, got {index}"
        )));
    }

    let array_type = frame.pop()?;
    verify_array_of(&array_type, &VerificationType::Float, "fastore")
}

/// Handles `dastore` - store double into array.
///
/// # Errors
///
/// Returns an error if the stack types are incorrect.
///
/// # References
///
/// - [JVMS §6.5.dastore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dastore)
pub fn handle_dastore<C: VerificationContext>(frame: &mut Frame, _context: &C) -> Result<()> {
    let value = frame.pop_category2()?;
    if value != VerificationType::Double {
        return Err(VerifyError::VerifyError(format!(
            "dastore: expected double value, got {value}"
        )));
    }

    let index = frame.pop()?;
    if index != VerificationType::Integer {
        return Err(VerifyError::VerifyError(format!(
            "dastore: expected int index, got {index}"
        )));
    }

    let array_type = frame.pop()?;
    verify_array_of(&array_type, &VerificationType::Double, "dastore")
}

/// Handles `aastore` - store reference into array.
///
/// # Errors
///
/// Returns an error if the stack types are incorrect.
///
/// # References
///
/// - [JVMS §6.5.aastore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.aastore)
pub fn handle_aastore<C: VerificationContext>(frame: &mut Frame, _context: &C) -> Result<()> {
    let value = frame.pop()?;
    if !value.is_initialized_reference() {
        return Err(VerifyError::VerifyError(format!(
            "aastore: expected reference value, got {value}"
        )));
    }

    let index = frame.pop()?;
    if index != VerificationType::Integer {
        return Err(VerifyError::VerifyError(format!(
            "aastore: expected int index, got {index}"
        )));
    }

    let array_type = frame.pop()?;
    let array_type = match &array_type {
        VerificationType::Object(name) if name.as_bytes().starts_with(b"[") => {
            VerificationType::from_parsed_field(FieldType::parse_field_descriptor_borrowed(name)?)?
        }
        _ => array_type,
    };

    // Null array is allowed (will throw at runtime)
    if array_type == VerificationType::Null {
        return Ok(());
    }

    // Verify it's an array of references
    match &array_type {
        VerificationType::Array(component) => {
            if !component.is_initialized_reference() {
                return Err(VerifyError::VerifyError(format!(
                    "aastore: expected array of references, got array of {component}"
                )));
            }
            // Component compatibility is checked at runtime by ArrayStoreException.
            Ok(())
        }
        _ => Err(VerifyError::VerifyError(format!(
            "aastore: expected array reference, got {array_type}"
        ))),
    }
}

/// Handles `bastore` - store byte/boolean into array.
///
/// # Errors
///
/// Returns an error if the stack types are incorrect.
///
/// # References
///
/// - [JVMS §6.5.bastore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.bastore)
pub fn handle_bastore<C: VerificationContext>(frame: &mut Frame, _context: &C) -> Result<()> {
    let value = frame.pop()?;
    if value != VerificationType::Integer {
        return Err(VerifyError::VerifyError(format!(
            "bastore: expected int value, got {value}"
        )));
    }

    let index = frame.pop()?;
    if index != VerificationType::Integer {
        return Err(VerifyError::VerifyError(format!(
            "bastore: expected int index, got {index}"
        )));
    }

    let array_type = frame.pop()?;
    verify_byte_or_boolean_array(&array_type, "bastore")
}

/// Handles `castore` - store char into array.
///
/// # Errors
///
/// Returns an error if the stack types are incorrect.
///
/// # References
///
/// - [JVMS §6.5.castore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.castore)
pub fn handle_castore<C: VerificationContext>(frame: &mut Frame, _context: &C) -> Result<()> {
    let value = frame.pop()?;
    if value != VerificationType::Integer {
        return Err(VerifyError::VerifyError(format!(
            "castore: expected int value, got {value}"
        )));
    }

    let index = frame.pop()?;
    if index != VerificationType::Integer {
        return Err(VerifyError::VerifyError(format!(
            "castore: expected int index, got {index}"
        )));
    }

    let array_type = frame.pop()?;
    verify_array_of(&array_type, &VerificationType::Char, "castore")
}

/// Handles `sastore` - store short into array.
///
/// # Errors
///
/// Returns an error if the stack types are incorrect.
///
/// # References
///
/// - [JVMS §6.5.sastore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.sastore)
pub fn handle_sastore<C: VerificationContext>(frame: &mut Frame, _context: &C) -> Result<()> {
    let value = frame.pop()?;
    if value != VerificationType::Integer {
        return Err(VerifyError::VerifyError(format!(
            "sastore: expected int value, got {value}"
        )));
    }

    let index = frame.pop()?;
    if index != VerificationType::Integer {
        return Err(VerifyError::VerifyError(format!(
            "sastore: expected int index, got {index}"
        )));
    }

    let array_type = frame.pop()?;
    verify_array_of(&array_type, &VerificationType::Short, "sastore")
}

/// Verifies that a type is an array of the expected component type.
fn verify_array_of(
    array_type: &VerificationType,
    expected_component: &VerificationType,
    instruction: &str,
) -> Result<()> {
    if *array_type == VerificationType::Null {
        return Ok(()); // Null is allowed (runtime error)
    }

    match array_type {
        VerificationType::Array(component) => {
            if component.as_ref() != expected_component {
                return Err(VerifyError::VerifyError(format!(
                    "{instruction}: expected array of {expected_component}, got array of {component}"
                )));
            }
            Ok(())
        }
        _ => Err(VerifyError::VerifyError(format!(
            "{instruction}: expected array reference, got {array_type}"
        ))),
    }
}

/// Verifies that a type is a byte[] or boolean[] array.
fn verify_byte_or_boolean_array(array_type: &VerificationType, instruction: &str) -> Result<()> {
    if *array_type == VerificationType::Null {
        return Ok(());
    }

    match array_type {
        VerificationType::Array(component) => {
            // Byte and Boolean remain distinct array components; both support baload/bastore.
            if !matches!(
                **component,
                VerificationType::Byte | VerificationType::Boolean
            ) {
                return Err(VerifyError::VerifyError(format!(
                    "{instruction}: expected byte[] or boolean[], got array of {component}"
                )));
            }
            Ok(())
        }
        _ => Err(VerifyError::VerifyError(format!(
            "{instruction}: expected array reference, got {array_type}"
        ))),
    }
}

/// Parses the component type from an array descriptor.
pub(super) fn parse_array_component(descriptor: &JavaStr) -> Result<VerificationType> {
    match FieldType::parse_field_descriptor_borrowed(descriptor) {
        Ok(mut parsed) if parsed.dimensions > 0 => {
            parsed.dimensions -= 1;
            VerificationType::from_parsed_field(parsed)
        }
        _ => Err(VerifyError::VerifyError(format!(
            "Invalid array descriptor: {descriptor}"
        ))),
    }
}
