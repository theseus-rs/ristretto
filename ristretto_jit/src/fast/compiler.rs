//! Cranelift IR lowering for the production flat-heap fast-path JIT tier.

#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::indexing_slicing,
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "low-level Cranelift IR codegen manipulates byte offsets, single-result calls, and fixed block params"
)]

mod array_alloc;
mod calls;
mod cfg_analysis;
mod dispatch;
mod ea;
mod fields;
mod pipeline;

use crate::Error::InternalError;
use crate::Result;
use crate::fast::abi::{
    AbiLayout, AllocIc, CallIc, DeoptFrameDesc, DeoptReason, DeoptSite, FAST_INVOKE_INTERFACE,
    FAST_INVOKE_SPECIAL, FAST_INVOKE_STATIC, FAST_INVOKE_VIRTUAL, FastFieldKind, FastIcTable,
    FastJitContext, FastShadowFrame, FastValueKind, FieldIc, FlatHeapAbi, IndyIc, InlineFrameEntry,
    MAX_FAST_CALL_DEPTH, MAX_REG_ARGS, StaticIc, TypeCheckIc, header_bits,
};
use crate::fast::arena::ArenaStats;
#[cfg(not(target_family = "wasm"))]
use crate::fast::arena::SharedJitArena;
use crate::fast::wasm_backend::CompileTarget;
use crate::instruction::CallTarget;
use crate::local_variables::LocalVariables;
use crate::reference_liveness::ReferenceLiveness;
use ahash::{AHashMap, AHashSet};
use cranelift::codegen::ir::{
    AtomicRmwOp, BlockArg, FuncRef, MemFlagsData, SigRef, StackSlot, StackSlotData, StackSlotKind,
};
#[cfg(not(target_family = "wasm"))]
use cranelift::codegen::isa::OwnedTargetIsa;
use cranelift::prelude::*;
use dispatch::encode_stack_value_to_u64;
use ristretto_classfile::attributes::ExceptionTableEntry;
use ristretto_classfile::{BaseType, ClassFile, Constant, ConstantPool, FieldAccessFlags, Method};
use std::any::Any;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
#[cfg(not(target_family = "wasm"))]
use std::sync::Mutex;
use std::sync::atomic::Ordering;

#[cfg(all(debug_assertions, not(target_family = "wasm")))]
const ENABLE_VERIFIER: &str = "true";
#[cfg(all(not(debug_assertions), not(target_family = "wasm")))]
const ENABLE_VERIFIER: &str = "false";

/// Exact IEEE-754 single-precision remainder matching JVMS §6.5.frem.
pub(crate) extern "C" fn jit_frem(a: f32, b: f32) -> f32 {
    a % b
}

/// Exact IEEE-754 double-precision remainder matching JVMS §6.5.drem.
pub(crate) extern "C" fn jit_drem(a: f64, b: f64) -> f64 {
    a % b
}

/// Deterministic IEEE-754 `fdlibm` `Math.sin(double)` helper matching `OpenJDK` across platforms.
pub(crate) extern "C" fn jit_sin(a: f64) -> f64 {
    libm::sin(a)
}

/// Deterministic IEEE-754 `fdlibm` `Math.cos(double)` helper matching `OpenJDK` across platforms.
pub(crate) extern "C" fn jit_cos(a: f64) -> f64 {
    libm::cos(a)
}

/// Maximum recursive bytecode inlining depth for Tier-2 hot callees (Tier-1 uses a leaner depth).
const MAX_INLINE_DEPTH: usize = 5;
/// Maximum total inlined bytecode instructions accumulated into a Tier-1 compiled method.
const MAX_TOTAL_INLINE_INSTRUCTIONS: usize = 180;
/// Maximum total inlined bytecode instructions accumulated into a Tier-2 compiled method
/// (keeps hot methods compact enough to stay resident inside the 32 KiB L1 instruction cache).
const MAX_TOTAL_INLINE_INSTRUCTIONS_TIER2: usize = 420;

/// Returns the per-callee hot instruction budget at recursive inline `depth` (`0` = direct callee of root).
const fn inline_instruction_budget(depth: usize, is_tier2: bool, is_wasm32: bool) -> usize {
    if is_wasm32 {
        if is_tier2 {
            match depth {
                0 => 144,
                1 => 108,
                2 => 80,
                3 => 60,
                4 => 40,
                _ => 28,
            }
        } else {
            // Compact C1-style Tier-1 budgets on single-threaded `wasm32`: keeps cold/warm Tier-1
            // compiles tiny (~1-3 KiB) and fast (~1ms) while hot methods promote to full Tier-2.
            match depth {
                0 => 24,
                1 => 12,
                _ => 8,
            }
        }
    } else if is_tier2 {
        match depth {
            0 => 110,
            1 => 84,
            2 => 60,
            3 => 40,
            _ => 24,
        }
    } else {
        match depth {
            0 => 64,
            1 => 48,
            2 => 32,
            _ => 20,
        }
    }
}

/// Unconditional inline-site classification.
///
/// `Direct` is guaranteed forever by static/final/special semantics; `ChaSpeculative` relies on a
/// Class Hierarchy Analysis single-implementation assumption guarded by `CallIc::INLINED`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InlineCalleeKind {
    Direct,
    ChaSpeculative,
}

/// Callback signature passed to [`InlineProvider::with_inline_callee`].
///
/// Arguments are `(class_file, method, declaring_class_ptr, method_ptr, callee_kind, lifetime_owner)`.
pub type InlineCalleeCallback<'a> = dyn FnMut(
        &ClassFile<'_>,
        &Method,
        usize,
        usize,
        InlineCalleeKind,
        Option<Arc<dyn Any + Send + Sync>>,
    ) + 'a;

/// Callback signature passed to [`InlineProvider::with_speculative_callees`] for profile-guided
/// monomorphic/bimorphic virtual and interface inlining.
///
/// Arguments are `(expected_type_id, class_file, method, declaring_class_ptr, method_ptr, lifetime_owner)`.
pub type SpeculativeCalleeCallback<'a> =
    dyn FnMut(u32, &ClassFile<'_>, &Method, usize, usize, Option<Arc<dyn Any + Send + Sync>>) + 'a;

/// Single field layout entry for a compile-time resolved concrete class (used by Escape Analysis
/// Scalar Replacement).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ResolvedFieldLayout {
    pub byte_offset: u32,
    pub kind: FastFieldKind,
    pub is_volatile: bool,
}

/// Compile-time concrete class allocation metadata supplied by [`InlineProvider::resolve_alloc_info`].
#[derive(Clone)]
pub struct ResolvedAllocInfo {
    pub type_id: u32,
    pub alloc_size: u32,
    pub is_initialized: bool,
    pub is_finalizable: bool,
    pub is_reference_subclass: bool,
    pub fields: Vec<ResolvedFieldLayout>,
    pub owner: Option<Arc<dyn Any + Send + Sync>>,
}

impl std::fmt::Debug for ResolvedAllocInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedAllocInfo")
            .field("type_id", &self.type_id)
            .field("alloc_size", &self.alloc_size)
            .field("is_initialized", &self.is_initialized)
            .field("is_finalizable", &self.is_finalizable)
            .field("is_reference_subclass", &self.is_reference_subclass)
            .field("fields", &self.fields.len())
            .finish_non_exhaustive()
    }
}

/// Compile-time resolved instance field metadata supplied by [`InlineProvider`].
pub struct ResolvedInstanceField {
    pub byte_offset: u32,
    pub field_kind: FastFieldKind,
    pub is_volatile: bool,
    pub is_final: bool,
    pub in_arena: bool,
    pub declaring_class_ptr: usize,
    pub owner: Option<Arc<dyn Any + Send + Sync>>,
}

impl std::fmt::Debug for ResolvedInstanceField {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedInstanceField")
            .field("byte_offset", &self.byte_offset)
            .field("is_volatile", &self.is_volatile)
            .field("is_final", &self.is_final)
            .field("in_arena", &self.in_arena)
            .field("declaring_class_ptr", &self.declaring_class_ptr)
            .finish_non_exhaustive()
    }
}

/// Compile-time resolved static field cell supplied by [`InlineProvider`] for initialized classes.
pub struct ResolvedStaticField {
    pub cell_ptr: usize,
    pub is_volatile: bool,
    pub is_final: bool,
    /// Compile-time constant raw 64-bit value for initialized non-volatile `static final`
    /// primitive fields (outside the declaring class's own `<clinit>`).
    pub constant_bits: Option<u64>,
    pub declaring_class_ptr: usize,
    pub owner: Option<Arc<dyn Any + Send + Sync>>,
}

impl std::fmt::Debug for ResolvedStaticField {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedStaticField")
            .field("cell_ptr", &self.cell_ptr)
            .field("is_volatile", &self.is_volatile)
            .field("is_final", &self.is_final)
            .field("constant_bits", &self.constant_bits)
            .field("declaring_class_ptr", &self.declaring_class_ptr)
            .finish_non_exhaustive()
    }
}

/// Callback trait implemented by the VM to supply already-resolved, JVMS-legal inlinable callees
/// to [`FastCompiler::compile_with_inliner`] without coupling `ristretto_jit` to the classloader.
pub trait InlineProvider {
    /// If the call at `(caller_class_ptr, invoke_kind, cp_index)` can be legally inlined under JVMS
    /// semantics (e.g. same-class/initialized `invokestatic`, concrete `invokespecial`, or `final`/
    /// `private` `invokevirtual`, and not a VM intrinsic), invokes `f` with the callee's
    /// `(class_file, method, declaring_class_ptr, method_ptr, lifetime_owner)` and returns `true`.
    fn with_inline_callee(
        &self,
        caller_class_ptr: usize,
        invoke_kind: u32,
        cp_index: u16,
        f: &mut InlineCalleeCallback<'_>,
    ) -> bool;

    /// Returns `true` if the `invokevirtual` site at `(caller_class_ptr, cp_index)` resolves to a
    /// `final` class, `final` method, or `private` method that can never dispatch polymorphically
    /// (allowing compact `DIRECT_FAST`-only `CallIc` lowering).
    fn is_direct_virtual_call(
        &self,
        _caller_class_ptr: usize,
        _invoke_kind: u32,
        _cp_index: u16,
    ) -> bool {
        false
    }

    /// Returns `true` if `invokespecial java/lang/Object.<init>()V` emitted inside
    /// `caller_class_ptr` can never observe a finalizable receiver (e.g. `caller_class` is
    /// `final` and inherits `java/lang/Object.finalize()`).
    fn is_object_init_noop(&self, _caller_class_ptr: usize) -> bool {
        false
    }

    /// Resolves a linked, accessible, non-referent instance field at `(caller_class_ptr, cp_index)`
    /// so `getfield`/`putfield` can fold byte offset and volatility at compile time.
    fn resolve_instance_field(
        &self,
        _caller_class_ptr: usize,
        _cp_index: u16,
    ) -> Option<ResolvedInstanceField> {
        None
    }

    /// Resolves an accessible static field on an already-initialized class so `getstatic`/
    /// primitive `putstatic` can fold the pinned cell pointer at compile time.
    fn resolve_static_field(
        &self,
        _caller_class_ptr: usize,
        _cp_index: u16,
    ) -> Option<ResolvedStaticField> {
        None
    }

    /// Resolves the granule-aligned flat instance size of a linked, concrete, non-`Reference`
    /// Immix class at `(caller_class_ptr, cp_index)` for straight-line TLAB payload zeroing.
    fn resolve_alloc_size(&self, _caller_class_ptr: usize, _cp_index: u16) -> Option<u32> {
        None
    }

    /// Resolves full concrete allocation metadata (GC `type_id`, granule-aligned size,
    /// initialization status, finalizer status, and flat field layout) for compile-time fast TLAB
    /// allocation, receiver type propagation, and Escape Analysis scalar replacement.
    fn resolve_alloc_info(
        &self,
        _caller_class_ptr: usize,
        _cp_index: u16,
    ) -> Option<ResolvedAllocInfo> {
        None
    }

    /// Supplies up to 3 profile-guided speculative concrete targets `(expected_type_id, ...)` for a
    /// polymorphic `invokevirtual` or `invokeinterface` site (from Stage-3 `RegProfile` and Tier-1
    /// `CallIcPic`), invoking `f` once per candidate target and returning the count supplied.
    fn with_speculative_callees(
        &self,
        _caller_class_ptr: usize,
        _caller_scope_id: usize,
        _bci: usize,
        _invoke_kind: u32,
        _cp_index: u16,
        _f: &mut SpeculativeCalleeCallback<'_>,
    ) -> usize {
        0
    }

    /// Returns `true` when this compilation is a Tier-2 profile-guided speculative compile
    /// (enabling expanded inline budgets and speculative deoptimization traps).
    fn is_tier2(&self) -> bool {
        false
    }

    /// Returns `true` when this compilation is a megamorphic-specialized Tier-3 compile
    /// (enabling expanded Top-K partial-megamorphic inlining budgets).
    fn is_mega_specialized(&self) -> bool {
        false
    }

    /// Returns the per-receiver megamorphic hit threshold at which `CallIcMega` signals
    /// `mega_profile_ready`, or `None` once final specialization disables profiling permanently.
    fn mega_profile_threshold(&self) -> Option<u32> {
        (!self.is_mega_specialized())
            .then_some(crate::fast::abi::CallIcMega::MEGA_PROFILE_PROMOTE_THRESHOLD)
    }

    /// Returns `true` when the virtual/interface call site at `(caller_class_ptr, caller_scope_id,
    /// bci)` is a skewed megamorphic site with frequency-ordered Top-K guarded targets.
    fn is_partial_megamorphic_site(
        &self,
        _caller_class_ptr: usize,
        _caller_scope_id: usize,
        _bci: usize,
    ) -> bool {
        false
    }

    /// Returns `true` if the virtual/interface call site at `(caller_class_ptr, bci)` has already
    /// been profiled as megamorphic so Cranelift can check `CallIc::mega_ptr` on the very first
    /// branch.
    fn is_call_site_megamorphic(
        &self,
        _caller_class_ptr: usize,
        _caller_scope_id: usize,
        _bci: usize,
    ) -> bool {
        false
    }
}

/// Default no-op [`InlineProvider`] used by [`FastCompiler::compile`].
struct NoInline;

impl InlineProvider for NoInline {
    fn with_inline_callee(
        &self,
        _caller_class_ptr: usize,
        _invoke_kind: u32,
        _cp_index: u16,
        _f: &mut InlineCalleeCallback<'_>,
    ) -> bool {
        false
    }
}

/// Production flat-heap Cranelift compiler producing direct-pointer [`FastFunction`](crate::fast::abi::FastFunction)s.
#[derive(Clone)]
pub struct FastCompiler {
    #[cfg(not(target_family = "wasm"))]
    target_isa: OwnedTargetIsa,
    #[cfg(not(target_family = "wasm"))]
    arena_slot: Arc<Mutex<Option<Arc<SharedJitArena>>>>,
    #[cfg(target_family = "wasm")]
    wasm_host: Arc<dyn crate::fast::abi::WasmJitHost>,
    #[cfg(target_family = "wasm")]
    tier1_target: crate::fast::wasm_backend::Wasm32Target,
    #[cfg(target_family = "wasm")]
    tier2_target: crate::fast::wasm_backend::Wasm32Target,
    #[cfg(target_family = "wasm")]
    helper_decls: crate::fast::arena::HelperDecls,
    stats: Arc<ArenaStats>,
}

impl std::fmt::Debug for FastCompiler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut s = f.debug_struct("FastCompiler");
        #[cfg(not(target_family = "wasm"))]
        s.field("target_isa", &self.target_isa.to_string());
        #[cfg(target_family = "wasm")]
        s.field("target_isa", &"wasm32");
        s.field("arena_modules", &self.arena_module_count())
            .field("live_chunks", &self.arena_live_chunk_count())
            .field("compiled_functions", &self.compiled_function_count())
            .finish_non_exhaustive()
    }
}

impl FastCompiler {
    /// Returns the number of currently live OS executable arena chunks allocated by this compiler.
    #[must_use]
    pub fn arena_live_chunk_count(&self) -> usize {
        self.stats.live_chunks.load(Ordering::Relaxed)
    }

    /// Returns the total number of OS executable arena chunks ever allocated by this compiler.
    #[must_use]
    pub fn arena_allocated_chunk_count(&self) -> usize {
        self.stats.allocated_chunks.load(Ordering::Relaxed)
    }

    /// Returns the number of shared `JITModule` arenas created by this compiler.
    #[must_use]
    pub fn arena_module_count(&self) -> usize {
        self.stats.module_count.load(Ordering::Relaxed)
    }

