//! # JVM Instruction Module
//!
//! Lowering helpers for scalar, stack, branch, conversion, field-descriptor, and call-signature
//! JVM bytecode operations shared by `FastCompiler`.

mod branch;
mod convert;
mod debug;
mod double;
mod field;
mod float;
mod integer;
mod invoke;
mod long;
mod nop;
mod push;
mod reference;
mod stack;
mod wide;

pub(crate) use branch::*;
pub(crate) use convert::*;
pub(crate) use debug::*;
pub(crate) use double::*;
pub(crate) use field::*;
pub(crate) use float::*;
pub(crate) use integer::*;
pub(crate) use invoke::*;
pub(crate) use long::*;
pub(crate) use nop::*;
pub(crate) use push::*;
pub(crate) use reference::*;
pub(crate) use stack::*;
pub(crate) use wide::*;
