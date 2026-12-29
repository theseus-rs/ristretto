use std::sync::Arc;

use super::parse_type_descriptor_with;
use crate::JavaStr;
use crate::attributes::ArrayType;
use crate::verifiers::bytecode::frame::Frame;
use crate::verifiers::bytecode::type_system::{ClassName, VerificationType};
use crate::verifiers::error::{Result, VerifyError};

/// Handles `new` - create new object.
///
/// Stack: ... -> ..., objectref
///
/// # Errors
///
/// Returns an error if stack overflow occurs.
///
/// # References
///
/// - [JVMS §6.5.new](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.new)
pub fn handle_new(frame: &mut Frame, offset: u16, class_name: &JavaStr) -> Result<()> {
    if class_name.as_bytes().starts_with(b"[") {
        return Err(VerifyError::VerifyError(
            "new cannot allocate an array".to_string(),
        ));
    }
    // Push an uninitialized reference
    let receiver = VerificationType::Uninitialized(offset);
    if frame.stack.contains(&receiver) {
        return Err(VerifyError::VerifyError(
            "new cannot reuse an allocation with a live operand stack alias".to_string(),
        ));
    }
    for local in &mut frame.locals {
        if *local == receiver {
            *local = VerificationType::Top;
        }
    }
    frame.push(receiver)
}

/// Handles `newarray` - create new primitive array.
///
/// Stack: ..., count -> ..., arrayref
///
/// # Errors
///
/// Returns an error if the count is not an `int`.
///
/// # References
///
/// - [JVMS §6.5.newarray](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.newarray)
pub fn handle_newarray(frame: &mut Frame, atype: &ArrayType) -> Result<()> {
    // Pop count (must be int)
    let count = frame.pop()?;
    if count != VerificationType::Integer {
        return Err(VerifyError::VerifyError(format!(
            "newarray: expected int count, got {count}"
        )));
    }

    // Preserve the exact primitive component type, including boolean, byte, char, and short.
    let component = match atype {
        ArrayType::Boolean => VerificationType::Boolean,
        ArrayType::Byte => VerificationType::Byte,
        ArrayType::Char => VerificationType::Char,
        ArrayType::Short => VerificationType::Short,
        ArrayType::Int => VerificationType::Integer,
        ArrayType::Float => VerificationType::Float,
        ArrayType::Long => VerificationType::Long,
        ArrayType::Double => VerificationType::Double,
    };

    frame.push(VerificationType::primitive_array(component))
}

/// Handles `anewarray` - create new reference array.
///
/// Stack: ..., count -> ..., arrayref
///
/// # Errors
///
/// Returns an error if the count is not an `int`.
///
/// # References
///
/// - [JVMS §6.5.anewarray](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.anewarray)
pub fn handle_anewarray(frame: &mut Frame, class_name: &JavaStr) -> Result<()> {
    handle_anewarray_with(frame, class_name, &mut ClassName::from_java_str)
}

/// Handles `anewarray` using `intern` to cache component class names.
pub(crate) fn handle_anewarray_with<'a>(
    frame: &mut Frame,
    class_name: &'a JavaStr,
    intern: &mut impl FnMut(&'a JavaStr) -> ClassName,
) -> Result<()> {
    if class_name
        .as_bytes()
        .iter()
        .copied()
        .take_while(|&b| b == b'[')
        .count()
        >= 255
    {
        return Err(VerifyError::VerifyError(
            "anewarray exceeds 255 dimensions".to_string(),
        ));
    }
    let count = frame.pop()?;
    if count != VerificationType::Integer {
        return Err(VerifyError::VerifyError(format!(
            "anewarray: expected int count, got {count}"
        )));
    }

    // The component type is the referenced class
    let component = if class_name.as_bytes().starts_with(b"[") {
        // Creating an array of arrays
        parse_type_descriptor_with(class_name, intern)?
    } else {
        VerificationType::Object(intern(class_name))
    };

    frame.push(VerificationType::Array(Arc::new(component)))
}

/// Handles `multianewarray` - create new multidimensional array.
///
/// Stack: ..., count1, [count2, ...] -> ..., arrayref
///
/// # Errors
///
/// Returns an error if the counts are not integers.
///
/// # References
///
/// - [JVMS §6.5.multianewarray](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.multianewarray)
pub fn handle_multianewarray(
    frame: &mut Frame,
    class_name: &JavaStr,
    dimensions: u8,
) -> Result<()> {
    handle_multianewarray_with(frame, class_name, dimensions, &mut ClassName::from_java_str)
}