    /// Returns the total number of functions finalized into executable memory by this compiler.
    #[must_use]
    pub fn compiled_function_count(&self) -> usize {
        self.stats.compiled_functions.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(crate) fn live_chunks_counter(&self) -> Arc<std::sync::atomic::AtomicUsize> {
        Arc::clone(&self.stats.live_chunks)
    }
}

const _: () =
    assert!(FastShadowFrame::INLINE_FRAME_ID_OFFSET == FastShadowFrame::CURRENT_BCI_OFFSET + 4);
const _: () = assert!(AllocIc::STATE_OFFSET == 0);
const _: () = assert!(FieldIc::STATE_OFFSET == 0);
const _: () = assert!(StaticIc::STATE_OFFSET == 0);
const _: () = assert!(TypeCheckIc::STATE_OFFSET == 0);
const _: () = assert!(CallIc::STATE_OFFSET == 0);
const _: () = assert!(IndyIc::STATE_OFFSET == 0);

pub(crate) struct FastHelpers {
    pub(crate) safepoint_poll: FuncRef,
    pub(crate) satb_barrier: FuncRef,
    pub(crate) card_mark_slow: FuncRef,
    pub(crate) alloc_object_slow: FuncRef,
    pub(crate) newarray_slow: FuncRef,
    pub(crate) anewarray_slow: FuncRef,
    pub(crate) multianewarray_slow: FuncRef,
    pub(crate) getfield_slow: FuncRef,
    pub(crate) putfield_slow: FuncRef,
    pub(crate) getstatic_slow: FuncRef,
    pub(crate) putstatic_slow: FuncRef,
    pub(crate) aastore_slow: FuncRef,
    pub(crate) checkcast_slow: FuncRef,
    pub(crate) instanceof_slow: FuncRef,
    pub(crate) ldc_slow: FuncRef,
    pub(crate) invoke_slow: FuncRef,
    pub(crate) invokedynamic_slow: FuncRef,
    pub(crate) monitorenter: FuncRef,
    pub(crate) monitorenter_static: FuncRef,
    pub(crate) monitorexit: FuncRef,
    pub(crate) throw_npe: FuncRef,
    pub(crate) throw_aioobe: FuncRef,
    pub(crate) throw_arith: FuncRef,
    pub(crate) throw_stack_overflow: FuncRef,
    pub(crate) athrow: FuncRef,
    pub(crate) exception_matches: FuncRef,
    pub(crate) take_exception: FuncRef,
    pub(crate) deopt_trap: FuncRef,
    pub(crate) frem: FuncRef,
    pub(crate) drem: FuncRef,
    pub(crate) sin: FuncRef,
    pub(crate) cos: FuncRef,
}

/// Compile-time recognized Java intrinsic calls lowered directly to native ISA ops.
#[derive(Clone, Copy)]
enum KnownIntrinsic {
    LongNumberOfLeadingZeros,
    IntNumberOfLeadingZeros,
    LongNumberOfTrailingZeros,
    IntNumberOfTrailingZeros,
    LongBitCount,
    IntBitCount,
    MathMinInt,
    MathMaxInt,
    MathMinLong,
    MathMaxLong,
    MathAbsInt,
    MathAbsLong,
    MathAbsFloat,
    MathAbsDouble,
    MathSqrt,
    MathSin,
    MathCos,
    MathFmaDouble,
    DoubleToRawLongBits,
    DoubleLongBitsToDouble,
    FloatToRawIntBits,
    FloatIntBitsToFloat,
    ObjectInit,
}

fn classify_intrinsic(
    pool: &ConstantPool<'_>,
    target: CallTarget,
    object_init_noop: bool,
    has_native_fma: bool,
) -> Option<KnownIntrinsic> {
    let index = target.constant_pool_index();
    let (class_idx, nat_idx) = match pool.get(index)? {
        Constant::MethodRef {
            class_index,
            name_and_type_index,
        }
        | Constant::InterfaceMethodRef {
            class_index,
            name_and_type_index,
        } => (*class_index, *name_and_type_index),
        _ => return None,
    };
    let class_name = pool.try_get_class(class_idx).ok()?.as_bytes();
    let (name_idx, desc_idx) = pool.try_get_name_and_type(nat_idx).ok()?;
    let method_name = pool.try_get_utf8(*name_idx).ok()?.as_bytes();
    let descriptor = pool.try_get_utf8(*desc_idx).ok()?.as_bytes();

    match (target, class_name, method_name, descriptor) {
        (CallTarget::Static(_), b"java/lang/Long", b"numberOfLeadingZeros", b"(J)I") => {
            Some(KnownIntrinsic::LongNumberOfLeadingZeros)
        }
        (CallTarget::Static(_), b"java/lang/Integer", b"numberOfLeadingZeros", b"(I)I") => {
            Some(KnownIntrinsic::IntNumberOfLeadingZeros)
        }
        (CallTarget::Static(_), b"java/lang/Long", b"numberOfTrailingZeros", b"(J)I") => {
            Some(KnownIntrinsic::LongNumberOfTrailingZeros)
        }
        (CallTarget::Static(_), b"java/lang/Integer", b"numberOfTrailingZeros", b"(I)I") => {
            Some(KnownIntrinsic::IntNumberOfTrailingZeros)
        }
        (CallTarget::Static(_), b"java/lang/Long", b"bitCount", b"(J)I") => {
            Some(KnownIntrinsic::LongBitCount)
        }
        (CallTarget::Static(_), b"java/lang/Integer", b"bitCount", b"(I)I") => {
            Some(KnownIntrinsic::IntBitCount)
        }
        (CallTarget::Static(_), b"java/lang/Math", b"min", b"(II)I") => {
            Some(KnownIntrinsic::MathMinInt)
        }
        (CallTarget::Static(_), b"java/lang/Math", b"max", b"(II)I") => {
            Some(KnownIntrinsic::MathMaxInt)
        }
        (CallTarget::Static(_), b"java/lang/Math", b"min", b"(JJ)J") => {
            Some(KnownIntrinsic::MathMinLong)
        }
        (CallTarget::Static(_), b"java/lang/Math", b"max", b"(JJ)J") => {
            Some(KnownIntrinsic::MathMaxLong)
        }
        (CallTarget::Static(_), b"java/lang/Math" | b"java/lang/StrictMath", b"abs", b"(I)I") => {
            Some(KnownIntrinsic::MathAbsInt)
        }
        (CallTarget::Static(_), b"java/lang/Math" | b"java/lang/StrictMath", b"abs", b"(J)J") => {
            Some(KnownIntrinsic::MathAbsLong)
        }
        (CallTarget::Static(_), b"java/lang/Math" | b"java/lang/StrictMath", b"abs", b"(F)F") => {
            Some(KnownIntrinsic::MathAbsFloat)
        }
        (CallTarget::Static(_), b"java/lang/Math" | b"java/lang/StrictMath", b"abs", b"(D)D") => {
            Some(KnownIntrinsic::MathAbsDouble)
        }
        (CallTarget::Static(_), b"java/lang/Math" | b"java/lang/StrictMath", b"sqrt", b"(D)D") => {
            Some(KnownIntrinsic::MathSqrt)
        }
        (CallTarget::Static(_), b"java/lang/Math", b"sin", b"(D)D") => {
            Some(KnownIntrinsic::MathSin)
        }
        (CallTarget::Static(_), b"java/lang/Math", b"cos", b"(D)D") => {
            Some(KnownIntrinsic::MathCos)
        }
        (CallTarget::Static(_), b"java/lang/Math", b"fma", b"(DDD)D") if has_native_fma => {
            Some(KnownIntrinsic::MathFmaDouble)
        }
        (CallTarget::Static(_), b"java/lang/Double", b"doubleToRawLongBits", b"(D)J") => {
            Some(KnownIntrinsic::DoubleToRawLongBits)
        }
        (CallTarget::Static(_), b"java/lang/Double", b"longBitsToDouble", b"(J)D") => {
            Some(KnownIntrinsic::DoubleLongBitsToDouble)
        }
        (CallTarget::Static(_), b"java/lang/Float", b"floatToRawIntBits", b"(F)I") => {
            Some(KnownIntrinsic::FloatToRawIntBits)
        }
        (CallTarget::Static(_), b"java/lang/Float", b"intBitsToFloat", b"(I)F") => {
            Some(KnownIntrinsic::FloatIntBitsToFloat)
        }
        (CallTarget::Special(_), b"java/lang/Object", b"<init>", b"()V") if object_init_noop => {
            Some(KnownIntrinsic::ObjectInit)
        }
        _ => None,
    }
}

/// Zero-extends a target pointer (`I32` on `wasm32`, `I64` on 64-bit native) to `I64` for
/// uniform 64-bit runtime helper arguments, shadow root slots, and encoded return values.
#[inline]
pub(super) fn ptr_to_i64(builder: &mut FunctionBuilder<'_>, ptr_type: Type, val: Value) -> Value {
    if ptr_type == types::I32 {
        builder.ins().uextend(types::I64, val)
    } else {
        val
    }
}

/// Truncates a raw 64-bit pointer value to the target pointer type (`I32` on `wasm32`, `I64` on
/// 64-bit native).
#[inline]
pub(super) fn i64_to_ptr(builder: &mut FunctionBuilder<'_>, ptr_type: Type, val: Value) -> Value {
    if ptr_type == types::I32 {
        builder.ins().ireduce(types::I32, val)
    } else {
        val
    }
}

/// Converts an unsigned `I32` index/offset to the target pointer type (`I32` no-op on `wasm32`,
/// `uextend` to `I64` on 64-bit native).
#[inline]
pub(super) fn i32_to_ptr_unsigned(
    builder: &mut FunctionBuilder<'_>,
    ptr_type: Type,
    val: Value,
) -> Value {
    if ptr_type == types::I32 {
        val
    } else {
        builder.ins().uextend(types::I64, val)
    }
}

/// Leaf-frame context metadata used to lazily materialize and link a `FastShadowFrame` only inside
/// cold error / SATB paths when a leaf method elides its prologue shadow frame.
#[derive(Clone, Copy)]
#[expect(
    clippy::struct_field_names,
    reason = "all four fields hold distinct raw pointer SSA values matching FastShadowFrame fields"
)]
struct LeafShadowMeta {
    ctx_ptr: Value,
    class_ptr: Value,
    method_ptr: Value,
    ic_table_ptr: Value,
}

struct ShadowState {
    ptr_type: Type,
    abi: AbiLayout,
    liveness: ReferenceLiveness,
    frame_slot: Rc<Cell<Option<StackSlot>>>,
    roots_slot: Rc<Cell<Option<StackSlot>>>,
    capacity: usize,
    /// Immutable reference parameters pinned once in the prologue into `roots_slot[0..pinned_roots.len()]`
    /// (for non-leaf frames) so hot loops never re-store invariant roots on every call.
    pinned_roots: Vec<Value>,
    inherited_roots: Vec<Value>,
    /// Cranelift SSA variables holding `FastFieldKind::Reference` fields of scalar-replaced
    /// virtual objects, spilled into `FastShadowFrame` at every GC safepoint / slow call.
    virtual_ref_vars: Vec<Variable>,
    inline_frame_id: u32,
    leaf_meta: Option<LeafShadowMeta>,
}

