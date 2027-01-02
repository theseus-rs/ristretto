//! Error handling for the Ristretto JIT compiler.
//!
//! This module provides the error type system for the Ristretto JIT compiler, covering errors that
//! can occur during class-file analysis, Cranelift IR lowering, and native module finalization.

use ristretto_classfile::attributes::Instruction;

/// Ristretto JIT result type.
///
/// This is a type alias for [`core::result::Result`] with the error type defaulting to [`Error`].
pub type Result<T, E = Error> = core::result::Result<T, E>;

/// Errors that can occur during JIT compilation.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// An error occurred while inspecting a class file.
    #[error(transparent)]
    ClassFileError(#[from] ristretto_classfile::Error),
    /// A compilation error occurred while generating native or WebAssembly code.
    #[cfg(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux"),
        all(
            target_endian = "little",
            target_pointer_width = "64",
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_os = "dragonfly",
                target_os = "solaris"
            ))
        )
    ))]
    #[error(transparent)]
    CodegenError(#[from] cranelift::codegen::CodegenError),
    /// Internal compiler error.
    #[error("Internal error: {0}")]
    InternalError(String),
    /// Invalid block address.
    #[error("Invalid block address: {0}")]
    InvalidBlockAddress(usize),
    /// Invalid constant pool entry type.
    #[error("Invalid constant; expected {expected}, found {actual}")]
    InvalidConstant { expected: String, actual: String },
    /// Invalid constant pool index.
    #[error("Invalid constant index: {0}")]
    InvalidConstantIndex(u16),
    /// Invalid local variable index.
    #[error("Invalid local variable index: {0}")]
    InvalidLocalVariableIndex(usize),
    /// A Cranelift module error occurred.
    #[cfg(all(
        not(target_family = "wasm"),
        target_endian = "little",
        target_pointer_width = "64",
        not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_os = "dragonfly",
            target_os = "solaris"
        ))
    ))]
    #[error(transparent)]
    ModuleError(#[from] cranelift::module::ModuleError),
    /// An error occurred while converting an integer width.
    #[error(transparent)]
    TryFromIntError(#[from] std::num::TryFromIntError),
    /// The instruction is not supported by the JIT compiler.
    #[error("Unsupported instruction: {0}")]
    UnsupportedInstruction(Instruction),
    /// The JIT compiler does not support the given method.
    #[error("Unsupported method: {0}")]
    UnsupportedMethod(String),
    /// The target Instruction Set Architecture (ISA) is not supported.
    #[error("Unsupported target ISA: {0}")]
    UnsupportedTargetISA(&'static str),
    /// JIT compilation is not supported for the type.
    #[error("Unsupported type: {0}")]
    UnsupportedType(String),
}
