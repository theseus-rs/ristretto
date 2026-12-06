//! # Load and Store Instruction Handlers
//!
//! Handles verification of local variable load and store instructions:
//! - `iload`, `lload`, `fload`, `dload`, `aload` and their variants
//! - `istore`, `lstore`, `fstore`, `dstore`, `astore` and their variants
//! - Array load/store: `iaload`, `laload`, `aaload`, `iastore`, etc.
//!
//! # References
//!
//! - [JVMS §6.5 - Instructions](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-6.html#jvms-6.5)

use crate::attributes::Instruction;
use crate::verifiers::bytecode::frame::Frame;
use crate::verifiers::context::VerificationContext;
use crate::verifiers::error::Result;

mod array;
mod local;
#[cfg(test)]
mod tests;

pub use array::{
    handle_aaload, handle_aastore, handle_baload, handle_bastore, handle_caload, handle_castore,
    handle_daload, handle_dastore, handle_faload, handle_fastore, handle_iaload, handle_iastore,
    handle_laload, handle_lastore, handle_saload, handle_sastore,
};
pub use local::{
    handle_aload, handle_astore, handle_dload, handle_dstore, handle_fload, handle_fstore,
    handle_iload, handle_istore, handle_lload, handle_lstore,
};

/// Dispatches load/store instructions to their handlers.
///
/// # Errors
///
/// Returns an error if the instruction verification fails.
pub fn dispatch_load_store<C: VerificationContext>(
    instruction: &Instruction,
    frame: &mut Frame,
    context: &C,
) -> Result<bool> {
    match instruction {
        // Integer loads
        Instruction::Iload(idx) => handle_iload(frame, u16::from(*idx))?,
        Instruction::Iload_w(idx) => handle_iload(frame, *idx)?,
        Instruction::Iload_0 => handle_iload(frame, 0)?,
        Instruction::Iload_1 => handle_iload(frame, 1)?,
        Instruction::Iload_2 => handle_iload(frame, 2)?,
        Instruction::Iload_3 => handle_iload(frame, 3)?,

        // Long loads
        Instruction::Lload(idx) => handle_lload(frame, u16::from(*idx))?,
        Instruction::Lload_w(idx) => handle_lload(frame, *idx)?,
        Instruction::Lload_0 => handle_lload(frame, 0)?,
        Instruction::Lload_1 => handle_lload(frame, 1)?,
        Instruction::Lload_2 => handle_lload(frame, 2)?,
        Instruction::Lload_3 => handle_lload(frame, 3)?,

        // Float loads
        Instruction::Fload(idx) => handle_fload(frame, u16::from(*idx))?,
        Instruction::Fload_w(idx) => handle_fload(frame, *idx)?,
        Instruction::Fload_0 => handle_fload(frame, 0)?,
        Instruction::Fload_1 => handle_fload(frame, 1)?,
        Instruction::Fload_2 => handle_fload(frame, 2)?,
        Instruction::Fload_3 => handle_fload(frame, 3)?,

        // Double loads
        Instruction::Dload(idx) => handle_dload(frame, u16::from(*idx))?,
        Instruction::Dload_w(idx) => handle_dload(frame, *idx)?,
        Instruction::Dload_0 => handle_dload(frame, 0)?,
        Instruction::Dload_1 => handle_dload(frame, 1)?,
        Instruction::Dload_2 => handle_dload(frame, 2)?,
        Instruction::Dload_3 => handle_dload(frame, 3)?,

        // Reference loads
        Instruction::Aload(idx) => handle_aload(frame, u16::from(*idx))?,
        Instruction::Aload_w(idx) => handle_aload(frame, *idx)?,
        Instruction::Aload_0 => handle_aload(frame, 0)?,
        Instruction::Aload_1 => handle_aload(frame, 1)?,
        Instruction::Aload_2 => handle_aload(frame, 2)?,
        Instruction::Aload_3 => handle_aload(frame, 3)?,

        // Integer stores
        Instruction::Istore(idx) => handle_istore(frame, u16::from(*idx))?,
        Instruction::Istore_w(idx) => handle_istore(frame, *idx)?,
        Instruction::Istore_0 => handle_istore(frame, 0)?,
        Instruction::Istore_1 => handle_istore(frame, 1)?,
        Instruction::Istore_2 => handle_istore(frame, 2)?,
        Instruction::Istore_3 => handle_istore(frame, 3)?,

        // Long stores
        Instruction::Lstore(idx) => handle_lstore(frame, u16::from(*idx))?,
        Instruction::Lstore_w(idx) => handle_lstore(frame, *idx)?,
        Instruction::Lstore_0 => handle_lstore(frame, 0)?,
        Instruction::Lstore_1 => handle_lstore(frame, 1)?,
        Instruction::Lstore_2 => handle_lstore(frame, 2)?,
        Instruction::Lstore_3 => handle_lstore(frame, 3)?,

        // Float stores
        Instruction::Fstore(idx) => handle_fstore(frame, u16::from(*idx))?,
        Instruction::Fstore_w(idx) => handle_fstore(frame, *idx)?,
        Instruction::Fstore_0 => handle_fstore(frame, 0)?,
        Instruction::Fstore_1 => handle_fstore(frame, 1)?,
        Instruction::Fstore_2 => handle_fstore(frame, 2)?,
        Instruction::Fstore_3 => handle_fstore(frame, 3)?,

        // Double stores
        Instruction::Dstore(idx) => handle_dstore(frame, u16::from(*idx))?,
        Instruction::Dstore_w(idx) => handle_dstore(frame, *idx)?,
        Instruction::Dstore_0 => handle_dstore(frame, 0)?,
        Instruction::Dstore_1 => handle_dstore(frame, 1)?,
        Instruction::Dstore_2 => handle_dstore(frame, 2)?,
        Instruction::Dstore_3 => handle_dstore(frame, 3)?,

        // Reference stores
        Instruction::Astore(idx) => handle_astore(frame, u16::from(*idx))?,
        Instruction::Astore_w(idx) => handle_astore(frame, *idx)?,
        Instruction::Astore_0 => handle_astore(frame, 0)?,
        Instruction::Astore_1 => handle_astore(frame, 1)?,
        Instruction::Astore_2 => handle_astore(frame, 2)?,
        Instruction::Astore_3 => handle_astore(frame, 3)?,

        // Array loads
        Instruction::Iaload => handle_iaload(frame, context)?,
        Instruction::Laload => handle_laload(frame, context)?,
        Instruction::Faload => handle_faload(frame, context)?,
        Instruction::Daload => handle_daload(frame, context)?,
        Instruction::Aaload => handle_aaload(frame, context)?,
        Instruction::Baload => handle_baload(frame, context)?,
        Instruction::Caload => handle_caload(frame, context)?,
        Instruction::Saload => handle_saload(frame, context)?,

        // Array stores
        Instruction::Iastore => handle_iastore(frame, context)?,
        Instruction::Lastore => handle_lastore(frame, context)?,
        Instruction::Fastore => handle_fastore(frame, context)?,
        Instruction::Dastore => handle_dastore(frame, context)?,
        Instruction::Aastore => handle_aastore(frame, context)?,
        Instruction::Bastore => handle_bastore(frame, context)?,
        Instruction::Castore => handle_castore(frame, context)?,
        Instruction::Sastore => handle_sastore(frame, context)?,

        // Not a load/store instruction
        _ => return Ok(false),
    }

    Ok(true)
}