impl ShadowState {
    fn ensure_frame_slot(&self, builder: &mut FunctionBuilder<'_>) -> StackSlot {
        if let Some(slot) = self.frame_slot.get() {
            return slot;
        }
        let slot = builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            self.abi.sf_size,
            3,
        ));
        self.frame_slot.set(Some(slot));
        slot
    }

    fn ensure_roots_slot(&self, builder: &mut FunctionBuilder<'_>) -> Option<StackSlot> {
        if self.capacity == 0 {
            return None;
        }
        if let Some(slot) = self.roots_slot.get() {
            return Some(slot);
        }
        let slot = builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            (self.capacity * 8) as u32,
            3,
        ));
        self.roots_slot.set(Some(slot));
        Some(slot)
    }

    fn spill(
        &self,
        builder: &mut FunctionBuilder<'_>,
        locals: &LocalVariables,
        stack_refs: &[Value],
        extra_refs: &[Value],
        bci: usize,
    ) -> Result<()> {
        let frame_slot = self.ensure_frame_slot(builder);
        // Pack `(current_bci: u32, inline_frame_id: u32)` into a single 64-bit little-endian store
        // so slow helpers, `Throwable.fillInStackTrace()`, and `StackWalker` observe exact frames
        // at half the store count.
        let packed_meta = u64::from(bci as u32) | (u64::from(self.inline_frame_id) << 32);
        let meta_val = builder.ins().iconst(types::I64, packed_meta as i64);
        builder
            .ins()
            .stack_store(self.ptr_type, meta_val, frame_slot, self.abi.sf_current_bci);
        let Some(roots_slot) = self.ensure_roots_slot(builder) else {
            return Ok(());
        };
        let ptr_type = self.ptr_type;
        let mut spilled: Vec<Value> = Vec::with_capacity(self.pinned_roots.len() + 8);
        // Leading immutable roots are already stored in `roots_slot[0..pinned_roots.len()]` in the
        // non-leaf prologue; skip re-storing them on every call/safepoint.
        spilled.extend_from_slice(&self.pinned_roots);
        let mut push_unique = |b: &mut FunctionBuilder<'_>, val: Value| {
            if spilled.len() < self.capacity && !spilled.contains(&val) {
                let off = (spilled.len() * 8) as i32;
                let wide = ptr_to_i64(b, ptr_type, val);
                b.ins().stack_store(ptr_type, wide, roots_slot, off);
                spilled.push(val);
            }
        };
        for &val in &self.inherited_roots {
            push_unique(builder, val);
        }
        for local_index in self.liveness.at(bci)? {
            let val = locals.get_object(builder, local_index)?;
            push_unique(builder, val);
        }
        for &val in stack_refs.iter().chain(extra_refs.iter()) {
            push_unique(builder, val);
        }
        for &vref in &self.virtual_ref_vars {
            let val = builder.use_var(vref);
            push_unique(builder, val);
        }
        let count_val = builder.ins().iconst(self.ptr_type, spilled.len() as i64);
        builder
            .ins()
            .stack_store(self.ptr_type, count_val, frame_slot, self.abi.sf_count);
        Ok(())
    }

    /// Spills an explicit deduplicated set of reference local indices (used by shared exception
    /// dispatch blocks covering multiple throw BCIs in the same `try` range) and lazily links a
    /// leaf shadow frame when needed.
    fn spill_and_link_for_locals(
        &self,
        builder: &mut FunctionBuilder<'_>,
        locals: &LocalVariables,
        ref_local_indices: &[usize],
        bci: usize,
    ) -> Result<Option<Value>> {
        let frame_slot = self.ensure_frame_slot(builder);
        let packed_meta = u64::from(bci as u32) | (u64::from(self.inline_frame_id) << 32);
        let meta_val = builder.ins().iconst(types::I64, packed_meta as i64);
        builder
            .ins()
            .stack_store(self.ptr_type, meta_val, frame_slot, self.abi.sf_current_bci);
        if let Some(roots_slot) = self.ensure_roots_slot(builder) {
            let ptr_type = self.ptr_type;
            let mut spilled: Vec<Value> = Vec::with_capacity(self.pinned_roots.len() + 8);
            spilled.extend_from_slice(&self.pinned_roots);
            let mut push_unique = |b: &mut FunctionBuilder<'_>, val: Value| {
                if spilled.len() < self.capacity && !spilled.contains(&val) {
                    let off = (spilled.len() * 8) as i32;
                    let wide = ptr_to_i64(b, ptr_type, val);
                    b.ins().stack_store(ptr_type, wide, roots_slot, off);
                    spilled.push(val);
                }
            };
            for &val in &self.inherited_roots {
                push_unique(builder, val);
            }
            for &local_index in ref_local_indices {
                let val = locals.get_object(builder, local_index)?;
                push_unique(builder, val);
            }
            for &vref in &self.virtual_ref_vars {
                let val = builder.use_var(vref);
                push_unique(builder, val);
            }
            let count_val = builder.ins().iconst(self.ptr_type, spilled.len() as i64);
            builder
                .ins()
                .stack_store(self.ptr_type, count_val, frame_slot, self.abi.sf_count);
        }
        let Some(meta) = self.leaf_meta else {
            return Ok(None);
        };
        let ptr_type = self.ptr_type;
        let sf = self.ensure_frame_slot(builder);
        let prev = builder.ins().load(
            ptr_type,
            MemFlagsData::trusted(),
            meta.ctx_ptr,
            self.abi.ctx_shadow_frame_top,
        );
        let slots_addr = if let Some(rs) = self.ensure_roots_slot(builder) {
            builder.ins().stack_addr(ptr_type, rs, 0)
        } else {
            let zero_cnt = builder.ins().iconst(ptr_type, 0);
            builder
                .ins()
                .stack_store(ptr_type, zero_cnt, sf, self.abi.sf_count);
            builder.ins().iconst(ptr_type, 0)
        };
        let sf_addr = builder.ins().stack_addr(ptr_type, sf, 0);
        builder
            .ins()
            .stack_store(ptr_type, prev, sf, self.abi.sf_prev);
        builder
            .ins()
            .stack_store(ptr_type, slots_addr, sf, self.abi.sf_slots);
        builder
            .ins()
            .stack_store(ptr_type, meta.class_ptr, sf, self.abi.sf_class_ptr);
        builder
            .ins()
            .stack_store(ptr_type, meta.method_ptr, sf, self.abi.sf_method_ptr);
        builder
            .ins()
            .stack_store(ptr_type, meta.ic_table_ptr, sf, self.abi.sf_ic_table_ptr);
        builder.ins().store(
            MemFlagsData::trusted(),
            sf_addr,
            meta.ctx_ptr,
            self.abi.ctx_shadow_frame_top,
        );
        Ok(Some(prev))
    }

    /// Spills live roots and, if this is a leaf frame whose prologue elided `FastShadowFrame`
    /// linking, lazily populates and links `frame_slot` onto `ctx.shadow_frame_top` returning the
    /// previous top pointer so [`Self::unlink_if_leaf`] restores it right after the cold FFI call.
    fn spill_and_link(
        &self,
        builder: &mut FunctionBuilder<'_>,
        locals: &LocalVariables,
        stack_refs: &[Value],
        extra_refs: &[Value],
        bci: usize,
    ) -> Result<Option<Value>> {
        self.spill(builder, locals, stack_refs, extra_refs, bci)?;
        let Some(meta) = self.leaf_meta else {
            return Ok(None);
        };
        let ptr_type = self.ptr_type;
        let sf = self.ensure_frame_slot(builder);
        let prev = builder.ins().load(
            ptr_type,
            MemFlagsData::trusted(),
            meta.ctx_ptr,
            self.abi.ctx_shadow_frame_top,
        );
        let slots_addr = if let Some(rs) = self.ensure_roots_slot(builder) {
            builder.ins().stack_addr(ptr_type, rs, 0)
        } else {
            let zero_cnt = builder.ins().iconst(ptr_type, 0);
            builder
                .ins()
                .stack_store(ptr_type, zero_cnt, sf, self.abi.sf_count);
            builder.ins().iconst(ptr_type, 0)
        };
        let sf_addr = builder.ins().stack_addr(ptr_type, sf, 0);
        builder
            .ins()
            .stack_store(ptr_type, prev, sf, self.abi.sf_prev);
        builder
            .ins()
            .stack_store(ptr_type, slots_addr, sf, self.abi.sf_slots);
        builder
            .ins()
            .stack_store(ptr_type, meta.class_ptr, sf, self.abi.sf_class_ptr);
        builder
            .ins()
            .stack_store(ptr_type, meta.method_ptr, sf, self.abi.sf_method_ptr);
        builder
            .ins()
            .stack_store(ptr_type, meta.ic_table_ptr, sf, self.abi.sf_ic_table_ptr);
        builder.ins().store(
            MemFlagsData::trusted(),
            sf_addr,
            meta.ctx_ptr,
            self.abi.ctx_shadow_frame_top,
        );
        Ok(Some(prev))
    }

    /// Restores `ctx.shadow_frame_top` after a cold FFI call inside a leaf frame.
    fn unlink_if_leaf(&self, builder: &mut FunctionBuilder<'_>, prev: Option<Value>) {
        if let (Some(meta), Some(prev_val)) = (self.leaf_meta, prev) {
            builder.ins().store(
                MemFlagsData::trusted(),
                prev_val,
                meta.ctx_ptr,
                self.abi.ctx_shadow_frame_top,
            );
        }
    }

    /// Spills live roots and, for a lazy-leaf frame performing a cold nested call, checks and
    /// increments `ctx.call_depth` (preventing unbounded native stack recursion through cold
    /// `catch`/`athrow`/PIC-miss paths) and links the lazy `FastShadowFrame`.
    fn spill_and_link_for_call(
        &self,
        builder: &mut FunctionBuilder<'_>,
        locals: &LocalVariables,
        stack_refs: &[Value],
        extra_refs: &[Value],
        bci: usize,
        throw_stack_overflow: FuncRef,
        epilogue_block: Block,
    ) -> Result<Option<(Value, Value)>> {
        let Some(meta) = self.leaf_meta else {
            self.spill(builder, locals, stack_refs, extra_refs, bci)?;
            return Ok(None);
        };
        let depth = builder.ins().load(
            types::I32,
            MemFlagsData::trusted(),
            meta.ctx_ptr,
            self.abi.ctx_call_depth,
        );
        let max_allowed = MAX_FAST_CALL_DEPTH.saturating_sub(2);
        let overflowed =
            builder
                .ins()
                .icmp_imm_s(IntCC::UnsignedGreaterThan, depth, i64::from(max_allowed));
        let overflow_blk = builder.create_block();
        let ok_blk = builder.create_block();
        builder.set_cold_block(overflow_blk);
        builder.set_cold_block(ok_blk);
        builder
            .ins()
            .brif(overflowed, overflow_blk, &[], ok_blk, &[]);
        builder.seal_block(overflow_blk);
        builder.seal_block(ok_blk);

        builder.switch_to_block(overflow_blk);
        let bci_v = builder.ins().iconst(types::I32, bci as i64);
        builder
            .ins()
            .call(throw_stack_overflow, &[meta.ctx_ptr, bci_v]);
        let zero_ret = builder.ins().iconst(types::I64, 0);
        builder
            .ins()
            .jump(epilogue_block, &[BlockArg::Value(zero_ret)]);

        builder.switch_to_block(ok_blk);
        let depth_inc = builder.ins().iadd_imm_s(depth, 2);
        builder.ins().store(
            MemFlagsData::trusted(),
            depth_inc,
            meta.ctx_ptr,
            self.abi.ctx_call_depth,
        );
        let prev = self
            .spill_and_link(builder, locals, stack_refs, extra_refs, bci)?
            .ok_or_else(|| InternalError("missing leaf prev shadow frame".to_owned()))?;
        Ok(Some((prev, depth)))
    }

    /// Restores `ctx.shadow_frame_top` and `ctx.call_depth` after a cold nested call in a leaf frame.
    fn unlink_for_call(&self, builder: &mut FunctionBuilder<'_>, state: Option<(Value, Value)>) {
        if let (Some(meta), Some((prev_val, old_depth))) = (self.leaf_meta, state) {
            builder.ins().store(
                MemFlagsData::trusted(),
                prev_val,
                meta.ctx_ptr,
                self.abi.ctx_shadow_frame_top,
            );
            builder.ins().store(
                MemFlagsData::trusted(),
                old_depth,
                meta.ctx_ptr,
                self.abi.ctx_call_depth,
            );
        }
    }

    fn spill_inherited_and_extra(
        &self,
        builder: &mut FunctionBuilder<'_>,
        extra_refs: &[Value],
        bci: usize,
    ) {
        let frame_slot = self.ensure_frame_slot(builder);
        let packed_meta = u64::from(bci as u32) | (u64::from(self.inline_frame_id) << 32);
        let meta_val = builder.ins().iconst(types::I64, packed_meta as i64);
        builder
            .ins()
            .stack_store(self.ptr_type, meta_val, frame_slot, self.abi.sf_current_bci);
        let Some(roots_slot) = self.ensure_roots_slot(builder) else {
            return;
        };
        let ptr_type = self.ptr_type;
        let mut spilled: Vec<Value> = Vec::with_capacity(self.pinned_roots.len() + 8);
        spilled.extend_from_slice(&self.pinned_roots);
        let mut push_unique = |b: &mut FunctionBuilder<'_>, val: Value| {
            if spilled.len() < self.capacity && !spilled.contains(&val) {
                let off = (spilled.len() * 8) as i32;
                let wide = ptr_to_i64(b, ptr_type, val);
                b.ins().stack_store(ptr_type, wide, roots_slot, off);
                spilled.push(val);
            }
        };
        for &val in self.inherited_roots.iter().chain(extra_refs.iter()) {
            push_unique(builder, val);
        }
        for &vref in &self.virtual_ref_vars {
            let val = builder.use_var(vref);
            push_unique(builder, val);
        }
        let count_val = builder.ins().iconst(self.ptr_type, spilled.len() as i64);
        builder
            .ins()
            .stack_store(self.ptr_type, count_val, frame_slot, self.abi.sf_count);
    }
}

#[derive(Default)]
struct IcCursors {
    alloc: usize,
    field: usize,
    static_slot: usize,
    type_check: usize,
    aastore: usize,
    ldc: usize,
    call: usize,
    indy: usize,
}

/// Grouped speculative inline target: multiple concrete receiver `type_id`s that inherit the
/// exact same `(declaring_class, method)` share a single inlined body.
#[derive(Clone, Debug)]
pub(super) struct GuardedTarget {
    pub(super) expected_type_ids: Vec<u32>,
    pub(super) child_scope_id: usize,
    pub(super) child_inline_frame_id: u32,
}

/// Planned inline expansion entry for a call site `(scope_id, bci)`.
#[derive(Clone, Debug)]
pub(super) enum InlinePlanEntry {
    /// Unconditional inlining (`Direct` static/special/final/private or `ChaSpeculative` unique).
    Unconditional {
        child_scope_id: usize,
        child_inline_frame_id: u32,
        kind: InlineCalleeKind,
    },
    /// Profile-guided guarded virtual/interface inlining, grouped by unique resolved callee method.
    Guarded { targets: Vec<GuardedTarget> },
}

/// Runtime SSA state for a scalar-replaced `NoEscape` object allocation.
pub(super) struct VirtualObject {
    pub(super) fields: AHashMap<u32, (Variable, FastFieldKind)>,
}

/// Active frame snapshot recorded in `EmitCtx::deopt_chain` so an uncommon trap inside any
/// depth of inlined code can serialize the exact outer->inner Java frame chain to `DEOPT_TRAP`.
///
/// Stores raw SSA values (`Option<Value>` for locals, `Value` for stack) and defers 64-bit
/// encoding (`encode_stack_value_to_u64`) strictly into cold `emit_deopt_trap` blocks so hot
/// inline paths emit zero serialization instructions.
#[derive(Clone)]
pub(super) struct ActiveDeoptParent {
    pub(super) class_ptr: usize,
    pub(super) method_ptr: usize,
    pub(super) caller_bci: u32,
    pub(super) locals: Vec<(u16, FastValueKind, Option<Value>)>,
    pub(super) stack: Vec<(FastValueKind, Value)>,
    pub(super) has_return_type: bool,
}

/// Tail self-recursion target descriptor enabling direct loop-backedge lowering for tail self-calls.
pub(super) struct TailCallTarget {
    pub(super) loop_block: Block,
    pub(super) param_slots: Vec<(usize, crate::control_flow_graph::StackType)>,
    pub(super) depth_var: Variable,
    pub(super) tail_bcis: AHashSet<usize>,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent bytecode capability flags computed during precount for leaf-frame and prologue elision"
)]
struct PrecountState {
    alloc_count: usize,
    field_count: usize,
    static_count: usize,
    type_check_count: usize,
    aastore_count: usize,
    ldc_count: usize,
    call_count: usize,
    hot_call_count: usize,
    has_entry_call: bool,
    indy_count: usize,
    max_call_args: usize,
    next_scope_id: usize,
    total_inlined_instructions: usize,
    max_inline_depth: usize,
    max_total_inline_instructions: usize,
    is_tier2: bool,
    is_wasm32: bool,
    root_has_loop: bool,
    has_loops: bool,
    has_allocs: bool,
    has_hot_allocs: bool,
    has_ref_stores: bool,
    has_hot_ref_stores: bool,
    has_monitors: bool,
    has_exception_handlers: bool,
    has_unfolded_ic_slow: bool,
    has_hot_unfolded_ic_slow: bool,
    hot_ldc_count: usize,
    hot_type_check_count: usize,
    hot_aastore_count: usize,
    in_partial_mega: bool,
    inline_plan: AHashMap<(usize, usize), InlinePlanEntry>,
    inline_frames: Vec<InlineFrameEntry>,
    retained_owners: Vec<Arc<dyn Any + Send + Sync>>,
    tail_self_call_bcis: AHashSet<usize>,
    scope_analyses: AHashMap<usize, pipeline::BytecodeAnalysis>,
}

impl PrecountState {
    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "independent compilation-tier and target capability flags"
    )]
    fn new(
        is_tier2: bool,
        is_mega_specialized: bool,
        is_wasm32: bool,
        root_has_loop: bool,
    ) -> Self {
        Self {
            alloc_count: 0,
            field_count: 0,
            static_count: 0,
            type_check_count: 0,
            aastore_count: 0,
            ldc_count: 0,
            call_count: 0,
            hot_call_count: 0,
            has_entry_call: false,
            indy_count: 0,
            max_call_args: 0,
            next_scope_id: 1,
            total_inlined_instructions: 0,
            max_inline_depth: if is_wasm32 {
                if is_tier2 {
                    if root_has_loop || is_mega_specialized {
                        6
                    } else {
                        4
                    }
                } else {
                    2
                }
            } else if is_tier2 {
                MAX_INLINE_DEPTH
            } else {
                3
            },
            max_total_inline_instructions: if is_mega_specialized {
                1400
            } else if is_wasm32 {
                if is_tier2 {
                    if root_has_loop { 640 } else { 160 }
                } else {
                    40
                }
            } else if is_tier2 {
                640
            } else {
                MAX_TOTAL_INLINE_INSTRUCTIONS
            },
            is_tier2,
            is_wasm32,
            root_has_loop,
            has_loops: false,
            has_allocs: false,
            has_hot_allocs: false,
            has_ref_stores: false,
            has_hot_ref_stores: false,
            has_monitors: false,
            has_exception_handlers: false,
            has_unfolded_ic_slow: false,
            has_hot_unfolded_ic_slow: false,
            hot_ldc_count: 0,
            hot_type_check_count: 0,
            hot_aastore_count: 0,
            in_partial_mega: false,
            inline_plan: AHashMap::default(),
            inline_frames: Vec::new(),
            retained_owners: Vec::new(),
            tail_self_call_bcis: AHashSet::default(),
            scope_analyses: AHashMap::default(),
        }
    }
}

fn class_has_final_instance_fields(class_file: &ClassFile<'_>) -> bool {
    class_file.fields.iter().any(|field| {
        field.access_flags.contains(FieldAccessFlags::FINAL)
            && !field.access_flags.contains(FieldAccessFlags::STATIC)
    })
}

fn call_target_info(target: CallTarget) -> (u16, bool, u32) {
    match target {
        CallTarget::Static(i) => (i, false, FAST_INVOKE_STATIC),
        CallTarget::Special(i) => (i, true, FAST_INVOKE_SPECIAL),
        CallTarget::Virtual(i) => (i, true, FAST_INVOKE_VIRTUAL),
        CallTarget::Interface(i, _) => (i, true, FAST_INVOKE_INTERFACE),
    }
}

fn method_inline_key(declaring_class_ptr: usize, method: &Method) -> (usize, usize) {
    (
        declaring_class_ptr,
        (usize::from(method.name_index) << 16) | usize::from(method.descriptor_index),
    )
}

struct PendingSafepoint {
    trampoline: Block,
    target_pc: usize,
    real_block: Block,
    stack_param_count: usize,
    ref_param_indices: Vec<usize>,
}

struct PendingExceptionDispatch {
    dispatch_block: Block,
    bci: usize,
    matching_entries: Option<Vec<usize>>,
}

enum ThrowPolicy<'a> {
    /// Dispatch through the current scope's `exception_table` first; if uncovered (or unmatched),
    /// unwind to `epilogue_block` (`fallback == None`, root method) or lazily create/jump to
    /// `fallback` (`Some(slot)`, inlined callee with its own `exception_table`).
    Local {
        fallback: Option<&'a mut Option<Block>>,
    },
    DirectEpilogue,
    LazyDispatch(&'a mut Option<Block>),
}

/// Immutable SSA facts propagated down the bytecode CFG dominator tree.
#[derive(Clone, Default)]
pub(super) struct ImmutableFacts {
    pub(super) known_non_null: AHashSet<Value>,
    pub(super) known_nulls: AHashSet<Value>,
    pub(super) known_array_length: AHashMap<Value, Value>,
    pub(super) known_type_id: AHashMap<Value, u32>,
    pub(super) known_type_id_set: AHashMap<Value, Vec<u32>>,
    pub(super) cha_verified_receivers: AHashSet<Value>,
}

/// Flow-sensitive facts valid strictly across single-predecessor block edges (where no other path
/// can interleave calls, safepoints, local reassignments, or field stores).
#[derive(Clone, Default)]
pub(super) struct TransientFacts {
    pub(super) cha_epoch_verified: bool,
    pub(super) cached_fields: AHashMap<(Value, i32), Value>,
    pub(super) known_non_null_locals: AHashSet<usize>,
}

