//! Production flat-heap Cranelift JIT compiler.
//!
//! Supports inline TLAB bump allocation, 2-instruction flat card marking, guarded SATB barriers,
//! zero-cost backedge safepoints, `ShadowFrame` root maps, per-site inline caches, and direct
//! native JIT-to-JIT calls.

pub mod abi;
mod arena;
mod compiler;
mod simd;

pub use abi::{
    AllocIc, CallIc, CallIcPopulateGuard, CallIcTarget, FAST_INVOKE_INTERFACE, FAST_INVOKE_SPECIAL,
    FAST_INVOKE_STATIC, FAST_INVOKE_VIRTUAL, FastFieldKind, FastFunction, FastIcTable,
    FastJitContext, FastShadowFrame, FastValueKind, FastVectorTypeIds, FieldIc, FlatHeapAbi,
    IndyIc, InlineFrameEntry, MAX_FAST_CALL_DEPTH, MAX_REG_ARGS, PIC_ENTRIES, StaticIc,
    TypeCheckIc, symbols,
};
pub use compiler::{
    FastCompiler, InlineCalleeCallback, InlineProvider, ResolvedInstanceField, ResolvedStaticField,
};
