//! # JVM Instruction Module
//!
//! This module provides implementations of Java Virtual Machine (JVM) bytecode instructions for the
//! Ristretto JIT compiler.
//!
//! ## Instruction Categories
//!
//! * `array` - Array manipulation instructions (e.g., `aaload`, `aastore`)
//! * `branch` - Branching and control flow instructions (e.g., `if_icmpeq`, `goto`)
//! * `byte` - Byte manipulation instructions
//! * `char` - Character manipulation instructions
//! * `convert` - Type conversion instructions (e.g., `i2l`, `f2d`)
//! * `debug` - Debugging-related instructions
//! * `double` - Double-precision floating point instructions
//! * `exception` - Exception handling instructions (e.g., `athrow`)
//! * `field` - Field access instructions (e.g., `getfield`, `putfield`)
//! * `float` - Floating point instructions
//! * `integer` - Integer arithmetic and logic instructions
//! * `invoke` - Method invocation instructions (e.g., `invokevirtual`, `invokespecial`)
//! * `invokedynamic` - Dynamic method invocation instructions
//! * `ldc` - Constant loading instructions
//! * `long` - Long integer instructions
//! * `monitor` - Monitor-related instructions for synchronization
//! * `nop` - No-operation instruction
//! * `object` - Object manipulation instructions
//! * `push` - Stack value pushing instructions
//! * `short` - Short integer instructions
//! * `stack` - Stack manipulation instructions (e.g., `dup`, `swap`)
//! * `static` - Static field instructions
//! * `wide` - Wide instruction prefix for accessing local variables with wider indices

use crate::Error::InternalError;
use crate::{JitValue, Result};
use ahash::AHashMap;
use cranelift::codegen::ir::{Block, Inst, MemFlagsData, Value};
use cranelift::frontend::FunctionBuilder;
use cranelift::prelude::{InstBuilder, types};
use ristretto_classfile::attributes::ExceptionTableEntry;

/// Bundles the context required to emit a branch to an exception handler (or propagate) when a
/// runtime helper sets a pending exception. Constructed by the compiler main loop and passed to
/// every instruction emitter that can throw.
#[derive(Copy, Clone)]
pub(crate) struct ThrowContext<'a> {
    /// The shared exception return block that writes `NONE` to the return pointer and returns.
    pub exception_block: Block,
    /// Map from program counter to block, used to look up handler blocks.
    pub blocks: &'a AHashMap<usize, Block>,
    /// The method's exception table (logical PC indices).
    pub exception_table: &'a [ExceptionTableEntry],
    /// The program counter of the instruction currently being emitted.
    pub program_counter: usize,
    /// Typed handler matching can suspend separately from the throwing instruction.
    pub continuation: Option<(
        &'a crate::compiler::continuation::Continuation,
        Value,
        cranelift::codegen::ir::StackSlot,
    )>,
}

fn single_inst_result(function_builder: &FunctionBuilder<'_>, instruction: Inst) -> Result<Value> {
    function_builder
        .inst_results(instruction)
        .first()
        .copied()
        .ok_or_else(|| InternalError("Cranelift instruction did not produce a result".to_string()))
}

fn emit_value_return(
    builder: &mut FunctionBuilder<'_>,
    return_pointer: Value,
    tag: i8,
    value: Value,
) -> Result<()> {
    let discriminant = builder.ins().iconst(types::I8, i64::from(tag));
    builder.ins().store(
        MemFlagsData::new(),
        discriminant,
        return_pointer,
        i32::try_from(JitValue::DISCRIMINANT_OFFSET)?,
    );
    builder.ins().store(
        MemFlagsData::new(),
        value,
        return_pointer,
        i32::try_from(JitValue::VALUE_OFFSET)?,
    );
    builder.ins().return_(&[]);
    Ok(())
}

mod allocation;
mod array;
mod branch;
mod convert;
mod debug;
mod double;
mod exception;
mod field;
mod float;
mod integer;
mod invoke;
mod invokedynamic;
mod invokeinterface;
mod invokespecial;
mod invokestatic;
mod invokevirtual;
mod ldc;
mod long;
mod monitor;
mod nop;
mod object;
mod push;
mod reference;
mod stack;
mod r#static;
mod wide;

pub(crate) use allocation::*;
pub(crate) use array::*;
pub(crate) use branch::*;
pub(crate) use convert::*;
pub(crate) use debug::*;
pub(crate) use double::*;
pub(crate) use exception::*;
pub(crate) use field::*;
pub(crate) use float::*;
pub(crate) use integer::*;
pub(crate) use invoke::*;
// pub(crate) use invokedynamic::*;
pub(crate) use ldc::*;
pub(crate) use long::*;
pub(crate) use monitor::*;
pub(crate) use nop::*;
pub(crate) use object::*;
pub(crate) use push::*;
pub(crate) use reference::*;
pub(crate) use stack::*;
pub(crate) use r#static::*;
pub(crate) use wide::*;

/// Constants for trap internal errors
pub(crate) const TRAP_INTERNAL_ERROR: u8 = 127;

/// Emits an `iconst` for the current `program_counter` (BCI) used as the leading `bci`
/// argument of every throwing runtime helper. Capped at `i32::MAX` because BCIs are
/// JVMS bounded to 16-bit method offsets.
pub(crate) fn emit_bci(
    function_builder: &mut FunctionBuilder<'_>,
    throw_context: &ThrowContext<'_>,
) -> Value {
    function_builder.ins().iconst(
        types::I32,
        i64::try_from(throw_context.program_counter).unwrap_or_else(|_| i64::from(i32::MAX)),
    )
}
