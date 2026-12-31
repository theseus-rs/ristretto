//! `PlayStation` 2 Linux (`mipsel-unknown-linux-musl` / R5900 Emotion Engine) MIPS32 O32
//! little-endian native JIT backend.
//!
//! Translates Cranelift CLIF IR produced by [`FastCompiler`](super::FastCompiler) into strict
//! R5900-legal MIPS II/III O32 little-endian machine code (pure soft-float, zero COP1/FPU
//! emission, coherent 64-bit `portable_atomic::AtomicU64` helpers, R5900 dual-issue scheduling,
//! branch delay-slot filling, and short-loop errata mitigation).

mod compile;
mod emit;
pub(crate) mod encode;
mod lower;
pub(crate) mod regs;
pub mod schedule;
pub mod softfloat;
#[cfg(test)]
mod tests;
mod vcode;

pub use compile::{
    CompiledMipsCode, Mips32Target, MipsReloc, MipsRelocKind, compile_clif_to_mips, optimize_clif,
};
pub use encode::is_strict_r5900_insn;
pub use schedule::{EeFuncStats, EeUnit, analyze_ee_machine_code};
pub use softfloat::MipsBuiltin;