/// Handles `multianewarray` using `intern` to cache element class names.
pub(crate) fn handle_multianewarray_with<'a>(
    frame: &mut Frame,
    class_name: &'a JavaStr,
    dimensions: u8,
    intern: &mut impl FnMut(&'a JavaStr) -> ClassName,
) -> Result<()> {
    if dimensions == 0
        || usize::from(dimensions)
            > class_name
                .as_bytes()
                .iter()
                .copied()
                .take_while(|&b| b == b'[')
                .count()
    {
        return Err(VerifyError::VerifyError(
            "Invalid multianewarray dimensions".to_string(),
        ));
    }
    // Pop 'dimensions' int values
    for _ in 0..dimensions {
        let count = frame.pop()?;
        if count != VerificationType::Integer {
            return Err(VerifyError::VerifyError(format!(
                "multianewarray: expected int count, got {count}"
            )));
        }
    }

    // Parse the array type
    let array_type = parse_type_descriptor_with(class_name, intern)?;
    frame.push(array_type)
}

/// Handles `checkcast` - check object type.
///
/// Stack: ..., objectref -> ..., objectref
///
/// # Errors
///
/// Returns an error if the operand is not a reference type.
///
/// # References
///
/// - [JVMS §6.5.checkcast](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.checkcast)
pub fn handle_checkcast(frame: &mut Frame, class_name: &JavaStr) -> Result<()> {
    handle_checkcast_with(frame, class_name, &mut ClassName::from_java_str)
}

/// Handles `checkcast` using `intern` to cache target class names.
pub(crate) fn handle_checkcast_with<'a>(
    frame: &mut Frame,
    class_name: &'a JavaStr,
    intern: &mut impl FnMut(&'a JavaStr) -> ClassName,
) -> Result<()> {
    let objectref = frame.pop()?;

    // Must be a reference type
    if !objectref.is_initialized_reference() {
        return Err(VerifyError::VerifyError(format!(
            "checkcast: expected reference, got {objectref}"
        )));
    }

    // Push the cast type (the reference is now known to be this type or null)
    let cast_type = if class_name.as_bytes().starts_with(b"[") {
        parse_type_descriptor_with(class_name, intern)?
    } else {
        VerificationType::Object(intern(class_name))
    };

    frame.push(cast_type)
}

/// Handles `instanceof` - check object type.
///
/// Stack: ..., objectref -> ..., result (int)
///
/// # Errors
///
/// Returns an error if the operand is not a reference type.
///
/// # References
///
/// - [JVMS §6.5.instanceof](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.instanceof)
pub fn handle_instanceof(frame: &mut Frame) -> Result<()> {
    let objectref = frame.pop()?;

    if !objectref.is_initialized_reference() {
        return Err(VerifyError::VerifyError(format!(
            "instanceof: expected reference, got {objectref}"
        )));
    }

    // Result is int (0 or 1)
    frame.push(VerificationType::Integer)
}

/// Handles `arraylength` - get array length.
///
/// Stack: ..., arrayref -> ..., length (int)
///
/// # Errors
///
/// Returns an error if the operand is not an array type.
///
/// # References
///
/// - [JVMS §6.5.arraylength](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.arraylength)
pub fn handle_arraylength(frame: &mut Frame) -> Result<()> {
    let arrayref = frame.pop()?;

    // Must be an array type or null
    if !matches!(
        arrayref,
        VerificationType::Array(_) | VerificationType::Null
    ) {
        // Also accept Object that looks like an array (legacy representation)
        if let VerificationType::Object(name) = &arrayref {
            if name.as_bytes().first() != Some(&b'[') {
                return Err(VerifyError::VerifyError(format!(
                    "arraylength: expected array, got {arrayref}"
                )));
            }
        } else {
            return Err(VerifyError::VerifyError(format!(
                "arraylength: expected array, got {arrayref}"
            )));
        }
    }

    frame.push(VerificationType::Integer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::JavaStr;

    #[test]
    fn rejects_array_new_excessive_anewarray_and_invalid_multianewarray() {
        let mut frame = Frame::new(2, 4);
        assert!(handle_new(&mut frame, 0, &JavaStr::cow_from_str("[I")).is_err());

        frame.push(VerificationType::Integer).unwrap();
        let dims_255 = format!("{}I", "[".repeat(255));
        assert!(handle_anewarray(&mut frame, &JavaStr::cow_from_str(&dims_255)).is_err());

        assert!(handle_multianewarray(&mut frame, &JavaStr::cow_from_str("[[I"), 0).is_err());
        assert!(handle_multianewarray(&mut frame, &JavaStr::cow_from_str("[[I"), 3).is_err());
    }
}
