//! Cranelift CLIF-to-`PowerPC64` Big-Endian (Power ISA 2.02 + VMX/AltiVec) backend for
//! [`FastCompiler`](super::FastCompiler).
//!
//! Mirrors `wasm_backend`: consumes unmodified `cranelift` 0.139.1 CLIF and runs
//! Cranelift's target-independent mid-end optimization pipeline (CFG/domtree, unreachable code
//! elimination, constant phi removal, `egraph` GVN/LICM/DCE/folding, and `optimize_shared_clif`),
//! then lowers CLIF to `PowerPC64` virtual IR (`lower`), allocates registers across 32 GPRs /
//! 32 FPRs / 32 VMX VRs with [`regalloc2`], schedules straight-line runs for Cell Broadband Engine
//! PPE's 2-wide in-order pipeline (`schedule`), and emits strict Power ISA 2.02 + VMX big-endian
//! machine code (`emit`, `encode`) supporting both:
//!
//! - `ELFv1` (`powerpc64-unknown-linux-gnu` — 24-byte OPD function descriptors + TOC `r2`)
//! - `ELFv2` (`powerpc64-unknown-linux-musl` — direct entry points via `r12`)

pub(crate) mod compile;
pub(crate) mod emit;
pub(crate) mod encode;
pub(crate) mod lower;
pub(crate) mod regs;
pub(crate) mod schedule;
#[cfg(all(test, not(target_family = "wasm")))]
mod tests;
pub(crate) mod vcode;

pub use compile::{
    CompiledPpc64Code, Ppc64Abi, Ppc64BeTarget, Ppc64Reloc, Ppc64RelocKind, compile_clif_to_ppc64,
    optimize_clif,
};
pub use encode::is_strict_isa_202_or_vmx;
pub use schedule::{PpeFuncStats, PpeUnit, analyze_ppe_machine_code};