/// Intra-procedural state for V8-style write-barrier elision and dominator-tree SSA fact
/// propagation (`known_non_null`, `known_array_length`, `known_type_id`, `cha_verified_receivers`).
#[derive(Default)]
pub(super) struct BarrierElisionState {
    fresh_young: AHashSet<Value>,
    unescaped_fresh: AHashSet<Value>,
    fresh_written_fields: AHashSet<(Value, u32)>,
    dirty_slots: AHashSet<(Value, u32)>,
    known_non_null: AHashSet<Value>,
    known_non_null_locals: AHashSet<usize>,
    val_local_slot: AHashMap<Value, usize>,
    known_nulls: AHashSet<Value>,
    known_array_length: AHashMap<Value, Value>,
    known_type_id: AHashMap<Value, u32>,
    known_type_id_set: AHashMap<Value, Vec<u32>>,
    cha_verified_receivers: AHashSet<Value>,
    /// Single-threaded `wasm32` optimization: `true` after `cha_valid != 0` has been verified and
    /// no call, safepoint, or runtime helper capable of class loading has executed since.
    cha_epoch_verified: bool,
    /// Sticky flag recording whether `on_safepoint_or_call()` occurred anywhere in the current scope
    /// (used to preserve caller `cha_epoch_verified` across pure/call-free inlined callees).
    any_safepoint_or_call: bool,
    /// Intra-block / single-predecessor plain instance field load cache `(obj, byte_offset) -> val`.
    cached_fields: AHashMap<(Value, i32), Value>,
}

impl BarrierElisionState {
    pub(super) fn snapshot_immutable(&self) -> ImmutableFacts {
        ImmutableFacts {
            known_non_null: self.known_non_null.clone(),
            known_nulls: self.known_nulls.clone(),
            known_array_length: self.known_array_length.clone(),
            known_type_id: self.known_type_id.clone(),
            known_type_id_set: self.known_type_id_set.clone(),
            cha_verified_receivers: self.cha_verified_receivers.clone(),
        }
    }

    pub(super) fn snapshot_transient(&self) -> TransientFacts {
        TransientFacts {
            cha_epoch_verified: self.cha_epoch_verified,
            cached_fields: self.cached_fields.clone(),
            known_non_null_locals: self.known_non_null_locals.clone(),
        }
    }

    pub(super) fn restore_from_dominator(&mut self, dom: &ImmutableFacts) {
        self.fresh_young.clear();
        self.unescaped_fresh.clear();
        self.fresh_written_fields.clear();
        self.dirty_slots.clear();
        self.cha_epoch_verified = false;
        self.cached_fields.clear();
        self.val_local_slot.clear();
        self.known_non_null_locals.clear();
        self.known_non_null.clone_from(&dom.known_non_null);
        self.known_nulls.clone_from(&dom.known_nulls);
        self.known_array_length.clone_from(&dom.known_array_length);
        self.known_type_id.clone_from(&dom.known_type_id);
        self.known_type_id_set.clone_from(&dom.known_type_id_set);
        self.cha_verified_receivers
            .clone_from(&dom.cha_verified_receivers);
    }

    pub(super) fn restore_transient(&mut self, trans: &TransientFacts) {
        self.cha_epoch_verified = trans.cha_epoch_verified;
        self.cached_fields.clone_from(&trans.cached_fields);
        self.known_non_null_locals
            .clone_from(&trans.known_non_null_locals);
    }

    #[cfg(test)]
    pub(super) fn on_block_boundary(&mut self) {
        self.fresh_young.clear();
        self.unescaped_fresh.clear();
        self.fresh_written_fields.clear();
        self.dirty_slots.clear();
        self.known_non_null.clear();
        self.known_array_length.clear();
        self.known_type_id.clear();
        self.known_type_id_set.clear();
        self.cha_verified_receivers.clear();
        self.cha_epoch_verified = false;
        self.cached_fields.clear();
    }

    pub(super) fn on_safepoint_or_call(&mut self) {
        self.fresh_young.clear();
        self.unescaped_fresh.clear();
        self.fresh_written_fields.clear();
        self.dirty_slots.clear();
        self.cha_epoch_verified = false;
        self.any_safepoint_or_call = true;
        self.cached_fields.clear();
    }

    pub(super) fn had_safepoint_or_call(&self) -> bool {
        self.any_safepoint_or_call
    }

    pub(super) fn record_cha_epoch_verified(&mut self) {
        self.cha_epoch_verified = true;
    }

    pub(super) fn is_cha_epoch_verified(&self) -> bool {
        self.cha_epoch_verified
    }

    pub(super) fn record_field_load(&mut self, obj: Value, offset: i32, val: Value) {
        self.cached_fields.insert((obj, offset), val);
    }

    pub(super) fn known_field_load(&self, obj: Value, offset: i32) -> Option<Value> {
        self.cached_fields.get(&(obj, offset)).copied()
    }

    pub(super) fn invalidate_field_offset(&mut self, offset: i32) {
        self.cached_fields.retain(|&(_, off), _| off != offset);
    }

    pub(super) fn invalidate_all_fields(&mut self) {
        self.cached_fields.clear();
    }

    pub(super) fn record_fresh_young(&mut self, obj: Value) {
        self.fresh_young.insert(obj);
        self.unescaped_fresh.insert(obj);
        self.known_non_null.insert(obj);
    }

    pub(super) fn record_non_null(&mut self, obj: Value) {
        self.known_non_null.insert(obj);
        if let Some(&slot) = self.val_local_slot.get(&obj) {
            self.known_non_null_locals.insert(slot);
        }
    }

    pub(super) fn record_aload(&mut self, slot: usize, val: Value) {
        self.val_local_slot.insert(val, slot);
        if self.known_non_null_locals.contains(&slot) {
            self.known_non_null.insert(val);
        }
    }

    pub(super) fn record_astore(&mut self, slot: usize, val: Value) {
        self.val_local_slot.retain(|_, s| *s != slot);
        if self.known_non_null.contains(&val) {
            self.known_non_null_locals.insert(slot);
        } else {
            self.known_non_null_locals.remove(&slot);
        }
    }

    pub(super) fn record_known_null(&mut self, val: Value) {
        self.known_nulls.insert(val);
    }

    pub(super) fn is_known_non_null(&self, obj: Value) -> bool {
        self.known_non_null.contains(&obj)
    }

    pub(super) fn record_array_length(&mut self, arr: Value, len: Value) {
        self.known_array_length.entry(arr).or_insert(len);
    }

    pub(super) fn known_array_length(&self, arr: Value) -> Option<Value> {
        self.known_array_length.get(&arr).copied()
    }

    pub(super) fn record_type_id(&mut self, obj: Value, tid: u32) {
        self.known_type_id.insert(obj, tid);
        self.known_type_id_set.remove(&obj);
    }

    pub(super) fn known_type_id(&self, obj: Value) -> Option<u32> {
        self.known_type_id.get(&obj).copied()
    }

    pub(super) fn record_type_id_set(&mut self, obj: Value, tids: &[u32]) {
        if tids.len() == 1 {
            self.record_type_id(obj, tids[0]);
        } else if !tids.is_empty() && !self.known_type_id.contains_key(&obj) {
            self.known_type_id_set.insert(obj, tids.to_vec());
        }
    }

    pub(super) fn known_type_id_set(&self, obj: Value) -> Option<&[u32]> {
        self.known_type_id_set.get(&obj).map(Vec::as_slice)
    }

    pub(super) fn record_cha_verified(&mut self, obj: Value) {
        self.cha_verified_receivers.insert(obj);
    }

    pub(super) fn is_cha_verified(&self, obj: Value) -> bool {
        self.cha_verified_receivers.contains(&obj)
    }

    fn can_elide_satb_and_record_write(
        &mut self,
        owner_obj: Value,
        const_offset: Option<u32>,
        new_val: Value,
    ) -> bool {
        let elide = if let Some(off) = const_offset {
            self.unescaped_fresh.contains(&owner_obj)
                && self.fresh_written_fields.insert((owner_obj, off))
        } else {
            // A dynamic-offset store may write any field of `owner_obj`; stop assuming
            // remaining fields of `owner_obj` are untouched `null`.
            self.unescaped_fresh.remove(&owner_obj);
            false
        };
        // Once `new_val` is stored into any heap slot, treat it as escaped for subsequent stores.
        self.unescaped_fresh.remove(&new_val);
        elide
    }

    fn can_elide_card_mark_and_record(
        &mut self,
        owner_obj: Value,
        const_offset: Option<u32>,
        new_val: Value,
    ) -> bool {
        if self.fresh_young.contains(&owner_obj) || self.known_nulls.contains(&new_val) {
            return true;
        }
        if let Some(off) = const_offset
            && !self.dirty_slots.insert((owner_obj, off))
        {
            return true;
        }
        false
    }

    pub(super) fn seed_for_inline(
        &self,
        typed_args: &[(crate::control_flow_graph::StackType, Value)],
    ) -> Self {
        let mut child = Self {
            cha_epoch_verified: self.cha_epoch_verified,
            ..Self::default()
        };
        for &(kind, val) in typed_args {
            if !matches!(kind, crate::control_flow_graph::StackType::Reference) {
                continue;
            }
            if self.fresh_young.contains(&val) {
                child.fresh_young.insert(val);
            }
            if self.unescaped_fresh.contains(&val) {
                child.unescaped_fresh.insert(val);
                for &(obj, off) in &self.fresh_written_fields {
                    if obj == val {
                        child.fresh_written_fields.insert((obj, off));
                    }
                }
            }
            if self.known_non_null.contains(&val) {
                child.known_non_null.insert(val);
            }
            if self.known_nulls.contains(&val) {
                child.known_nulls.insert(val);
            }
            if let Some(&len) = self.known_array_length.get(&val) {
                child.known_array_length.insert(val, len);
            }
            if let Some(&tid) = self.known_type_id.get(&val) {
                child.known_type_id.insert(val, tid);
            }
            if let Some(tids) = self.known_type_id_set.get(&val) {
                child.known_type_id_set.insert(val, tids.clone());
            }
            if self.cha_verified_receivers.contains(&val) {
                child.cha_verified_receivers.insert(val);
            }
            for &(obj, off) in &self.dirty_slots {
                if obj == val {
                    child.dirty_slots.insert((obj, off));
                }
            }
            for (&(obj, off), &cached) in &self.cached_fields {
                if obj == val {
                    child.cached_fields.insert((obj, off), cached);
                }
            }
        }
        child
    }
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent per-function codegen flags carried through IR lowering"
)]
struct EmitCtx<'a> {
    isa: CompileTarget<'a>,
    ptr_type: Type,
    abi: AbiLayout,
    heap: FlatHeapAbi,
    constant_pool: &'a ConstantPool<'a>,
    exception_table: &'a [ExceptionTableEntry],
    helpers: &'a FastHelpers,
    shadow: &'a ShadowState,
    ctx_ptr: Value,
    class_ptr: Value,
    method_ptr: Value,
    declaring_class_ptr: usize,
    declaring_method_ptr: usize,
    ic_table_ptr: Value,
    safepoint_flag_ptr: Option<Value>,
    wasm_coop_chunk: Option<(Variable, Variable)>,
    satb_active_ptr: Option<Value>,
    card_table_bias: Option<Value>,
    arena_base: Option<Value>,
    arena_len: Option<Value>,
    has_calls: bool,
    has_monitors: bool,
    /// Original receiver object locked by an instance `ACC_SYNCHRONIZED` entry prologue (kept alive
    /// across `CoopYield` / deopt snapshots even after bytecode's last read of local slot 0).
    sync_monitor_obj: Option<Value>,
    max_locals: usize,
    param_slots: Vec<(usize, crate::control_flow_graph::StackType)>,
    deopt_local_types: AHashMap<usize, Vec<(u16, FastValueKind)>>,
    tail_call: Option<TailCallTarget>,
    block_terminated_override: bool,
    rce_elided_bcis: AHashSet<usize>,
    epilogue_block: Block,
    epilogue_no_unlock_block: Block,
    return_block: Block,
    return_emitted: bool,
    call_args_slot: Option<StackSlot>,
    deopt_vals_slot: &'a mut Option<StackSlot>,
    direct_sigs: [SigRef; MAX_REG_ARGS + 2],
    pending_dispatches: &'a mut Vec<PendingExceptionDispatch>,
    shared_dispatch_blocks: AHashMap<Vec<usize>, Block>,
    direct_npe_handlers: AHashMap<usize, Block>,
    direct_aioobe_handlers: AHashMap<usize, Block>,
    outer_direct_npe: Option<Block>,
    outer_direct_aioobe: Option<Block>,
    throw_policy: ThrowPolicy<'a>,
    ic_table: &'a FastIcTable,
    method_kind_flags: i32,
    emit_final_freeze: bool,
    return_base_type: Option<BaseType>,
    has_return_type: bool,
    coop_yield_block: Option<(Block, bool)>,
    scope_id: usize,
    /// Bytecode offset where execution enters this scope (`0` for normal/inlined, `osr_bci` for OSR).
    entry_bci: usize,
    /// Whether the caller already switched `builder` to `blocks[&0]` before calling `emit_bytecode_loop`.
    entry_block_switched: bool,
    cursors: &'a mut IcCursors,
    call_site_locations: &'a mut Vec<(usize, usize, u32)>,
    deopt_sites: &'a mut Vec<DeoptSite>,
    deopt_chain: &'a [ActiveDeoptParent],
    inliner: &'a dyn InlineProvider,
    inline_plan: &'a AHashMap<(usize, usize), InlinePlanEntry>,
    scope_analyses: &'a AHashMap<usize, pipeline::BytecodeAnalysis>,
    ea_plan: &'a ea::EaPlan,
    virtual_objs: &'a AHashMap<ea::AllocKey, VirtualObject>,
    barrier_elision: BarrierElisionState,
    /// `true` while lowering an instruction inside a cold (`catch` or `athrow`-only) region so
    /// internal blocks are marked cold via `set_cold_block`.
    in_cold_bytecode: bool,
    /// `true` while lowering an instruction inside an `athrow`-only error tail (`!reaches_return`)
    /// so calls/allocs/ICs emit compact slow-only paths without bloated inline caches.
    in_throw_only_bytecode: bool,
}

