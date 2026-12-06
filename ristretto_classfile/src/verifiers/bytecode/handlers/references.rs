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

use crate::verifiers::bytecode::type_system::VerificationType;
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
pub use fields::{handle_getfield, handle_getstatic, handle_putfield, handle_putstatic};
pub use invoke::{handle_invoke, handle_invokedynamic, handle_invokespecial};
pub use resolver::ConstantPoolResolver;

/// Parses a type descriptor into a `VerificationType`.
fn parse_type_descriptor(descriptor: &JavaStr) -> Result<VerificationType> {
    let field_type = FieldType::parse_java_str(descriptor)
        .map_err(|e| VerifyError::ClassFormatError(e.to_string()))?;
    Ok(VerificationType::from_field_type(&field_type))
}
