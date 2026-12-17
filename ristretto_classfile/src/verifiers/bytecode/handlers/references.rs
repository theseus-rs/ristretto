//! # Reference Instruction Handlers
//!
//! Handles verification of reference-related instructions:
//! - Object creation: `new`, `newarray`, `anewarray`, `multianewarray`
//! - Field access: `getfield`, `putfield`, `getstatic`, `putstatic`
//! - Method invocation: `invokevirtual`, `invokespecial`, `invokestatic`, `invokeinterface`, `invokedynamic`
//! - Type checks: `checkcast`, `instanceof`
//! - Array operations: `arraylength`
//!
//! # References
//!
//! - [JVMS §6.5 - Instructions](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5)

use crate::verifiers::bytecode::type_system::{ClassName, VerificationType};
use crate::verifiers::error::{Result, VerifyError};
use crate::{FieldType, JavaStr};

mod creation_and_types;
mod fields;
mod invoke;
mod resolver;
#[cfg(test)]
mod tests;

pub use creation_and_types::{
    handle_anewarray, handle_arraylength, handle_checkcast, handle_instanceof,
    handle_multianewarray, handle_new, handle_newarray,
};
pub(crate) use creation_and_types::{
    handle_anewarray_with, handle_checkcast_with, handle_multianewarray_with,
};
pub use fields::{handle_getfield, handle_getstatic, handle_putfield, handle_putstatic};
pub(crate) use fields::{handle_getfield_with, handle_getstatic_with};
pub use invoke::{handle_invoke, handle_invokedynamic, handle_invokespecial};
pub(crate) use invoke::{handle_invoke_with, handle_invokedynamic_with, handle_invokespecial_with};
pub use resolver::ConstantPoolResolver;

/// Parses a type descriptor into a `VerificationType` using `intern` for object class names.
pub(crate) fn parse_type_descriptor_with<'a>(
    descriptor: &'a JavaStr,
    intern: &mut impl FnMut(&'a JavaStr) -> ClassName,
) -> Result<VerificationType> {
    let parsed = FieldType::parse_field_descriptor_borrowed(descriptor)
        .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;
    VerificationType::from_parsed_field_with(parsed, intern)
}

/// Parses a type descriptor into a `VerificationType`.
#[cfg(test)]
fn parse_type_descriptor(descriptor: &JavaStr) -> Result<VerificationType> {
    parse_type_descriptor_with(descriptor, &mut ClassName::from_java_str)
}