impl EmitCtx<'_> {
    fn next_alloc_ic(&mut self, builder: &mut FunctionBuilder<'_>) -> Result<Value> {
        let ptr = self
            .ic_table
            .allocs
            .get(self.cursors.alloc)
            .ok_or_else(|| InternalError("alloc IC index overflow".to_owned()))?;
        self.cursors.alloc += 1;
        Ok(builder
            .ins()
            .iconst(self.ptr_type, std::ptr::from_ref(ptr) as usize as i64))
    }

    fn next_field_ic(&mut self, builder: &mut FunctionBuilder<'_>) -> Result<Value> {
        let ptr = self
            .ic_table
            .fields
            .get(self.cursors.field)
            .ok_or_else(|| InternalError("field IC index overflow".to_owned()))?;
        self.cursors.field += 1;
        Ok(builder
            .ins()
            .iconst(self.ptr_type, std::ptr::from_ref(ptr) as usize as i64))
    }

    fn next_static_ic(&mut self, builder: &mut FunctionBuilder<'_>) -> Result<Value> {
        let ptr = self
            .ic_table
            .statics
            .get(self.cursors.static_slot)
            .ok_or_else(|| InternalError("static IC index overflow".to_owned()))?;
        self.cursors.static_slot += 1;
        Ok(builder
            .ins()
            .iconst(self.ptr_type, std::ptr::from_ref(ptr) as usize as i64))
    }

    fn next_type_check_ic(&mut self, builder: &mut FunctionBuilder<'_>) -> Result<Value> {
        let ptr = self
            .ic_table
            .type_checks
            .get(self.cursors.type_check)
            .ok_or_else(|| InternalError("type-check IC index overflow".to_owned()))?;
        self.cursors.type_check += 1;
        Ok(builder
            .ins()
            .iconst(self.ptr_type, std::ptr::from_ref(ptr) as usize as i64))
    }

    fn next_aastore_ic(&mut self, builder: &mut FunctionBuilder<'_>) -> Result<Value> {
        let ptr = self
            .ic_table
            .aastores
            .get(self.cursors.aastore)
            .ok_or_else(|| InternalError("aastore IC index overflow".to_owned()))?;
        self.cursors.aastore += 1;
        Ok(builder
            .ins()
            .iconst(self.ptr_type, std::ptr::from_ref(ptr) as usize as i64))
    }

    fn next_ldc_ic(&mut self, builder: &mut FunctionBuilder<'_>) -> Result<Value> {
        let ptr = self
            .ic_table
            .ldcs
            .get(self.cursors.ldc)
            .ok_or_else(|| InternalError("ldc IC index overflow".to_owned()))?;
        self.cursors.ldc += 1;
        Ok(builder
            .ins()
            .iconst(self.ptr_type, std::ptr::from_ref(ptr) as usize as i64))
    }

    fn next_call_ic(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        initial_state: u32,
        bci: usize,
        guarded_miss: bool,
    ) -> Result<Value> {
        let ptr = self
            .ic_table
            .calls
            .get(self.cursors.call)
            .ok_or_else(|| InternalError("call IC index overflow".to_owned()))?;
        ptr.state.store(initial_state, Ordering::Relaxed);
        if guarded_miss {
            ptr.mark_guarded_miss();
        }
        self.call_site_locations
            .push((self.scope_id, self.declaring_method_ptr, bci as u32));
        self.cursors.call += 1;
        Ok(builder
            .ins()
            .iconst(self.ptr_type, std::ptr::from_ref(ptr) as usize as i64))
    }

    /// Consumes and resets `block_terminated_override` (set by tail self-call lowering).
    #[inline]
    pub(super) fn take_terminated(&mut self) -> bool {
        std::mem::take(&mut self.block_terminated_override)
    }

    /// Emits a cold Register-VM deoptimization trap (`DEOPT_TRAP`) serializing the active
    /// outer->inner frame chain (locals + operand stack) and transferring control to
    /// `epilogue_block` with the result returned by the Stage-3 Register VM.
    pub(super) fn emit_deopt_trap(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        cur_class_ptr: usize,
        cur_method_ptr: usize,
        cur_locals: &[(u16, FastValueKind, Value)],
        cur_stack: &[(FastValueKind, Value)],
        bci: usize,
        reason: DeoptReason,
        leaf_prev: Option<Value>,
    ) {
        let mut frames = Vec::with_capacity(self.deopt_chain.len() + 1);
        let mut flat_vals: Vec<Value> = Vec::new();
        let mut zero_i64: Option<Value> = None;
        for parent in self.deopt_chain {
            let mut local_descs = Vec::with_capacity(parent.locals.len());
            for &(idx, kind, opt_v) in &parent.locals {
                local_descs.push((idx, kind));
                let encoded = match opt_v {
                    Some(raw_v) => encode_stack_value_to_u64(builder, kind, raw_v),
                    None => *zero_i64.get_or_insert_with(|| builder.ins().iconst(types::I64, 0)),
                };
                flat_vals.push(encoded);
            }
            let mut stack_descs = Vec::with_capacity(parent.stack.len());
            for &(kind, raw_v) in &parent.stack {
                stack_descs.push(kind);
                flat_vals.push(encode_stack_value_to_u64(builder, kind, raw_v));
            }
            frames.push(DeoptFrameDesc {
                class_ptr: parent.class_ptr,
                method_ptr: parent.method_ptr,
                bci: parent.caller_bci,
                locals: local_descs.into_boxed_slice(),
                stack: stack_descs.into_boxed_slice(),
                has_return_type: parent.has_return_type,
            });
        }
        let mut cur_local_descs = Vec::with_capacity(cur_locals.len());
        for &(idx, kind, v) in cur_locals {
            cur_local_descs.push((idx, kind));
            flat_vals.push(v);
        }
        let mut cur_stack_descs = Vec::with_capacity(cur_stack.len());
        for &(kind, v) in cur_stack {
            cur_stack_descs.push(kind);
            flat_vals.push(v);
        }
        frames.push(DeoptFrameDesc {
            class_ptr: cur_class_ptr,
            method_ptr: cur_method_ptr,
            bci: bci as u32,
            locals: cur_local_descs.into_boxed_slice(),
            stack: cur_stack_descs.into_boxed_slice(),
            has_return_type: self.has_return_type,
        });
        let site_id = self.deopt_sites.len() as i64;
        self.deopt_sites.push(DeoptSite {
            frames: frames.into_boxed_slice(),
            reason,
        });

        let ptr_type = builder.func.dfg.value_type(self.ctx_ptr);
        let vals_ptr = if flat_vals.is_empty() {
            builder.ins().iconst(ptr_type, 0)
        } else {
            let need_bytes = (flat_vals.len() * 8) as u32;
            let slot = if let Some(existing) = *self.deopt_vals_slot {
                let data = &mut builder.func.sized_stack_slots[existing];
                if data.size < need_bytes {
                    data.size = need_bytes;
                }
                existing
            } else {
                let fresh = builder.create_sized_stack_slot(StackSlotData::new(
                    StackSlotKind::ExplicitSlot,
                    need_bytes,
                    3,
                ));
                *self.deopt_vals_slot = Some(fresh);
                fresh
            };
            for (i, &val) in flat_vals.iter().enumerate() {
                builder
                    .ins()
                    .stack_store(ptr_type, val, slot, (i * 8) as i32);
            }
            builder.ins().stack_addr(ptr_type, slot, 0)
        };
        let site_v = builder.ins().iconst(types::I32, site_id);
        let nvals_v = builder.ins().iconst(types::I32, flat_vals.len() as i64);
        let call = builder.ins().call(
            self.helpers.deopt_trap,
            &[self.ctx_ptr, site_v, self.ic_table_ptr, vals_ptr, nvals_v],
        );
        let ret = builder.inst_results(call)[0];
        self.shadow.unlink_if_leaf(builder, leaf_prev);
        let exit_blk = if reason == DeoptReason::CoopYield {
            self.epilogue_no_unlock_block
        } else {
            self.epilogue_block
        };
        builder.ins().jump(exit_blk, &[BlockArg::Value(ret)]);
    }

    /// Captures raw (un-encoded) live local SSA values at `resume_bci` without emitting any
    /// conversion or constant instructions on the hot path. Encoding is deferred into cold
    /// `emit_deopt_trap` blocks.
    pub(super) fn snapshot_deopt_locals_raw(
        &self,
        builder: &mut FunctionBuilder<'_>,
        locals: &LocalVariables,
        resume_bci: usize,
        fallback_bci: usize,
    ) -> Vec<(u16, FastValueKind, Option<Value>)> {
        let Some(slot_kinds) = self
            .deopt_local_types
            .get(&resume_bci)
            .or_else(|| self.deopt_local_types.get(&fallback_bci))
        else {
            return self.sync_monitor_obj.map_or_else(Vec::new, |mon| {
                vec![(u16::MAX, FastValueKind::Object, Some(mon))]
            });
        };
        let live_refs: AHashSet<usize> = self
            .shadow
            .liveness
            .at(resume_bci)
            .or_else(|_| self.shadow.liveness.at(fallback_bci))
            .map_or_else(|_| AHashSet::default(), Iterator::collect);
        let mut raw_locals =
            Vec::with_capacity(slot_kinds.len() + usize::from(self.sync_monitor_obj.is_some()));
        let mut saved_sync_monitor = false;
        for &(slot, slot_kind) in slot_kinds {
            let val = if slot == 0
                && slot_kind == FastValueKind::Object
                && !live_refs.contains(&0)
                && let Some(mon) = self.sync_monitor_obj
            {
                // Preserve the original `ACC_SYNCHRONIZED` receiver in dead slot 0 so cooperative
                // resume re-attaches `sync_monitor` instead of leaking the monitor lock.
                saved_sync_monitor = true;
                Some(mon)
            } else if slot_kind == FastValueKind::Object && !live_refs.contains(&usize::from(slot))
            {
                None
            } else {
                locals.get_by_kind(builder, usize::from(slot), slot_kind)
            };
            raw_locals.push((slot, slot_kind, val));
        }
        if !saved_sync_monitor && let Some(mon) = self.sync_monitor_obj {
            raw_locals.push((u16::MAX, FastValueKind::Object, Some(mon)));
        }
        raw_locals
    }

    /// Captures all live locals at `resume_bci` (zeroing dead reference slots) for cooperative
    /// continuation or deoptimization frame reconstruction.
    pub(super) fn snapshot_deopt_locals(
        &self,
        builder: &mut FunctionBuilder<'_>,
        locals: &LocalVariables,
        resume_bci: usize,
        fallback_bci: usize,
    ) -> Vec<(u16, FastValueKind, Value)> {
        let Some(slot_kinds) = self
            .deopt_local_types
            .get(&resume_bci)
            .or_else(|| self.deopt_local_types.get(&fallback_bci))
        else {
            return self.sync_monitor_obj.map_or_else(Vec::new, |mon| {
                vec![(
                    u16::MAX,
                    FastValueKind::Object,
                    encode_stack_value_to_u64(builder, FastValueKind::Object, mon),
                )]
            });
        };
        let live_refs: AHashSet<usize> = self
            .shadow
            .liveness
            .at(resume_bci)
            .or_else(|_| self.shadow.liveness.at(fallback_bci))
            .map_or_else(|_| AHashSet::default(), Iterator::collect);
        let zero_i64 = builder.ins().iconst(types::I64, 0);
        let mut encoded_locals =
            Vec::with_capacity(slot_kinds.len() + usize::from(self.sync_monitor_obj.is_some()));
        let mut saved_sync_monitor = false;
        for &(slot, slot_kind) in slot_kinds {
            let encoded = if slot == 0
                && slot_kind == FastValueKind::Object
                && !live_refs.contains(&0)
                && let Some(mon) = self.sync_monitor_obj
            {
                saved_sync_monitor = true;
                encode_stack_value_to_u64(builder, FastValueKind::Object, mon)
            } else if slot_kind == FastValueKind::Object && !live_refs.contains(&usize::from(slot))
            {
                zero_i64
            } else if let Some(val) = locals.get_by_kind(builder, usize::from(slot), slot_kind) {
                encode_stack_value_to_u64(builder, slot_kind, val)
            } else {
                zero_i64
            };
            encoded_locals.push((slot, slot_kind, encoded));
        }
        if !saved_sync_monitor && let Some(mon) = self.sync_monitor_obj {
            encoded_locals.push((
                u16::MAX,
                FastValueKind::Object,
                encode_stack_value_to_u64(builder, FastValueKind::Object, mon),
            ));
        }
        encoded_locals
    }

    /// Opens a shared cooperative-yield capture target block for multi-path instructions (such as
    /// `CallIc` or `IndyIc` dispatch) on `wasm32`. No-op on native 64-bit targets.
    pub(super) fn begin_coop_site(&mut self, builder: &mut FunctionBuilder<'_>) {
        if self.abi.is_wasm32 {
            let blk = builder.create_block();
            builder.set_cold_block(blk);
            self.coop_yield_block = Some((blk, false));
        }
    }

    /// Emits the deferred cooperative-yield capture block opened by [`Self::begin_coop_site`]
    /// using the post-pop, pre-push `stack` state at `bci`.
    pub(super) fn finish_coop_site(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        locals: &LocalVariables,
        stack: &crate::operand_stack::OperandStack,
        bci: usize,
    ) {
        let Some((coop_blk, used)) = self.coop_yield_block.take() else {
            return;
        };
        builder.seal_block(coop_blk);
        if !used {
            return;
        }
        builder.switch_to_block(coop_blk);
        let encoded_locals = self.snapshot_deopt_locals(builder, locals, bci, bci);
        let encoded_stack: Vec<(FastValueKind, Value)> = stack
            .snapshot_typed(builder)
            .into_iter()
            .map(|(sk, sv)| (sk, encode_stack_value_to_u64(builder, sk, sv)))
            .collect();
        self.emit_deopt_trap(
            builder,
            self.declaring_class_ptr,
            self.declaring_method_ptr,
            &encoded_locals,
            &encoded_stack,
            bci,
            DeoptReason::CoopYield,
            None,
        );
    }

    /// Emits a cooperative-yield capture right at a `wasm32` backedge safepoint (`target_pc`) when
    /// `ctx.pending_exception != 0`.
    pub(super) fn emit_coop_backedge_capture(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        locals: &LocalVariables,
        stack_snapshot: &[(FastValueKind, Value)],
        target_pc: usize,
    ) {
        let pend = builder.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            self.ctx_ptr,
            self.abi.ctx_pending_exception,
        );
        let is_coop = builder.ins().icmp_imm_u(
            IntCC::Equal,
            pend,
            i64::try_from(FastJitContext::COOP_YIELD_SENTINEL).unwrap_or(2),
        );
        let coop_blk = builder.create_block();
        let host_blk = builder.create_block();
        builder.set_cold_block(coop_blk);
        builder.set_cold_block(host_blk);
        builder.ins().brif(is_coop, coop_blk, &[], host_blk, &[]);
        builder.seal_block(coop_blk);
        builder.seal_block(host_blk);

        builder.switch_to_block(coop_blk);
        let encoded_locals = self.snapshot_deopt_locals(builder, locals, target_pc, target_pc);
        self.emit_deopt_trap(
            builder,
            self.declaring_class_ptr,
            self.declaring_method_ptr,
            &encoded_locals,
            stack_snapshot,
            target_pc,
            DeoptReason::CoopYield,
            None,
        );

        builder.switch_to_block(host_blk);
        let zero = builder.ins().iconst(types::I64, 0);
        builder
            .ins()
            .jump(self.epilogue_block, &[BlockArg::Value(zero)]);
    }

    fn next_indy_ic(&mut self, builder: &mut FunctionBuilder<'_>) -> Result<Value> {
        let ptr = self
            .ic_table
            .indys
            .get(self.cursors.indy)
            .ok_or_else(|| InternalError("indy IC index overflow".to_owned()))?;
        self.cursors.indy += 1;
        Ok(builder
            .ins()
            .iconst(self.ptr_type, std::ptr::from_ref(ptr) as usize as i64))
    }

    fn throw_target(&mut self, builder: &mut FunctionBuilder<'_>, bci: usize) -> Block {
        match &mut self.throw_policy {
            ThrowPolicy::Local { fallback } => {
                let pc_u16 = u16::try_from(bci).unwrap_or(u16::MAX);
                let matching: Vec<usize> = self
                    .exception_table
                    .iter()
                    .enumerate()
                    .filter_map(|(i, e)| e.range_pc.contains(&pc_u16).then_some(i))
                    .collect();
                if !matching.is_empty() {
                    if let Some(&existing) = self.shared_dispatch_blocks.get(&matching) {
                        return existing;
                    }
                    let dispatch = builder.create_block();
                    self.shared_dispatch_blocks
                        .insert(matching.clone(), dispatch);
                    self.pending_dispatches.push(PendingExceptionDispatch {
                        dispatch_block: dispatch,
                        bci,
                        matching_entries: Some(matching),
                    });
                    dispatch
                } else if let Some(slot) = fallback {
                    *slot.get_or_insert_with(|| builder.create_block())
                } else {
                    self.epilogue_block
                }
            }
            ThrowPolicy::DirectEpilogue => self.epilogue_block,
            ThrowPolicy::LazyDispatch(slot) => *slot.get_or_insert_with(|| builder.create_block()),
        }
    }

    /// Returns a direct dead-exception handler block for a local `NullPointerException` at `bci`
    /// (zero FFI calls, zero shadow-frame spills) when provably caught with an unused exception ref.
    pub(super) fn direct_npe_handler(&self, bci: usize) -> Option<Block> {
        if let Some(&blk) = self.direct_npe_handlers.get(&bci) {
            return Some(blk);
        }
        let pc_u16 = u16::try_from(bci).unwrap_or(u16::MAX);
        if !self
            .exception_table
            .iter()
            .any(|e| e.range_pc.contains(&pc_u16))
        {
            return self.outer_direct_npe;
        }
        None
    }

    /// Returns a direct dead-exception handler block for a local `ArrayIndexOutOfBoundsException`
    /// at `bci` (zero FFI calls, zero shadow-frame spills) when provably caught with an unused ref.
    pub(super) fn direct_aioobe_handler(&self, bci: usize) -> Option<Block> {
        if let Some(&blk) = self.direct_aioobe_handlers.get(&bci) {
            return Some(blk);
        }
        let pc_u16 = u16::try_from(bci).unwrap_or(u16::MAX);
        if self.exception_table.is_empty() {
            return self.outer_direct_aioobe;
        }
        // Even if this scope catches unrelated exceptions (e.g. `NullPointerException` in
        // `LazyCodeBlockMemory`), an `AIOOBE` still propagates directly to the outer handler if no
        // local covering entry can match `ArrayIndexOutOfBoundsException`.
        let local_may_catch = self.exception_table.iter().any(|e| {
            if !e.range_pc.contains(&pc_u16) {
                return false;
            }
            if e.catch_type == 0 {
                return true;
            }
            let Ok(name) = self.constant_pool.try_get_class(e.catch_type) else {
                return true;
            };
            !matches!(
                name.as_bytes(),
                b"java/lang/NullPointerException"
                    | b"java/lang/ArithmeticException"
                    | b"java/lang/ClassCastException"
                    | b"java/lang/IllegalArgumentException"
                    | b"java/lang/IllegalStateException"
            )
        });
        if !local_may_catch {
            return self.outer_direct_aioobe;
        }
        None
    }

    fn jump_to_throw(&mut self, builder: &mut FunctionBuilder<'_>, bci: usize) {
        let target = self.throw_target(builder, bci);
        if target == self.epilogue_block {
            let zero = builder.ins().iconst(types::I64, 0);
            builder.ins().jump(target, &[BlockArg::Value(zero)]);
        } else {
            builder.ins().jump(target, &[]);
        }
    }

    fn emit_pending_exception_check(&mut self, builder: &mut FunctionBuilder<'_>, bci: usize) {
        let exc = builder.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            self.ctx_ptr,
            self.abi.ctx_pending_exception,
        );
        let cont = builder.create_block();
        if self.in_cold_bytecode {
            builder.set_cold_block(cont);
        }
        if let Some((coop_blk, ref mut used)) = self.coop_yield_block {
            *used = true;
            let exc_check = builder.create_block();
            builder.set_cold_block(exc_check);
            builder.ins().brif(exc, exc_check, &[], cont, &[]);
            builder.seal_block(exc_check);
            builder.switch_to_block(exc_check);
            let is_coop = builder.ins().icmp_imm_u(
                IntCC::Equal,
                exc,
                i64::try_from(FastJitContext::COOP_YIELD_SENTINEL).unwrap_or(2),
            );
            let target = self.throw_target(builder, bci);
            if target == self.epilogue_block {
                let zero = builder.ins().iconst(types::I64, 0);
                builder
                    .ins()
                    .brif(is_coop, coop_blk, &[], target, &[BlockArg::Value(zero)]);
            } else {
                builder.ins().brif(is_coop, coop_blk, &[], target, &[]);
            }
        } else {
            let target = self.throw_target(builder, bci);
            if target == self.epilogue_block {
                let zero = builder.ins().iconst(types::I64, 0);
                builder
                    .ins()
                    .brif(exc, target, &[BlockArg::Value(zero)], cont, &[]);
            } else {
                builder.ins().brif(exc, target, &[], cont, &[]);
            }
        }
        builder.seal_block(cont);
        builder.switch_to_block(cont);
    }

    /// Emits a pending-exception check with inline cooperative-yield continuation capture on
    /// `wasm32` (for single-site helpers like `getfield_slow`/`alloc_object_slow`/`monitorenter`).
    /// On native 64-bit targets this is identical to [`Self::emit_pending_exception_check`].
    fn emit_pending_exception_check_coop(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        locals: &LocalVariables,
        stack: &crate::operand_stack::OperandStack,
        bci: usize,
    ) {
        if !self.abi.is_wasm32 {
            self.emit_pending_exception_check(builder, bci);
            return;
        }
        let exc = builder.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            self.ctx_ptr,
            self.abi.ctx_pending_exception,
        );
        let cont = builder.create_block();
        if self.in_cold_bytecode {
            builder.set_cold_block(cont);
        }
        let exc_check = builder.create_block();
        let coop_blk = builder.create_block();
        builder.set_cold_block(exc_check);
        builder.set_cold_block(coop_blk);
        builder.ins().brif(exc, exc_check, &[], cont, &[]);
        builder.seal_block(exc_check);

        builder.switch_to_block(exc_check);
        let is_coop = builder.ins().icmp_imm_u(
            IntCC::Equal,
            exc,
            i64::try_from(FastJitContext::COOP_YIELD_SENTINEL).unwrap_or(2),
        );
        let target = self.throw_target(builder, bci);
        if target == self.epilogue_block {
            let zero = builder.ins().iconst(types::I64, 0);
            builder
                .ins()
                .brif(is_coop, coop_blk, &[], target, &[BlockArg::Value(zero)]);
        } else {
            builder.ins().brif(is_coop, coop_blk, &[], target, &[]);
        }
        builder.seal_block(coop_blk);

        builder.switch_to_block(coop_blk);
        let encoded_locals = self.snapshot_deopt_locals(builder, locals, bci, bci);
        let encoded_stack: Vec<(FastValueKind, Value)> = stack
            .snapshot_typed(builder)
            .into_iter()
            .map(|(sk, sv)| (sk, encode_stack_value_to_u64(builder, sk, sv)))
            .collect();
        self.emit_deopt_trap(
            builder,
            self.declaring_class_ptr,
            self.declaring_method_ptr,
            &encoded_locals,
            &encoded_stack,
            bci,
            DeoptReason::CoopYield,
            None,
        );

        builder.seal_block(cont);
        builder.switch_to_block(cont);
    }

    /// Emits a cold null check on `obj`; on null, spills shadow roots, calls `throw_npe`, and
    /// dispatches to exception handler / epilogue. Elided when `obj` is provably non-null.
    fn emit_null_check(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        locals: &LocalVariables,
        stack_refs: &[Value],
        obj: Value,
        bci: usize,
    ) -> Result<()> {
        if self.barrier_elision.is_known_non_null(obj) {
            return Ok(());
        }
        if let Some(handler_blk) = self.direct_npe_handler(bci) {
            let ok_block = builder.create_block();
            if self.in_cold_bytecode {
                builder.set_cold_block(ok_block);
            }
            let null_exc = builder.ins().iconst(self.ptr_type, 0);
            builder.ins().brif(
                obj,
                ok_block,
                &[],
                handler_blk,
                &[BlockArg::Value(null_exc)],
            );
            builder.seal_block(ok_block);
            builder.switch_to_block(ok_block);
            return Ok(());
        }
        let ok_block = builder.create_block();
        let null_block = builder.create_block();
        if self.in_cold_bytecode {
            builder.set_cold_block(ok_block);
        }
        builder.set_cold_block(null_block);
        builder.ins().brif(obj, ok_block, &[], null_block, &[]);
        builder.seal_block(ok_block);
        builder.seal_block(null_block);
        builder.switch_to_block(null_block);
        let leaf_prev = self
            .shadow
            .spill_and_link(builder, locals, stack_refs, &[], bci)?;
        let bci_v = builder.ins().iconst(types::I32, bci as i64);
        builder
            .ins()
            .call(self.helpers.throw_npe, &[self.ctx_ptr, bci_v]);
        self.shadow.unlink_if_leaf(builder, leaf_prev);
        self.jump_to_throw(builder, bci);
        builder.switch_to_block(ok_block);
        Ok(())
    }

    /// Emits an inline reference write barrier (SATB pre-write check + relaxed flat card mark
    /// with non-arena / External LOS fallback) surrounding `new_val` into `slot_addr` of
    /// `owner_obj`, applying fresh-young, known-null, and same-slot card-coalescing elision.
    fn emit_ref_store_with_barrier(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        locals: &LocalVariables,
        stack_refs: &[Value],
        extra_refs: &[Value],
        owner_obj: Value,
        slot_addr: Value,
        const_offset: Option<u32>,
        new_val: Value,
        bci: usize,
        volatile: bool,
        slot_in_arena: bool,
    ) -> Result<()> {
        let ptr_type = self.ptr_type;
        let elide_satb =
            self.barrier_elision
                .can_elide_satb_and_record_write(owner_obj, const_offset, new_val);
        let elide_card =
            self.barrier_elision
                .can_elide_card_mark_and_record(owner_obj, const_offset, new_val);

        // 1. SATB pre-write check (1-byte Acquire load, predicted-not-taken when marking is inactive).
        if !elide_satb {
            let satb_active_ptr = self.satb_active_ptr.unwrap_or_else(|| {
                builder.ins().load(
                    ptr_type,
                    MemFlagsData::trusted().with_readonly(true),
                    self.ctx_ptr,
                    self.abi.ctx_satb_active,
                )
            });
            let satb_flag =
                builder
                    .ins()
                    .atomic_load(types::I8, MemFlagsData::trusted(), satb_active_ptr);
            let satb_cold = builder.create_block();
            let after_satb = builder.create_block();
            builder.set_cold_block(satb_cold);
            builder
                .ins()
                .brif(satb_flag, satb_cold, &[], after_satb, &[]);

            builder.switch_to_block(satb_cold);
            let old_val = builder
                .ins()
                .load(ptr_type, MemFlagsData::trusted(), slot_addr, 0);
            let satb_call_block = builder.create_block();
            builder.set_cold_block(satb_call_block);
            builder
                .ins()
                .brif(old_val, satb_call_block, &[], after_satb, &[]);
            builder.switch_to_block(satb_call_block);
            let leaf_prev = self
                .shadow
                .spill_and_link(builder, locals, stack_refs, extra_refs, bci)?;
            let old_val64 = ptr_to_i64(builder, ptr_type, old_val);
            builder
                .ins()
                .call(self.helpers.satb_barrier, &[self.ctx_ptr, old_val64]);
            self.shadow.unlink_if_leaf(builder, leaf_prev);
            builder.ins().jump(after_satb, &[]);

            builder.switch_to_block(after_satb);
        }

        // 2. Actual store (sequentially-consistent `atomic_store` lowers to 1-insn `xchg` on x86-64 / `stlr` on AArch64).
        if volatile {
            builder
                .ins()
                .atomic_store(MemFlagsData::trusted(), new_val, slot_addr);
        } else {
            builder
                .ins()
                .store(MemFlagsData::trusted(), new_val, slot_addr, 0);
        }

        // 3. Generational card mark.
        //    Plain 1-byte store (`mov byte [card_addr], 0` on x86-64, `strb` on AArch64,
        //    `i32.store8` on wasm32): the collector clears dirty cards *before* initiating the
        //    SeqCst mutator handshake and scans them *after* the handshake, and no safepoint
        //    exists between (2) and (3).
        if elide_card {
            return Ok(());
        }
        if self.heap.inline_cards_offset != 0 {
            debug_assert!(!self.heap.arena_always_contiguous);
            // Pure slab target (e.g. wasm32, 32-bit, Windows, Miri): every non-external-LOS
            // object resides inside a single 64 KiB-aligned `BlockHeader` with inline per-block
            // cards at `block_base + inline_cards_offset + ((slot_addr & block_mask) >> card_shift)`.
            let emit_inline_block_card = |b: &mut FunctionBuilder<'_>, slot: Value| {
                let not_mask = !(self.heap.block_mask as i64);
                let block_base = b.ins().band_imm_s(slot, not_mask);
                let in_block = b.ins().band_imm_s(slot, self.heap.block_mask as i64);
                let card_idx = b
                    .ins()
                    .ushr_imm_s(in_block, i64::from(self.heap.card_shift));
                let card_addr = b.ins().iadd(block_base, card_idx);
                let dirty = b.ins().iconst(types::I8, i64::from(self.heap.card_dirty));
                b.ins().store(
                    MemFlagsData::trusted(),
                    dirty,
                    card_addr,
                    self.heap.inline_cards_offset as i32,
                );
            };
            if slot_in_arena {
                emit_inline_block_card(builder, slot_addr);
            } else {
                let card_check = builder.create_block();
                let after_card = builder.create_block();
                builder
                    .ins()
                    .brif(new_val, card_check, &[], after_card, &[]);
                builder.seal_block(card_check);

                builder.switch_to_block(card_check);
                // `EXTERNAL_LOS_BIT` (`1 << 15`) lies in the low 32 bits of `ObjectHeader::mark_word`.
                let mark_lo = builder.ins().load(
                    types::I32,
                    MemFlagsData::trusted(),
                    owner_obj,
                    self.heap.mark_word_offset as i32,
                );
                let is_ext_los = builder
                    .ins()
                    .band_imm_s(mark_lo, header_bits::EXTERNAL_LOS_BIT as i64);
                let mark_block = builder.create_block();
                let ext_los_block = builder.create_block();
                builder.set_cold_block(ext_los_block);
                builder
                    .ins()
                    .brif(is_ext_los, ext_los_block, &[], mark_block, &[]);
                builder.seal_block(mark_block);
                builder.seal_block(ext_los_block);

                builder.switch_to_block(mark_block);
                emit_inline_block_card(builder, slot_addr);
                builder.ins().jump(after_card, &[]);

                builder.switch_to_block(ext_los_block);
                if self.abi.is_wasm32 {
                    let already_dirty = builder
                        .ins()
                        .band_imm_s(mark_lo, header_bits::EXTERNAL_LOS_DIRTY_BIT as i64);
                    let card_slow_block = builder.create_block();
                    builder.set_cold_block(card_slow_block);
                    builder
                        .ins()
                        .brif(already_dirty, after_card, &[], card_slow_block, &[]);
                    builder.seal_block(card_slow_block);
                    builder.switch_to_block(card_slow_block);
                }
                let owner_obj64 = ptr_to_i64(builder, ptr_type, owner_obj);
                let slot_addr64 = ptr_to_i64(builder, ptr_type, slot_addr);
                builder.ins().call(
                    self.helpers.card_mark_slow,
                    &[self.ctx_ptr, owner_obj64, slot_addr64],
                );
                builder.ins().jump(after_card, &[]);

                builder.seal_block(after_card);
                builder.switch_to_block(after_card);
            }
            return Ok(());
        }
        let card_table_bias = self.card_table_bias.unwrap_or_else(|| {
            builder.ins().load(
                ptr_type,
                MemFlagsData::trusted().with_readonly(true),
                self.ctx_ptr,
                self.abi.ctx_card_table_bias,
            )
        });
        if slot_in_arena && self.heap.arena_always_contiguous {
            let shifted = builder
                .ins()
                .ushr_imm_s(slot_addr, i64::from(self.heap.card_shift));
            let card_addr = builder.ins().iadd(card_table_bias, shifted);
            let dirty = builder
                .ins()
                .iconst(types::I8, i64::from(self.heap.card_dirty));
            builder
                .ins()
                .store(MemFlagsData::trusted(), dirty, card_addr, 0);
        } else {
            let arena_base = self.arena_base.unwrap_or_else(|| {
                builder.ins().load(
                    ptr_type,
                    MemFlagsData::trusted().with_readonly(true),
                    self.ctx_ptr,
                    self.abi.ctx_arena_base,
                )
            });
            let arena_len = self.arena_len.unwrap_or_else(|| {
                builder.ins().load(
                    ptr_type,
                    MemFlagsData::trusted().with_readonly(true),
                    self.ctx_ptr,
                    self.abi.ctx_arena_len,
                )
            });
            let card_check = builder.create_block();
            let after_card = builder.create_block();
            builder
                .ins()
                .brif(new_val, card_check, &[], after_card, &[]);

            builder.switch_to_block(card_check);
            let rel = builder.ins().isub(slot_addr, arena_base);
            let in_arena = builder.ins().icmp(IntCC::UnsignedLessThan, rel, arena_len);
            let mark_block = builder.create_block();
            let card_slow_block = builder.create_block();
            builder.set_cold_block(card_slow_block);
            builder
                .ins()
                .brif(in_arena, mark_block, &[], card_slow_block, &[]);

            builder.switch_to_block(mark_block);
            let shifted = builder
                .ins()
                .ushr_imm_s(slot_addr, i64::from(self.heap.card_shift));
            let card_addr = builder.ins().iadd(card_table_bias, shifted);
            let dirty = builder
                .ins()
                .iconst(types::I8, i64::from(self.heap.card_dirty));
            builder
                .ins()
                .store(MemFlagsData::trusted(), dirty, card_addr, 0);
            builder.ins().jump(after_card, &[]);

            builder.switch_to_block(card_slow_block);
            let owner_obj64 = ptr_to_i64(builder, ptr_type, owner_obj);
            let slot_addr64 = ptr_to_i64(builder, ptr_type, slot_addr);
            builder.ins().call(
                self.helpers.card_mark_slow,
                &[self.ctx_ptr, owner_obj64, slot_addr64],
            );
            builder.ins().jump(after_card, &[]);

            builder.switch_to_block(after_card);
        }
        Ok(())
    }

    /// Emits inline TLAB bump + payload zeroing + header init + atomic `obj_start_bitmap` publish.
    /// Jumps to `slow_block` on refill/overflow; jumps to `done_block(obj_ptr)` on success.
    fn emit_inline_tlab_alloc(
        &self,
        builder: &mut FunctionBuilder<'_>,
        total_size: Value,
        const_size: Option<usize>,
        type_id: Value,
        aux: Value,
        slow_block: Block,
        done_block: Block,
    ) {
        // When TLAB is empty, `cur == 0 && lim == 0`. Since `16 <= total_size <= 8192`,
        // `next = cur + total_size` is always `> 0 = lim`, so a single unsigned compare catches
        // BOTH empty TLAB and overflow without an extra `cur != 0` branch.
        let ptr_type = self.ptr_type;
        let cur = builder.ins().load(
            ptr_type,
            MemFlagsData::trusted(),
            self.ctx_ptr,
            self.abi.ctx_tlab_cursor,
        );
        let lim = builder.ins().load(
            ptr_type,
            MemFlagsData::trusted(),
            self.ctx_ptr,
            self.abi.ctx_tlab_limit,
        );
        let next = if let Some(sz) = const_size {
            builder.ins().iadd_imm_s(cur, sz as i64)
        } else {
            builder.ins().iadd(cur, total_size)
        };
        let fits = builder
            .ins()
            .icmp(IntCC::UnsignedLessThanOrEqual, next, lim);
        let init_block = builder.create_block();
        builder.ins().brif(fits, init_block, &[], slow_block, &[]);

        builder.switch_to_block(init_block);
        // Bump cursor and object counter.
        builder.ins().store(
            MemFlagsData::trusted(),
            next,
            self.ctx_ptr,
            self.abi.ctx_tlab_cursor,
        );
        let objs = builder.ins().load(
            ptr_type,
            MemFlagsData::trusted(),
            self.ctx_ptr,
            self.abi.ctx_local_alloc_objects,
        );
        let objs_next = builder.ins().iadd_imm_s(objs, 1);
        builder.ins().store(
            MemFlagsData::trusted(),
            objs_next,
            self.ctx_ptr,
            self.abi.ctx_local_alloc_objects,
        );

        // Zero inline payload bytes `[cur + header_size .. next)` BEFORE publishing the header
        // and `obj_start_bitmap` bit, matching `Tlab::try_alloc_flat_fast_zeroed` so concurrent
        // card scanners in recyclable blocks can never observe unzeroed payload bytes.
        let zero = builder.ins().iconst(types::I64, 0);
        let hdr_size = usize::try_from(self.heap.header_size).unwrap_or(16);
        let publish_block = builder.create_block();
        if let Some(sz) = const_size
            && sz >= hdr_size
            && (sz - hdr_size).is_multiple_of(8)
            && sz - hdr_size <= 64
        {
            // Small compile-time constant payload (`<= 64` bytes): straight-line 8-byte stores.
            let mut off = hdr_size;
            while off < sz {
                builder
                    .ins()
                    .store(MemFlagsData::trusted(), zero, cur, off as i32);
                off += 8;
            }
        } else {
            // Dynamic/large inline payload: 32-byte unrolled loop + 16-byte tail.
            let payload_start = builder
                .ins()
                .iadd_imm_s(cur, i64::from(self.heap.header_size));
            let loop32_check = builder.create_block();
            let loop32_body = builder.create_block();
            let tail16_check = builder.create_block();
            let tail16_body = builder.create_block();
            builder.append_block_param(loop32_check, ptr_type);
            builder.append_block_param(tail16_check, ptr_type);
            builder
                .ins()
                .jump(loop32_check, &[BlockArg::Value(payload_start)]);

            builder.switch_to_block(loop32_check);
            let ptr = builder.block_params(loop32_check)[0];
            let ptr32 = builder.ins().iadd_imm_s(ptr, 32);
            let can32 = builder
                .ins()
                .icmp(IntCC::UnsignedLessThanOrEqual, ptr32, next);
            builder.ins().brif(
                can32,
                loop32_body,
                &[],
                tail16_check,
                &[BlockArg::Value(ptr)],
            );

            builder.switch_to_block(loop32_body);
            builder.ins().store(MemFlagsData::trusted(), zero, ptr, 0);
            builder.ins().store(MemFlagsData::trusted(), zero, ptr, 8);
            builder.ins().store(MemFlagsData::trusted(), zero, ptr, 16);
            builder.ins().store(MemFlagsData::trusted(), zero, ptr, 24);
            builder.ins().jump(loop32_check, &[BlockArg::Value(ptr32)]);

            builder.switch_to_block(tail16_check);
            let tptr = builder.block_params(tail16_check)[0];
            let has_tail = builder.ins().icmp(IntCC::UnsignedLessThan, tptr, next);
            builder
                .ins()
                .brif(has_tail, tail16_body, &[], publish_block, &[]);

            builder.switch_to_block(tail16_body);
            builder.ins().store(MemFlagsData::trusted(), zero, tptr, 0);
            builder.ins().store(MemFlagsData::trusted(), zero, tptr, 8);
        }
        builder.ins().jump(publish_block, &[]);

        builder.switch_to_block(publish_block);
        // Initialize 16-byte ObjectHeader: mark_word (0), type_id (8), aux (12).
        let mark_word = builder.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            self.ctx_ptr,
            self.abi.ctx_alloc_mark_word,
        );
        builder.ins().store(
            MemFlagsData::trusted(),
            mark_word,
            cur,
            self.heap.mark_word_offset as i32,
        );
        builder.ins().store(
            MemFlagsData::trusted(),
            type_id,
            cur,
            self.heap.type_id_offset as i32,
        );
        builder.ins().store(
            MemFlagsData::trusted(),
            aux,
            cur,
            self.heap.aux_offset as i32,
        );

        // Publish valid object start in `BlockHeader::obj_start_bitmap` atomically with
        // release semantics (matching `BlockHeader::set_object_start`), ordering zeroed payload
        // and header initialization before visibility to concurrent card scanners and mutators.
        // `word_byte_off = ((cur & BLOCK_MASK) >> 10) << 3 = (cur & (BLOCK_MASK & !0x3FF)) >> 7`.
        // Cranelift `ishl` on I64 masks the shift amount mod 64, so `cur >> 4` yields `granule & 63`.
        let blk = builder
            .ins()
            .band_imm_s(cur, !(self.heap.block_mask as i64));
        let word_bits = builder
            .ins()
            .band_imm_s(cur, (self.heap.block_mask & !0x3FF) as i64);
        let word_byte_off = builder.ins().ushr_imm_s(word_bits, 7);
        let word_base = builder.ins().iadd(blk, word_byte_off);
        let word_addr = builder
            .ins()
            .iadd_imm_s(word_base, i64::from(self.heap.obj_start_bitmap_offset));
        let bit_idx_raw = builder.ins().ushr_imm_s(cur, 4);
        let bit_idx = ptr_to_i64(builder, ptr_type, bit_idx_raw);
        let one = builder.ins().iconst(types::I64, 1);
        let bit_mask = builder.ins().ishl(one, bit_idx);
        if self.isa.name() == "x64" || self.abi.is_wasm32 {
            // x86-64 TSO / single-threaded wasm32 single-writer Release store:
            // Every TLAB block has `state == BLOCK_STATE_ALLOCATING` and `sweep_cycle_id == 0`,
            // so the owning mutator is the sole writer to `obj_start_bitmap[word]` for the
            // lifetime of the TLAB (sweep skips allocating blocks and drains recyclable blocks
            // before Preparing; concurrent marking only sets `obj_start_bitmap` on blocks with
            // `sweep_cycle_id == cycle_id`). Naturally 8-byte-aligned stores are architecturally
            // atomic on x86-64, and TSO preserves Store-Store order, ordering the preceding
            // payload zeroing and `ObjectHeader` stores before the bitmap bit becomes visible
            // to concurrent `Acquire` card/root scanners without paying a `LOCK OR` fence.
            let prev = builder
                .ins()
                .load(types::I64, MemFlagsData::trusted(), word_addr, 0);
            let updated = builder.ins().bor(prev, bit_mask);
            builder
                .ins()
                .store(MemFlagsData::trusted(), updated, word_addr, 0);
        } else {
            builder.ins().atomic_rmw(
                types::I64,
                MemFlagsData::trusted(),
                AtomicRmwOp::Or,
                word_addr,
                bit_mask,
            );
        }
        builder.ins().jump(done_block, &[BlockArg::Value(cur)]);
    }
}

