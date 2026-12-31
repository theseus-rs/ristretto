//! Production flat-heap Cranelift JIT compiler.
//!
//! Supports inline TLAB bump allocation, 2-instruction flat card marking, guarded SATB barriers,
//! zero-cost backedge safepoints, `ShadowFrame` root maps, per-site inline caches, and direct
//! native JIT-to-JIT calls.

pub mod abi;
mod arena;
mod compiler;
pub mod mips_backend;
pub mod ppc64_backend;
mod simd;
pub(crate) mod wasm_backend;

pub use abi::{
    AastoreIc, AbiLayout, AllocIc, CallIc, CallIcMega, CallIcPopulateGuard, CallIcTarget,
    DeoptFrameDesc, DeoptReason, DeoptSite, DeoptTrapSite, FAST_INVOKE_INTERFACE,
    FAST_INVOKE_SPECIAL, FAST_INVOKE_STATIC, FAST_INVOKE_VIRTUAL, FAST_NATIVE_REGION_LEN_MASK,
    FAST_NATIVE_REGION_SLOTS, FAST_NATIVE_REGION_WRITABLE_BIT, FastFieldKind, FastFunction,
    FastIcTable, FastJitContext, FastShadowFrame, FastValueKind, FastVectorTypeIds, FieldIc,
    FlatHeapAbi, IndyIc, InlineFrameEntry, InvokeSlowSite, JNI_DIRECT_STATE_SIZE,
    JniDirectEnvLayout, JniPrimitiveKind, LdcIc, MANAGED_OCCUPANCY_BITS,
    MANAGED_OCCUPANCY_BUCKET_BYTES, MANAGED_OCCUPANCY_SHIFT, MAX_FAST_CALL_DEPTH, MAX_REG_ARGS,
    MH_DISPATCH_ENTRIES, MhDispatchEntry, MhDispatchTable, PIC_ENTRIES, StaticIc,
    TYPE_CHECK_CACHE_LEN, TypeCheckIc, WasmJitHost, header_bits, symbols,
};
#[cfg(not(target_family = "wasm"))]
pub(crate) use compiler::expand_jsr_subroutines;
pub use compiler::{
    BundledCalleeCallback, FastCompiler, InlineCalleeCallback, InlineCalleeKind, InlineProvider,
    IntegerLayout, ResolvedAllocInfo, ResolvedFieldLayout, ResolvedIndyTarget,
    ResolvedInstanceField, ResolvedStaticField, ResolvedTypeCheck, SpeculativeCalleeCallback,
    StringLayout,
};
pub use mips_backend::{
    CompiledMipsCode, EeFuncStats, EeUnit, Mips32Target, MipsBuiltin, MipsReloc, MipsRelocKind,
    analyze_ee_machine_code, compile_clif_to_mips, is_strict_r5900_insn,
};
pub use ppc64_backend::{
    CompiledPpc64Code, Ppc64Abi, Ppc64BeTarget, Ppc64Reloc, Ppc64RelocKind, PpeFuncStats, PpeUnit,
    analyze_ppe_machine_code, compile_clif_to_ppc64, is_strict_isa_202_or_vmx,
};
pub use wasm_backend::CompiledWasmModule;
