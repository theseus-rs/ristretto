use crate::verifiers::bytecode::frame::Frame;
use crate::verifiers::bytecode::type_system::VerificationType;
use crate::verifiers::error::{Result, VerifyError};

/// Handles integer load instructions.
///
/// Loads an `int` from a local variable onto the stack.
///
/// # Errors
///
/// Returns an error if the local variable is not an `int` or index is out of bounds.
///
/// # References
///
/// - [JVMS §6.5.iload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.iload)
pub fn handle_iload(frame: &mut Frame, index: u16) -> Result<()> {
    let ty = frame.get_local(index)?;
    if *ty != VerificationType::Integer {
        return Err(VerifyError::VerifyError(format!(
            "iload: expected int at local {index}, got {ty}"
        )));
    }
    frame.push(VerificationType::Integer)
}

/// Handles long load instructions.
///
/// Loads a `long` from local variables onto the stack.
///
/// # Errors
///
/// Returns an error if the local variable type is incorrect.
///
/// # References
///
/// - [JVMS §6.5.lload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lload)
pub fn handle_lload(frame: &mut Frame, index: u16) -> Result<()> {
    let ty = frame.get_local_category2(index)?;
    if *ty != VerificationType::Long {
        return Err(VerifyError::VerifyError(format!(
            "lload: expected long at local {index}, got {ty}"
        )));
    }
    frame.push_category2(VerificationType::Long)
}

/// Handles float load instructions.
///
/// # Errors
///
/// Returns an error if the local variable type is incorrect.
///
/// # References
///
/// - [JVMS §6.5.fload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fload)
pub fn handle_fload(frame: &mut Frame, index: u16) -> Result<()> {
    let ty = frame.get_local(index)?;
    if *ty != VerificationType::Float {
        return Err(VerifyError::VerifyError(format!(
            "fload: expected float at local {index}, got {ty}"
        )));
    }
    frame.push(VerificationType::Float)
}

/// Handles double load instructions.
///
/// # Errors
///
/// Returns an error if the local variable type is incorrect.
///
/// # References
///
/// - [JVMS §6.5.dload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dload)
pub fn handle_dload(frame: &mut Frame, index: u16) -> Result<()> {
    let ty = frame.get_local_category2(index)?;
    if *ty != VerificationType::Double {
        return Err(VerifyError::VerifyError(format!(
            "dload: expected double at local {index}, got {ty}"
        )));
    }
    frame.push_category2(VerificationType::Double)
}

/// Handles reference load instructions.
///
/// Loads a reference from a local variable onto the stack.
///
/// # Errors
///
/// Returns an error if the local variable is not a reference type.
///
/// # References
///
/// - [JVMS §6.5.aload](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.aload)
pub fn handle_aload(frame: &mut Frame, index: u16) -> Result<()> {
    let ty = frame.get_local(index)?.clone();
    if !ty.is_reference() {
        return Err(VerifyError::VerifyError(format!(
            "aload: expected reference at local {index}, got {ty}"
        )));
    }
    frame.push(ty)
}

/// Handles integer store instructions.
///
/// # Errors
///
/// Returns an error if the stack value is not an `int`.
///
/// # References
///
/// - [JVMS §6.5.istore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.istore)
pub fn handle_istore(frame: &mut Frame, index: u16) -> Result<()> {
    let ty = frame.pop()?;
    if ty != VerificationType::Integer {
        return Err(VerifyError::VerifyError(format!(
            "istore: expected int on stack, got {ty}"
        )));
    }
    frame.set_local(index, VerificationType::Integer)
}

/// Handles long store instructions.
///
/// # Errors
///
/// Returns an error if the stack value is not a `long`.
///
/// # References
///
/// - [JVMS §6.5.lstore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.lstore)
pub fn handle_lstore(frame: &mut Frame, index: u16) -> Result<()> {
    let ty = frame.pop_category2()?;
    if ty != VerificationType::Long {
        return Err(VerifyError::VerifyError(format!(
            "lstore: expected long on stack, got {ty}"
        )));
    }
    frame.set_local_category2(index, VerificationType::Long)
}

/// Handles float store instructions.
///
/// # Errors
///
/// Returns an error if the stack value is not a `float`.
///
/// # References
///
/// - [JVMS §6.5.fstore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.fstore)
pub fn handle_fstore(frame: &mut Frame, index: u16) -> Result<()> {
    let ty = frame.pop()?;
    if ty != VerificationType::Float {
        return Err(VerifyError::VerifyError(format!(
            "fstore: expected float on stack, got {ty}"
        )));
    }
    frame.set_local(index, VerificationType::Float)
}

/// Handles double store instructions.
///
/// # Errors
///
/// Returns an error if the stack value is not a `double`.
///
/// # References
///
/// - [JVMS §6.5.dstore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.dstore)
pub fn handle_dstore(frame: &mut Frame, index: u16) -> Result<()> {
    let ty = frame.pop_category2()?;
    if ty != VerificationType::Double {
        return Err(VerifyError::VerifyError(format!(
            "dstore: expected double on stack, got {ty}"
        )));
    }
    frame.set_local_category2(index, VerificationType::Double)
}

/// Handles reference store instructions.
///
/// # Errors
///
/// Returns an error if the stack value is not a reference type.
///
/// # References
///
/// - [JVMS §6.5.astore](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5.astore)
pub fn handle_astore(frame: &mut Frame, index: u16) -> Result<()> {
    let ty = frame.pop()?;
    if !ty.is_reference() && !matches!(ty, VerificationType::ReturnAddress(_)) {
        return Err(VerifyError::VerifyError(format!(
            "astore: expected reference on stack, got {ty}"
        )));
    }
    frame.set_local(index, ty)
}