/// Emits an inline uncontended thin-lock monitor acquisition (`00 -> 01` CAS on
/// `ObjectHeader::mark_word[12..14]` plus single-slot re-entrancy on `FastJitContext`), falling
/// back to `monitorenter_helper` only on nested distinct locks, contention, or inflated monitors.
///
/// The caller must guarantee `obj != 0`. On return, `builder` is positioned in the post-acquire
/// continuation block.
pub(super) fn emit_inline_thin_monitorenter(
    builder: &mut FunctionBuilder<'_>,
    ctx_ptr: Value,
    heap: FlatHeapAbi,
    obj: Value,
    bci: usize,
    monitorenter_helper: FuncRef,
    emit_slow_spill: impl FnOnce(&mut FunctionBuilder<'_>) -> Result<()>,
    emit_slow_after_call: impl FnOnce(&mut FunctionBuilder<'_>, Block),
) -> Result<()> {
    let ptr_type = builder.func.dfg.value_type(ctx_ptr);
    let abi = AbiLayout::for_ptr_type(ptr_type);
    let obj64 = ptr_to_i64(builder, ptr_type, obj);

    if abi.is_wasm32 {
        // Single-threaded cooperative `wasm32` fast path: no concurrent OS threads can race on
        // `ObjectHeader::mark_word` between the lock-bit check and write, and `LOCK_MASK`
        // (`0x3000`) lives in the low 32 bits of the little-endian mark word. Combine the 99.9%
        // uncontended non-nested case into a single branch (`cur_obj == 0 && (mw32 & LOCK_MASK) == 0`)
        // while preserving full inline re-entrancy and cooperative-thread contention fallback.
        let fast_acquire_block = builder.create_block();
        let non_fast_block = builder.create_block();
        let reenter_block = builder.create_block();
        let slow_block = builder.create_block();
        builder.set_cold_block(non_fast_block);
        builder.set_cold_block(reenter_block);
        builder.set_cold_block(slow_block);
        let done_block = builder.create_block();

        let cur_obj = builder.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            ctx_ptr,
            abi.ctx_thin_lock_obj,
        );
        let mw32 = builder.ins().load(
            types::I32,
            MemFlagsData::trusted(),
            obj,
            heap.mark_word_offset as i32,
        );
        let lock_bits = builder
            .ins()
            .band_imm_s(mw32, header_bits::LOCK_MASK as i64);
        let cur_zero = builder.ins().icmp_imm_u(IntCC::Equal, cur_obj, 0);
        let unlocked = builder.ins().icmp_imm_u(IntCC::Equal, lock_bits, 0);
        let fast_ok = builder.ins().band(cur_zero, unlocked);
        builder
            .ins()
            .brif(fast_ok, fast_acquire_block, &[], non_fast_block, &[]);

        builder.switch_to_block(fast_acquire_block);
        let locked_mw32 = builder
            .ins()
            .bor_imm_s(mw32, header_bits::THIN_LOCK_BIT as i64);
        builder.ins().store(
            MemFlagsData::trusted(),
            locked_mw32,
            obj,
            heap.mark_word_offset as i32,
        );
        builder.ins().store(
            MemFlagsData::trusted(),
            obj64,
            ctx_ptr,
            abi.ctx_thin_lock_obj,
        );
        let one = builder.ins().iconst(types::I32, 1);
        builder.ins().store(
            MemFlagsData::trusted(),
            one,
            ctx_ptr,
            abi.ctx_thin_lock_depth,
        );
        builder.ins().jump(done_block, &[]);

        builder.switch_to_block(non_fast_block);
        let is_same = builder.ins().icmp(IntCC::Equal, cur_obj, obj64);
        let depth = builder.ins().load(
            types::I32,
            MemFlagsData::trusted(),
            ctx_ptr,
            abi.ctx_thin_lock_depth,
        );
        let not_max = builder
            .ins()
            .icmp_imm_u(IntCC::NotEqual, depth, i64::from(u32::MAX));
        let can_reenter = builder.ins().band(is_same, not_max);
        builder
            .ins()
            .brif(can_reenter, reenter_block, &[], slow_block, &[]);

        builder.switch_to_block(reenter_block);
        let next_depth = builder.ins().iadd_imm_s(depth, 1);
        builder.ins().store(
            MemFlagsData::trusted(),
            next_depth,
            ctx_ptr,
            abi.ctx_thin_lock_depth,
        );
        builder.ins().jump(done_block, &[]);

        builder.switch_to_block(slow_block);
        emit_slow_spill(builder)?;
        let bci_v = builder.ins().iconst(types::I32, bci as i64);
        builder
            .ins()
            .call(monitorenter_helper, &[ctx_ptr, bci_v, obj64]);
        emit_slow_after_call(builder, done_block);

        builder.switch_to_block(done_block);
        return Ok(());
    }

    let reenter_block = builder.create_block();
    let inc_block = builder.create_block();
    let try_fresh_block = builder.create_block();
    let check_nested_block = builder.create_block();
    let cas_check_block = builder.create_block();
    let cas_block = builder.create_block();
    let acquire_done_block = builder.create_block();
    let push_prev_block = builder.create_block();
    let store_top_block = builder.create_block();
    let slow_block = builder.create_block();
    builder.set_cold_block(slow_block);
    let done_block = builder.create_block();

    let cur_obj = builder.ins().load(
        types::I64,
        MemFlagsData::trusted(),
        ctx_ptr,
        abi.ctx_thin_lock_obj,
    );
    let is_same = builder.ins().icmp(IntCC::Equal, cur_obj, obj64);
    builder
        .ins()
        .brif(is_same, reenter_block, &[], try_fresh_block, &[]);

    builder.switch_to_block(reenter_block);
    let depth = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        ctx_ptr,
        abi.ctx_thin_lock_depth,
    );
    let not_max = builder
        .ins()
        .icmp_imm_u(IntCC::NotEqual, depth, i64::from(u32::MAX));
    builder.ins().brif(not_max, inc_block, &[], slow_block, &[]);

    builder.switch_to_block(inc_block);
    let next_depth = builder.ins().iadd_imm_s(depth, 1);
    builder.ins().store(
        MemFlagsData::trusted(),
        next_depth,
        ctx_ptr,
        abi.ctx_thin_lock_depth,
    );
    builder.ins().jump(done_block, &[]);

    builder.switch_to_block(try_fresh_block);
    builder
        .ins()
        .brif(cur_obj, check_nested_block, &[], cas_check_block, &[]);

    // Nested distinct lock: allow inline push onto `thin_lock_prev_*` while capacity remains.
    // If `obj` is already held deeper in `thin_lock_prev_*`, its `mark_word` already carries
    // `THIN_LOCK_BIT`, so `cas_check_block` cleanly routes to `slow_block` for re-entrant increment.
    builder.switch_to_block(check_nested_block);
    let nested_prev_len = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        ctx_ptr,
        abi.ctx_thin_lock_prev_len,
    );
    let has_prev_space = builder.ins().icmp_imm_u(
        IntCC::UnsignedLessThan,
        nested_prev_len,
        FastJitContext::THIN_LOCK_PREV_SLOTS as i64,
    );
    builder
        .ins()
        .brif(has_prev_space, cas_check_block, &[], slow_block, &[]);

    builder.switch_to_block(cas_check_block);
    let mw_addr = if heap.mark_word_offset == 0 {
        obj
    } else {
        builder
            .ins()
            .iadd_imm_s(obj, i64::from(heap.mark_word_offset))
    };
    let mw = builder
        .ins()
        .load(types::I64, MemFlagsData::trusted(), mw_addr, 0);
    let lock_bits = builder.ins().band_imm_s(mw, header_bits::LOCK_MASK as i64);
    builder
        .ins()
        .brif(lock_bits, slow_block, &[], cas_block, &[]);

    builder.switch_to_block(cas_block);
    let desired = builder
        .ins()
        .bor_imm_s(mw, header_bits::THIN_LOCK_BIT as i64);
    let actual = builder
        .ins()
        .atomic_cas(MemFlagsData::trusted(), mw_addr, mw, desired);
    let won = builder.ins().icmp(IntCC::Equal, actual, mw);
    builder
        .ins()
        .brif(won, acquire_done_block, &[], slow_block, &[]);

    builder.switch_to_block(acquire_done_block);
    builder
        .ins()
        .brif(cur_obj, push_prev_block, &[], store_top_block, &[]);

    builder.switch_to_block(push_prev_block);
    let push_len = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        ctx_ptr,
        abi.ctx_thin_lock_prev_len,
    );
    let cur_depth = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        ctx_ptr,
        abi.ctx_thin_lock_depth,
    );
    let push_len_ptr = i32_to_ptr_unsigned(builder, ptr_type, push_len);
    let obj_off = builder.ins().ishl_imm_s(push_len_ptr, 3);
    let obj_base = builder
        .ins()
        .iadd_imm_s(ctx_ptr, i64::from(abi.ctx_thin_lock_prev_objs));
    let obj_slot = builder.ins().iadd(obj_base, obj_off);
    builder
        .ins()
        .store(MemFlagsData::trusted(), cur_obj, obj_slot, 0);
    let depth_off = builder.ins().ishl_imm_s(push_len_ptr, 2);
    let depth_base = builder
        .ins()
        .iadd_imm_s(ctx_ptr, i64::from(abi.ctx_thin_lock_prev_depths));
    let depth_slot = builder.ins().iadd(depth_base, depth_off);
    builder
        .ins()
        .store(MemFlagsData::trusted(), cur_depth, depth_slot, 0);
    let next_len = builder.ins().iadd_imm_s(push_len, 1);
    builder.ins().store(
        MemFlagsData::trusted(),
        next_len,
        ctx_ptr,
        abi.ctx_thin_lock_prev_len,
    );
    builder.ins().jump(store_top_block, &[]);

    builder.switch_to_block(store_top_block);
    builder.ins().store(
        MemFlagsData::trusted(),
        obj64,
        ctx_ptr,
        abi.ctx_thin_lock_obj,
    );
    let one = builder.ins().iconst(types::I32, 1);
    builder.ins().store(
        MemFlagsData::trusted(),
        one,
        ctx_ptr,
        abi.ctx_thin_lock_depth,
    );
    builder.ins().jump(done_block, &[]);

    builder.switch_to_block(slow_block);
    emit_slow_spill(builder)?;
    let bci_v = builder.ins().iconst(types::I32, bci as i64);
    builder
        .ins()
        .call(monitorenter_helper, &[ctx_ptr, bci_v, obj64]);
    emit_slow_after_call(builder, done_block);

    builder.switch_to_block(done_block);
    Ok(())
}

/// Emits an inline uncontended thin-lock monitor release (`depth > 1` decrement or `01 -> 00` CAS
/// on `ObjectHeader::mark_word[12..14]`, popping any nested outer thin lock from `thin_lock_prev_*`),
/// falling back to `monitorexit_helper` only for inflated, contended (`11`), non-LIFO, or
/// unbalanced monitors.
///
/// The caller must guarantee `obj != 0`. On return, `builder` is positioned in the post-release
/// continuation block.
pub(super) fn emit_inline_thin_monitorexit(
    builder: &mut FunctionBuilder<'_>,
    ctx_ptr: Value,
    heap: FlatHeapAbi,
    obj: Value,
    bci: usize,
    monitorexit_helper: FuncRef,
    emit_slow_spill: impl FnOnce(&mut FunctionBuilder<'_>) -> Result<()>,
    emit_slow_after_call: impl FnOnce(&mut FunctionBuilder<'_>, Block),
) -> Result<()> {
    let ptr_type = builder.func.dfg.value_type(ctx_ptr);
    let abi = AbiLayout::for_ptr_type(ptr_type);
    let obj64 = ptr_to_i64(builder, ptr_type, obj);

    if abi.is_wasm32 {
        // Single-threaded cooperative `wasm32` fast path: combine unnested thin-lock release into
        // one branch with a direct 32-bit mark-word store (no redundant `atomic_cas`), preserving
        // inline re-entrant depth decrement and full slow-path fallback for nested/inflated/unbalanced.
        let fast_release_block = builder.create_block();
        let non_fast_block = builder.create_block();
        let dec_block = builder.create_block();
        let slow_block = builder.create_block();
        builder.set_cold_block(non_fast_block);
        builder.set_cold_block(dec_block);
        builder.set_cold_block(slow_block);
        let done_block = builder.create_block();

        let cur_obj = builder.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            ctx_ptr,
            abi.ctx_thin_lock_obj,
        );
        let depth = builder.ins().load(
            types::I32,
            MemFlagsData::trusted(),
            ctx_ptr,
            abi.ctx_thin_lock_depth,
        );
        let prev_len = builder.ins().load(
            types::I32,
            MemFlagsData::trusted(),
            ctx_ptr,
            abi.ctx_thin_lock_prev_len,
        );
        let mw32 = builder.ins().load(
            types::I32,
            MemFlagsData::trusted(),
            obj,
            heap.mark_word_offset as i32,
        );
        let is_same = builder.ins().icmp(IntCC::Equal, cur_obj, obj64);
        let depth_one = builder.ins().icmp_imm_u(IntCC::Equal, depth, 1);
        let no_prev = builder.ins().icmp_imm_u(IntCC::Equal, prev_len, 0);
        let lock_bits = builder
            .ins()
            .band_imm_s(mw32, header_bits::LOCK_MASK as i64);
        let is_thin =
            builder
                .ins()
                .icmp_imm_u(IntCC::Equal, lock_bits, header_bits::THIN_LOCK_BIT as i64);
        let ok1 = builder.ins().band(is_same, depth_one);
        let ok2 = builder.ins().band(no_prev, is_thin);
        let fast_ok = builder.ins().band(ok1, ok2);
        builder
            .ins()
            .brif(fast_ok, fast_release_block, &[], non_fast_block, &[]);

        builder.switch_to_block(fast_release_block);
        let unlocked_mw32 = builder
            .ins()
            .band_imm_s(mw32, i64::from(!(header_bits::LOCK_MASK as i32)));
        builder.ins().store(
            MemFlagsData::trusted(),
            unlocked_mw32,
            obj,
            heap.mark_word_offset as i32,
        );
        let zero64 = builder.ins().iconst(types::I64, 0);
        builder.ins().store(
            MemFlagsData::trusted(),
            zero64,
            ctx_ptr,
            abi.ctx_thin_lock_obj,
        );
        let zero32 = builder.ins().iconst(types::I32, 0);
        builder.ins().store(
            MemFlagsData::trusted(),
            zero32,
            ctx_ptr,
            abi.ctx_thin_lock_depth,
        );
        builder.ins().jump(done_block, &[]);

        builder.switch_to_block(non_fast_block);
        let is_reentrant = builder
            .ins()
            .icmp_imm_u(IntCC::UnsignedGreaterThan, depth, 1);
        let can_dec = builder.ins().band(is_same, is_reentrant);
        builder.ins().brif(can_dec, dec_block, &[], slow_block, &[]);

        builder.switch_to_block(dec_block);
        let dec_depth = builder.ins().iadd_imm_s(depth, -1);
        builder.ins().store(
            MemFlagsData::trusted(),
            dec_depth,
            ctx_ptr,
            abi.ctx_thin_lock_depth,
        );
        builder.ins().jump(done_block, &[]);

        builder.switch_to_block(slow_block);
        emit_slow_spill(builder)?;
        let bci_v = builder.ins().iconst(types::I32, bci as i64);
        builder
            .ins()
            .call(monitorexit_helper, &[ctx_ptr, bci_v, obj64]);
        emit_slow_after_call(builder, done_block);

        builder.switch_to_block(done_block);
        return Ok(());
    }

    let check_depth_block = builder.create_block();
    let dec_block = builder.create_block();
    let release_check_block = builder.create_block();
    let cas_release_block = builder.create_block();
    let clear_slot_block = builder.create_block();
    let pop_prev_block = builder.create_block();
    let empty_slot_block = builder.create_block();
    let slow_block = builder.create_block();
    builder.set_cold_block(slow_block);
    let done_block = builder.create_block();

    let cur_obj = builder.ins().load(
        types::I64,
        MemFlagsData::trusted(),
        ctx_ptr,
        abi.ctx_thin_lock_obj,
    );
    let is_same = builder.ins().icmp(IntCC::Equal, cur_obj, obj64);
    builder
        .ins()
        .brif(is_same, check_depth_block, &[], slow_block, &[]);

    builder.switch_to_block(check_depth_block);
    let depth = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        ctx_ptr,
        abi.ctx_thin_lock_depth,
    );
    let is_reentrant = builder
        .ins()
        .icmp_imm_u(IntCC::UnsignedGreaterThan, depth, 1);
    builder
        .ins()
        .brif(is_reentrant, dec_block, &[], release_check_block, &[]);

    builder.switch_to_block(dec_block);
    let dec_depth = builder.ins().iadd_imm_s(depth, -1);
    builder.ins().store(
        MemFlagsData::trusted(),
        dec_depth,
        ctx_ptr,
        abi.ctx_thin_lock_depth,
    );
    builder.ins().jump(done_block, &[]);

    builder.switch_to_block(release_check_block);
    let mw_addr = if heap.mark_word_offset == 0 {
        obj
    } else {
        builder
            .ins()
            .iadd_imm_s(obj, i64::from(heap.mark_word_offset))
    };
    let mw = builder
        .ins()
        .load(types::I64, MemFlagsData::trusted(), mw_addr, 0);
    let lock_bits = builder.ins().band_imm_s(mw, header_bits::LOCK_MASK as i64);
    let is_uncontended_thin =
        builder
            .ins()
            .icmp_imm_u(IntCC::Equal, lock_bits, header_bits::THIN_LOCK_BIT as i64);
    builder
        .ins()
        .brif(is_uncontended_thin, cas_release_block, &[], slow_block, &[]);

    builder.switch_to_block(cas_release_block);
    let unlocked = builder
        .ins()
        .band_imm_s(mw, !(header_bits::LOCK_MASK as i64));
    let actual = builder
        .ins()
        .atomic_cas(MemFlagsData::trusted(), mw_addr, mw, unlocked);
    let won = builder.ins().icmp(IntCC::Equal, actual, mw);
    builder
        .ins()
        .brif(won, clear_slot_block, &[], slow_block, &[]);

    builder.switch_to_block(clear_slot_block);
    let prev_len = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        ctx_ptr,
        abi.ctx_thin_lock_prev_len,
    );
    builder
        .ins()
        .brif(prev_len, pop_prev_block, &[], empty_slot_block, &[]);

    builder.switch_to_block(pop_prev_block);
    let new_len = builder.ins().iadd_imm_s(prev_len, -1);
    builder.ins().store(
        MemFlagsData::trusted(),
        new_len,
        ctx_ptr,
        abi.ctx_thin_lock_prev_len,
    );
    let new_len_ptr = i32_to_ptr_unsigned(builder, ptr_type, new_len);
    let pop_obj_off = builder.ins().ishl_imm_s(new_len_ptr, 3);
    let pop_obj_base = builder
        .ins()
        .iadd_imm_s(ctx_ptr, i64::from(abi.ctx_thin_lock_prev_objs));
    let pop_obj_slot = builder.ins().iadd(pop_obj_base, pop_obj_off);
    let pop_obj = builder
        .ins()
        .load(types::I64, MemFlagsData::trusted(), pop_obj_slot, 0);
    let pop_depth_off = builder.ins().ishl_imm_s(new_len_ptr, 2);
    let pop_depth_base = builder
        .ins()
        .iadd_imm_s(ctx_ptr, i64::from(abi.ctx_thin_lock_prev_depths));
    let pop_depth_slot = builder.ins().iadd(pop_depth_base, pop_depth_off);
    let pop_depth = builder
        .ins()
        .load(types::I32, MemFlagsData::trusted(), pop_depth_slot, 0);
    builder.ins().store(
        MemFlagsData::trusted(),
        pop_obj,
        ctx_ptr,
        abi.ctx_thin_lock_obj,
    );
    builder.ins().store(
        MemFlagsData::trusted(),
        pop_depth,
        ctx_ptr,
        abi.ctx_thin_lock_depth,
    );
    builder.ins().jump(done_block, &[]);

    builder.switch_to_block(empty_slot_block);
    let zero64 = builder.ins().iconst(types::I64, 0);
    builder.ins().store(
        MemFlagsData::trusted(),
        zero64,
        ctx_ptr,
        abi.ctx_thin_lock_obj,
    );
    let zero32 = builder.ins().iconst(types::I32, 0);
    builder.ins().store(
        MemFlagsData::trusted(),
        zero32,
        ctx_ptr,
        abi.ctx_thin_lock_depth,
    );
    builder.ins().jump(done_block, &[]);

    builder.switch_to_block(slow_block);
    emit_slow_spill(builder)?;
    let bci_v = builder.ins().iconst(types::I32, bci as i64);
    builder
        .ins()
        .call(monitorexit_helper, &[ctx_ptr, bci_v, obj64]);
    emit_slow_after_call(builder, done_block);

    builder.switch_to_block(done_block);
    Ok(())
}

#[cfg(test)]
mod barrier_elision_tests {
    use super::BarrierElisionState;
    use crate::control_flow_graph::StackType;
    use cranelift::prelude::Value;

    #[test]
    fn fresh_young_elides_first_satb_and_all_card_marks_until_safepoint() {
        let mut state = BarrierElisionState::default();
        let obj = Value::from_u32(1);
        let child = Value::from_u32(2);
        state.record_fresh_young(obj);

        assert!(state.is_known_non_null(obj));
        // First write to field +16 on unescaped fresh object: elides both SATB and card mark.
        assert!(state.can_elide_satb_and_record_write(obj, Some(16), child));
        assert!(state.can_elide_card_mark_and_record(obj, Some(16), child));
        // First write to distinct field +24: still elides both SATB and card mark.
        assert!(state.can_elide_satb_and_record_write(obj, Some(24), child));
        assert!(state.can_elide_card_mark_and_record(obj, Some(24), child));
        // Second write to field +16: SATB is re-enabled (previous value non-null), card still elided.
        assert!(!state.can_elide_satb_and_record_write(obj, Some(16), child));
        assert!(state.can_elide_card_mark_and_record(obj, Some(16), child));

        // After a safepoint/call, `fresh_young` is cleared (object may have promoted) while
        // `known_non_null` survives within the same basic block.
        state.on_safepoint_or_call();
        assert!(state.is_known_non_null(obj));
        assert!(!state.can_elide_satb_and_record_write(obj, Some(32), child));
        assert!(!state.can_elide_card_mark_and_record(obj, Some(32), child));
    }

    #[test]
    fn escaping_fresh_object_reenables_satb_but_preserves_card_elision() {
        let mut state = BarrierElisionState::default();
        let fresh = Value::from_u32(1);
        let holder = Value::from_u32(2);
        let other = Value::from_u32(3);
        state.record_fresh_young(fresh);

        // Storing `fresh` into `holder` escapes `fresh` to other threads.
        assert!(!state.can_elide_satb_and_record_write(holder, Some(16), fresh));
        assert!(!state.can_elide_card_mark_and_record(holder, Some(16), fresh));

        // Subsequent write to an unwritten field of `fresh` cannot elide SATB (another thread
        // could have mutated it), but card mark is still elided until a safepoint.
        assert!(!state.can_elide_satb_and_record_write(fresh, Some(24), other));
        assert!(state.can_elide_card_mark_and_record(fresh, Some(24), other));
    }

    #[test]
    fn known_null_and_same_slot_coalescing_respect_card_boundaries() {
        let mut state = BarrierElisionState::default();
        let old = Value::from_u32(1);
        let val = Value::from_u32(2);
        let null_v = Value::from_u32(3);
        state.record_known_null(null_v);

        // Null store skips card mark even after a safepoint/block boundary, but keeps SATB.
        assert!(!state.can_elide_satb_and_record_write(old, Some(16), null_v));
        assert!(state.can_elide_card_mark_and_record(old, Some(16), null_v));

        // Non-null store to +16 dirties card once; second store to +16 coalesces.
        assert!(!state.can_elide_card_mark_and_record(old, Some(16), val));
        assert!(state.can_elide_card_mark_and_record(old, Some(16), val));
        // Store to distinct offset +24 does NOT coalesce (may straddle a 512 B card boundary).
        assert!(!state.can_elide_card_mark_and_record(old, Some(24), val));

        // Block boundary clears coalescing and non-null facts, keeping immutable `known_nulls`.
        state.on_block_boundary();
        assert!(!state.can_elide_card_mark_and_record(old, Some(16), val));
        assert!(state.can_elide_card_mark_and_record(old, Some(16), null_v));
    }

    #[test]
    fn seed_for_inline_propagates_fresh_young_and_written_fields() {
        let mut parent = BarrierElisionState::default();
        let fresh = Value::from_u32(10);
        let arg = Value::from_u32(11);
        let null_v = Value::from_u32(12);
        parent.record_fresh_young(fresh);
        parent.record_known_null(null_v);
        assert!(parent.can_elide_satb_and_record_write(fresh, Some(16), arg));

        let mut child = parent.seed_for_inline(&[
            (StackType::Reference, fresh),
            (StackType::Reference, null_v),
        ]);
        assert!(child.is_known_non_null(fresh));
        // Field +16 was already written in caller -> SATB not elided.
        assert!(!child.can_elide_satb_and_record_write(fresh, Some(16), arg));
        // Field +24 was not yet written -> both SATB and card mark elided in inlined callee!
        assert!(child.can_elide_satb_and_record_write(fresh, Some(24), arg));
        assert!(child.can_elide_card_mark_and_record(fresh, Some(24), arg));
        // Known null passed into callee skips card mark.
        assert!(child.can_elide_card_mark_and_record(arg, Some(16), null_v));
    }

    #[test]
    fn jit_sin_cos_match_openjdk_fdlibm_fft_signs_and_remainder() {
        use super::{jit_cos, jit_drem, jit_frem, jit_sin};
        fn fft(a: &mut [(f64, f64)]) {
            let n = a.len();
            if n <= 1 {
                return;
            }
            let mut even: Vec<(f64, f64)> = (0..n / 2).map(|i| a[2 * i]).collect();
            let mut odd: Vec<(f64, f64)> = (0..n / 2).map(|i| a[2 * i + 1]).collect();
            fft(&mut even);
            fft(&mut odd);
            for k in 0..n / 2 {
                #[expect(clippy::cast_precision_loss)]
                let angle = -2.0 * std::f64::consts::PI * (k as f64) / (n as f64);
                let (wr, wi) = (jit_cos(angle), jit_sin(angle));
                let (or, oi) = odd[k];
                #[expect(clippy::suboptimal_flops, reason = "match Java dmul + dadd/dsub")]
                let (tr, ti) = (wr * or - wi * oi, wr * oi + wi * or);
                let (er, ei) = even[k];
                a[k] = (er + tr, ei + ti);
                a[k + n / 2] = (er - tr, ei - ti);
            }
        }

        let mut signal = [
            (1.0, 0.0),
            (2.0, 0.0),
            (3.0, 0.0),
            (4.0, 0.0),
            (0.0, 0.0),
            (0.0, 0.0),
            (0.0, 0.0),
            (0.0, 0.0),
        ];
        fft(&mut signal);
        for c in &mut signal {
            c.1 = -c.1;
        }
        fft(&mut signal);
        let n = 8.0f64;
        for c in &mut signal {
            c.1 = -c.1;
            c.0 /= n;
            c.1 /= n;
        }
        // Matches OpenJDK `FdLibm` output across Linux, macOS, and Windows.
        let formatted: Vec<String> = signal
            .iter()
            .map(|(r, i)| format!("{r:.3} + {i:.3}i"))
            .collect();
        assert_eq!(
            formatted,
            vec![
                "1.000 + -0.000i",
                "2.000 + -0.000i",
                "3.000 + 0.000i",
                "4.000 + 0.000i",
                "0.000 + -0.000i",
                "0.000 + 0.000i",
                "0.000 + -0.000i",
                "0.000 + -0.000i",
            ]
        );
        assert!((jit_frem(7.5, 2.0) - 1.5).abs() < f32::EPSILON);
        assert!((jit_drem(7.5, 2.0) - 1.5).abs() < f64::EPSILON);
    }
}
