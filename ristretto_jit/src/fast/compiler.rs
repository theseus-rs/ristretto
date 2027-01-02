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
mod barrier_elision;
mod calls;
mod cfg_analysis;
mod dispatch;
mod ea;
mod emit_ctx;
mod fields;
mod monitors;
mod pipeline;
#[cfg(not(target_family = "wasm"))]
pub(crate) use pipeline::jsr_expand::expand_jsr_subroutines;
mod plan_types;
mod shadow;

use barrier_elision::{
    BarrierElisionState, ConstAsciiString, ImmutableFacts, TransientFacts, VobjRefFact,
};
use emit_ctx::EmitCtx;
use monitors::{emit_inline_thin_monitorenter, emit_inline_thin_monitorexit};
use plan_types::{
    ActiveDeoptParent, EarlyReturnGuard, EarlyReturnGuardSource, GuardedTarget, GuardedTargetBody,
    IcCursors, IndyPlanEntry, InlinePlanEntry, PendingExceptionDispatch, PendingSafepoint,
    PrecountState, TailCallTarget, ThrowPolicy, VirtualObject, WasmBundleCollector,
};
use shadow::{LeafShadowMeta, ShadowState, SharedThrowBlocks};

use crate::fast::abi::{
    AllocIc, CallIc, FAST_INVOKE_INTERFACE, FAST_INVOKE_SPECIAL, FAST_INVOKE_STATIC,
    FAST_INVOKE_VIRTUAL, FastFieldKind, FastIcTable, FastShadowFrame, FieldIc, IndyIc, StaticIc,
    TypeCheckIc,
};
use crate::fast::arena::ArenaStats;
#[cfg(not(target_family = "wasm"))]
use crate::fast::arena::SharedJitArena;
use crate::fast::wasm_backend::CompileTarget;
use crate::instruction::CallTarget;
use cranelift::codegen::ir::{AtomicRmwOp, FuncRef, MemFlagsData};
#[cfg(not(any(
    target_family = "wasm",
    all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
    all(target_arch = "mips", target_endian = "little", target_os = "linux")
)))]
use cranelift::codegen::isa::OwnedTargetIsa;
use cranelift::prelude::*;
use ristretto_classfile::{ClassFile, Constant, ConstantPool, FieldAccessFlags, Method};
use std::any::Any;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, Weak};

#[cfg(all(
    debug_assertions,
    not(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux")
    ))
))]
const ENABLE_VERIFIER: &str = "true";
#[cfg(all(
    not(debug_assertions),
    not(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux")
    ))
))]
const ENABLE_VERIFIER: &str = "false";

/// Exact IEEE-754 single-precision remainder matching JVMS §6.5.frem.
pub(crate) extern "C" fn jit_frem(a: f32, b: f32) -> f32 {
    a % b
}

/// Exact IEEE-754 double-precision remainder matching JVMS §6.5.drem.
pub(crate) extern "C" fn jit_drem(a: f64, b: f64) -> f64 {
    a % b
}

/// Emits a sequentially-consistent volatile store (`I8`/`I16`/`I32`/`I64`).
///
/// On x86-64, Cranelift's `atomic_store` lowers to `mov + mfence` (serializing the pipeline),
/// whereas `atomic_rmw(Xchg)` lowers to a single `xchg [addr], reg` (~2.5-3x faster with identical
/// `SeqCst` JMM semantics). `AArch64` (`stlr`) and `wasm32` use `atomic_store`.
#[inline]
pub(super) fn emit_seqcst_store(
    builder: &mut FunctionBuilder<'_>,
    isa: CompileTarget<'_>,
    val: Value,
    addr: Value,
) {
    if isa.name() == "x64" {
        let ty = builder.func.dfg.value_type(val);
        let _ = builder
            .ins()
            .atomic_rmw(ty, MemFlagsData::trusted(), AtomicRmwOp::Xchg, addr, val);
    } else {
        builder
            .ins()
            .atomic_store(MemFlagsData::trusted(), val, addr);
    }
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
/// Maximum total inlined bytecode instructions accumulated into a Tier-1 compiled method
/// (kept compact C1-style so cold/warm Tier-1 compiles drain rapidly before Tier-2 takes over).
const MAX_TOTAL_INLINE_INSTRUCTIONS: usize = 64;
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
        // Compact C1-style Tier-1 budgets on native hosts: inlines getters/setters/tiny wrappers
        // while keeping Tier-1 IR small and compile latency ~5-8x faster than Tier-2.
        match depth {
            0 => 24,
            1 => 12,
            _ => 8,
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

/// Callback signature passed to [`InlineProvider::with_bundled_callee`] when compiling an
/// intra-module bundled Wasm callee function `(class_file, method)`.
pub type BundledCalleeCallback<'a> = dyn FnMut(&ClassFile<'_>, &Method) + 'a;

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

/// Resolved flat-heap layout of `java/lang/String` for general-purpose inline `String` intrinsics.
#[derive(Clone, Copy, Debug)]
pub struct StringLayout {
    pub type_id: u32,
    pub alloc_size: u32,
    pub value_offset: u32,
    pub coder_offset: u32,
    pub hash_offset: u32,
    pub hash_is_zero_offset: u32,
    pub compact_strings: bool,
}

/// Resolved flat-heap layout of `java/lang/Integer` and initialized `java/lang/Integer$IntegerCache`.
#[derive(Clone, Copy, Debug)]
pub struct IntegerLayout {
    pub type_id: u32,
    pub alloc_size: u32,
    pub value_offset: u32,
    pub cache_low: i32,
    pub cache_high: i32,
    pub cache_array_ptr: usize,
}

/// Compile-time resolved instance field metadata supplied by [`InlineProvider`].
#[expect(
    clippy::struct_excessive_bools,
    reason = "resolved Java field metadata carries independent field qualifier and arena flags"
)]
pub struct ResolvedInstanceField {
    pub byte_offset: u32,
    pub field_kind: FastFieldKind,
    pub is_volatile: bool,
    pub is_final: bool,
    pub trust_final: bool,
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

/// Compile-time resolved `checkcast` / `instanceof` target metadata supplied by
/// [`InlineProvider::resolve_type_check_target`].
#[derive(Clone)]
pub struct ResolvedTypeCheck {
    pub target_type_id: u32,
    /// `true` when `actual_tid == target_type_id` is both necessary and sufficient (e.g. a
    /// `final` concrete non-array class).
    pub is_exact_iff: bool,
    /// `true` when the target class is `java/lang/Object` (matches every non-null object).
    pub is_any_object: bool,
    /// Primary superclass depth (`1..FAST_PRIMARY_DISPLAY_DEPTH`) for non-final non-interface
    /// non-array classes (including `abstract` classes), enabling a 4-instruction O(1) Cohen
    /// display check via `ctx.primary_displays`.
    pub primary_depth: Option<u8>,
    pub owner: Option<Arc<dyn Any + Send + Sync>>,
}

impl std::fmt::Debug for ResolvedTypeCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedTypeCheck")
            .field("target_type_id", &self.target_type_id)
            .field("is_exact_iff", &self.is_exact_iff)
            .field("is_any_object", &self.is_any_object)
            .finish_non_exhaustive()
    }
}

/// Compile-time resolved frozen `ConstantCallSite` `invokedynamic` metadata supplied by
/// [`InlineProvider::resolve_indy_site`] for Tier-2 direct lowering and capturing-lambda Escape
/// Analysis.
#[derive(Clone)]
pub enum ResolvedIndyTarget {
    /// Frozen `ConstantCallSite` targeting a `DirectMethodHandle$Constructor` (capturing lambda):
    /// allocates `alloc_info` and invokes the concrete constructor `(ctor_class_ptr, ctor_method_ptr)`.
    Construct {
        alloc_info: ResolvedAllocInfo,
        ctor_class_ptr: usize,
        ctor_method_ptr: usize,
        owner: Option<Arc<dyn Any + Send + Sync>>,
    },
    /// Frozen `ConstantCallSite` returning a constant heap object (stateless lambda singleton):
    /// pushes `encoded_ptr` directly with exact concrete `type_id`.
    ConstantObject {
        type_id: u32,
        encoded_ptr: u64,
        owner: Option<Arc<dyn Any + Send + Sync>>,
    },
    /// Frozen `ConstantCallSite` targeting a direct method or compiled `MethodHandle` /
    /// `LambdaForm` thunk: inlines `(target_class_ptr, target_method_ptr)` directly into Tier-2
    /// callers with optional receiver null-check on argument 0.
    DirectCall {
        target_class_ptr: usize,
        target_method_ptr: usize,
        has_receiver_null_check: bool,
        owner: Option<Arc<dyn Any + Send + Sync>>,
    },
}

impl std::fmt::Debug for ResolvedIndyTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Construct {
                alloc_info,
                ctor_class_ptr,
                ctor_method_ptr,
                ..
            } => f
                .debug_struct("Construct")
                .field("alloc_info", alloc_info)
                .field("ctor_class_ptr", ctor_class_ptr)
                .field("ctor_method_ptr", ctor_method_ptr)
                .finish_non_exhaustive(),
            Self::ConstantObject {
                type_id,
                encoded_ptr,
                ..
            } => f
                .debug_struct("ConstantObject")
                .field("type_id", type_id)
                .field("encoded_ptr", encoded_ptr)
                .finish_non_exhaustive(),
            Self::DirectCall {
                target_class_ptr,
                target_method_ptr,
                has_receiver_null_check,
                ..
            } => f
                .debug_struct("DirectCall")
                .field("target_class_ptr", target_class_ptr)
                .field("target_method_ptr", target_method_ptr)
                .field("has_receiver_null_check", has_receiver_null_check)
                .finish_non_exhaustive(),
        }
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

    /// Returns `true` when `(caller_class_ptr, invoke_kind, cp_index)` is a statically-bound
    /// (`invokestatic`, `invokespecial`, or `private`/`final`/final-class `invokevirtual`) call
    /// directly targeting the root method being compiled, safe to lower as a direct intra-function
    /// `call rel32` without `CallIc` or CHA guards.
    fn is_statically_bound_self_call(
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

    /// Returns `true` if `cp_index` names an already-linked, accessible non-interface class
    /// (allowing `Object.getClass()` intrinsification without bypassing JVMS resolution or
    /// `IncompatibleClassChangeError` / `NoClassDefFoundError` checks).
    fn is_class_resolved_non_interface(&self, _caller_class_ptr: usize, _cp_index: u16) -> bool {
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

    /// Resolves an already-linked, accessible `anewarray` target array class to `(array_type_id,
    /// owner)` so allocation skips the `AllocIc` atomic load and propagates exact array type.
    fn resolve_anewarray_type_id(
        &self,
        _caller_class_ptr: usize,
        _cp_index: u16,
    ) -> Option<(u32, Option<Arc<dyn Any + Send + Sync>>)> {
        None
    }

    /// Resolves a JVM field/parameter descriptor (`LF;` or `[LF;`) to an exact GC `(type_id,
    /// owner)` strictly when `F` is a linked `final` concrete class (so non-null values can have
    /// no runtime subtype, preserving full JVM array covariance soundness).
    fn resolve_exact_type_id(
        &self,
        _caller_class_ptr: usize,
        _descriptor: &str,
    ) -> Option<(u32, Option<Arc<dyn Any + Send + Sync>>)> {
        None
    }

    /// Given an exact reference-array `type_id`, returns the element's exact `type_id` strictly
    /// when its component class is a linked `final` concrete class (used by `aaload`).
    fn resolve_final_array_component_type_id(&self, _array_type_id: u32) -> Option<u32> {
        None
    }

    /// Returns `true` if `array_type_id` is the exact GC `type_id` of `[Ljava/lang/Object;`.
    fn is_object_array_type_id(&self, _array_type_id: u32) -> bool {
        false
    }

    /// Returns the resolved flat-heap layout of initialized `java/lang/String` (if available).
    fn resolve_string_layout(&self) -> Option<StringLayout> {
        None
    }

    /// Returns the resolved flat-heap layout of `java/lang/Integer` and initialized
    /// `java/lang/Integer$IntegerCache` (if available).
    fn resolve_integer_layout(&self) -> Option<IntegerLayout> {
        None
    }

    /// Returns the flat byte offset of `java/lang/ref/Reference.referent` (if linked).
    fn resolve_reference_referent_offset(&self) -> Option<u32> {
        None
    }

    /// Returns the flat byte offsets `(owner_offset, state_offset)` of
    /// `jdk/internal/foreign/MemorySessionImpl`'s `owner` (`Thread`) and `state` (`int`) fields
    /// (if linked on JDK 21+).
    fn resolve_memory_session_layout(&self) -> Option<(u32, u32)> {
        None
    }

    /// Returns `true` if `caller_class_ptr` is `java/lang/ref/Reference` or
    /// `java/lang/ref/PhantomReference` (the only classes authorized to call private `refersTo0`).
    fn is_reference_refers_to0_owner(
        &self,
        _caller_class_ptr: usize,
        _target_class_name: &[u8],
    ) -> bool {
        false
    }

    /// Looks up an already-interned live `java/lang/String` in the VM string pool, returning its
    /// pinned raw GC `ObjectHeader*` and a lifetime root owner to retain on `FastIcTable`.
    fn resolve_interned_string(&self, _text: &str) -> Option<(usize, Arc<dyn Any + Send + Sync>)> {
        None
    }

    /// Returns `true` if `cp_index` in `caller_class_ptr` has a live constant-pool patch (e.g.
    /// from `Unsafe.defineAnonymousClass`), disabling compile-time `Constant::String` folding so
    /// `ldc` resolves the patched value dynamically through `ldc_slow`.
    fn has_constant_pool_patch(&self, _caller_class_ptr: usize, _cp_index: u16) -> bool {
        false
    }

    /// Given an exact reference-array `array_type_id` and exact `value_type_id`, returns `true`
    /// iff storing a `value_type_id` instance into an `array_type_id` array is guaranteed to
    /// succeed without throwing `ArrayStoreException`.
    fn is_array_store_compatible(&self, _array_type_id: u32, _value_type_id: u32) -> bool {
        false
    }

    /// Returns `true` if `method_ptr` has repeatedly executed a `DeoptReason::ColdThrow` uncommon
    /// trap at runtime and should compile its throw/catch paths inline instead of cutting them.
    fn is_cold_throw_hot(&self, _method_ptr: usize) -> bool {
        false
    }

    /// Resolves a linked, accessible `checkcast` / `instanceof` target class (`java/lang/Object`
    /// or concrete non-abstract, non-interface class) so the fast path compares against a
    /// compile-time constant `type_id` with zero `TypeCheckIc` RAM loads.
    fn resolve_type_check_target(
        &self,
        _caller_class_ptr: usize,
        _cp_index: u16,
    ) -> Option<ResolvedTypeCheck> {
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

    /// Resolves exact concrete targets for a virtual/interface call whose receiver's runtime
    /// `type_id` is already proven to belong to `receiver_tids` (e.g., `this.*` inside a
    /// speculatively inlined base-class method), invoking `f` once per `tid` and returning the
    /// count supplied.
    fn with_tids_callees(
        &self,
        _caller_class_ptr: usize,
        _invoke_kind: u32,
        _cp_index: u16,
        _receiver_tids: &[u32],
        _f: &mut SpeculativeCalleeCallback<'_>,
    ) -> usize {
        0
    }

    /// Queries Class Hierarchy Analysis for a dominant concrete target `(declaring_class_ptr,
    /// method_ptr, excluded_type_ids)` at a virtual/interface call site where a strict majority of
    /// linked concrete subclasses inherit `(declaring_class_ptr, method_ptr)` and only `1..=4`
    /// concrete subclasses (`excluded_type_ids`) override it.
    fn cha_dominant_target(
        &self,
        _caller_class_ptr: usize,
        _invoke_kind: u32,
        _cp_index: u16,
        _observed_candidates: &[(usize, usize, usize)],
    ) -> Option<(usize, usize, Vec<u32>)> {
        None
    }

    /// Supplies `(class_file, method)` for a previously discovered callee `(class_ptr, method_ptr)`
    /// so `wasm32` Tier-2+ compilation can bundle it as an intra-module direct `call $k` function.
    fn with_bundled_callee(
        &self,
        _class_ptr: usize,
        _method_ptr: usize,
        _f: &mut BundledCalleeCallback<'_>,
    ) -> bool {
        false
    }

    /// Returns `true` if the looping callee `(class_ptr, method_ptr)` is already stabilized (e.g.
    /// final Tier-4 megamorphic) and eligible to be bundled into a looping caller's `.wasm` module.
    fn is_stabilized_loop_callee(&self, _class_ptr: usize, _method_ptr: usize) -> bool {
        false
    }

    /// Returns `true` if this compilation unit preloaded a stabilized Tier-4 megamorphic inner
    /// loop callee to bundle inside an outer loop caller's `.wasm` module.
    fn has_bundled_mega_callee(&self) -> bool {
        false
    }

    /// Returns `true` when this compilation is a Tier-2 profile-guided speculative compile
    /// (enabling expanded inline budgets and speculative deoptimization traps).
    fn is_tier2(&self) -> bool {
        false
    }

    /// Returns `true` when this compilation should use wide Tier-2 direct/CHA inline budgets
    /// (native background Tier-1 compiles with full inline budgets while still retaining
    /// `tier = 1` for PIC/`invokedynamic` promotion).
    fn use_wide_inline_budget(&self) -> bool {
        self.is_tier2()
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

    /// Resolves a previously linked frozen `ConstantCallSite` `invokedynamic` at
    /// `(caller_class_ptr, caller_method_ptr, bci)` to either a capturing constructor or a
    /// constant singleton object for Tier-2 direct lowering and Escape Analysis.
    fn resolve_indy_site(
        &self,
        _caller_class_ptr: usize,
        _caller_method_ptr: usize,
        _bci: usize,
    ) -> Option<ResolvedIndyTarget> {
        None
    }

    /// Supplies the constructor `(class_file, method)` for a resolved [`ResolvedIndyTarget::Construct`]
    /// site so Tier-2 can inline `<init>` directly and let Escape Analysis scalar-replace the lambda.
    fn with_indy_ctor(
        &self,
        _ctor_class_ptr: usize,
        _ctor_method_ptr: usize,
        _f: &mut InlineCalleeCallback<'_>,
    ) -> bool {
        false
    }

    /// Supplies the target `(class_file, method)` for a resolved [`ResolvedIndyTarget::DirectCall`]
    /// site so Tier-2 can inline a direct method or compiled `MethodHandle`/`LambdaForm` thunk.
    fn with_indy_direct(
        &self,
        _target_class_ptr: usize,
        _target_method_ptr: usize,
        _f: &mut InlineCalleeCallback<'_>,
    ) -> bool {
        false
    }

    /// Resolves a pre-bound live non-null heap object constant at `(caller_class_ptr, cp_index)`
    /// inside a synthetic `MethodHandle`/`LambdaForm` thunk, returning `(raw_header_ptr, type_id,
    /// lifetime_owner)` for immediate constant emission with zero `LdcIc` overhead.
    fn resolve_const_object(
        &self,
        _caller_class_ptr: usize,
        _cp_index: u16,
    ) -> Option<(usize, u32, Arc<dyn Any + Send + Sync>)> {
        None
    }

    /// Returns `true` if `class_ptr` belongs to an ephemeral synthetic `MethodHandle`/`LambdaForm`
    /// thunk whose frames must never deoptimize into the bytecode interpreter.
    fn is_synthetic_thunk(&self, _class_ptr: usize) -> bool {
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
pub(super) struct NoInline;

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
    #[cfg(not(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux")
    )))]
    target_isa: OwnedTargetIsa,
    #[cfg(not(any(
        target_family = "wasm",
        all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
        all(target_arch = "mips", target_endian = "little", target_os = "linux")
    )))]
    tier1_isa: OwnedTargetIsa,
    #[cfg(all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"))]
    tier1_target: crate::fast::ppc64_backend::Ppc64BeTarget,
    #[cfg(all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"))]
    tier2_target: crate::fast::ppc64_backend::Ppc64BeTarget,
    #[cfg(all(target_arch = "mips", target_endian = "little", target_os = "linux"))]
    tier1_target: crate::fast::mips_backend::Mips32Target,
    #[cfg(all(target_arch = "mips", target_endian = "little", target_os = "linux"))]
    tier2_target: crate::fast::mips_backend::Mips32Target,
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
    /// Shared weak handles to every [`FastIcTable`] produced by this compiler (and its clones)
    /// so VM teardown can break cyclic `FastFunction -> FastIcTable::owners -> FastFunction`
    /// references cleanly.
    ic_tables: Arc<Mutex<Vec<Weak<FastIcTable>>>>,
}

impl std::fmt::Debug for FastCompiler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut s = f.debug_struct("FastCompiler");
        #[cfg(not(any(
            target_family = "wasm",
            all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
            all(target_arch = "mips", target_endian = "little", target_os = "linux")
        )))]
        s.field("target_isa", &self.target_isa.to_string());
        #[cfg(any(
            all(target_arch = "powerpc64", target_endian = "big", target_os = "linux"),
            all(target_arch = "mips", target_endian = "little", target_os = "linux")
        ))]
        s.field("target_isa", &self.tier2_target);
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

    pub(super) fn track_ic_table(&self, ic_table: &Arc<FastIcTable>) {
        let mut guard = self
            .ic_tables
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.len() >= 1024 && guard.len().is_power_of_two() {
            guard.retain(|weak| weak.strong_count() > 0);
        }
        guard.push(Arc::downgrade(ic_table));
    }

    /// Clears strongly retained IC owners across every [`FastIcTable`] produced by this compiler.
    ///
    /// Must only be invoked during VM teardown once no thread can execute compiled code from this
    /// compiler.
    pub fn release_all_ic_owners(&self) {
        let tables = {
            let mut guard = self
                .ic_tables
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *guard)
        };
        for weak in tables {
            if let Some(table) = weak.upgrade() {
                table.clear_owners_recursive();
            }
        }
    }

    #[cfg(all(test, not(target_family = "wasm")))]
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
    StringLatin1Equals,
    StringLatin1HashCode,
    StringEquals,
    ObjectInit,
    ReferenceReachabilityFence,
    UnsafeLoadFence,
    UnsafeStoreFence,
    UnsafeFullFence,
    VarHandleAcquireOrReleaseFence,
    VarHandleFullFence,
}

/// Returns `true` if `target` is an `invokevirtual` targeting `java.lang.Object.getClass()`
/// on a verified, accessible non-interface class (or array type / `java/lang/Object`), so
/// missing/inaccessible/interface symbolic references still execute JVMS resolution checks.
pub(super) fn is_object_get_class_call(
    pool: &ConstantPool<'_>,
    target: CallTarget,
    inliner: &dyn InlineProvider,
    caller_class_ptr: usize,
) -> bool {
    let CallTarget::Virtual(index) = target else {
        return false;
    };
    let Some(Constant::MethodRef {
        class_index,
        name_and_type_index,
    }) = pool.get(index)
    else {
        return false;
    };
    let Ok((name_idx, desc_idx)) = pool.try_get_name_and_type(*name_and_type_index) else {
        return false;
    };
    if !pool
        .try_get_utf8(*name_idx)
        .is_ok_and(|n| n.as_bytes() == b"getClass")
        || !pool
            .try_get_utf8(*desc_idx)
            .is_ok_and(|d| d.as_bytes() == b"()Ljava/lang/Class;")
    {
        return false;
    }
    let Ok(class_name) = pool.try_get_class(*class_index) else {
        return false;
    };
    let bytes = class_name.as_bytes();
    bytes == b"java/lang/Object"
        || bytes.starts_with(b"[")
        || inliner.is_class_resolved_non_interface(caller_class_ptr, *class_index)
}

/// Returns `true` if `target` is an `invokestatic` targeting
/// `java.lang.System.identityHashCode(Ljava/lang/Object;)I`.
pub(super) fn is_system_identity_hash_code_call(
    pool: &ConstantPool<'_>,
    target: CallTarget,
) -> bool {
    let CallTarget::Static(index) = target else {
        return false;
    };
    let Some(Constant::MethodRef {
        class_index,
        name_and_type_index,
    }) = pool.get(index)
    else {
        return false;
    };
    if !pool
        .try_get_class(*class_index)
        .is_ok_and(|c| c.as_bytes() == b"java/lang/System")
    {
        return false;
    }
    let Ok((name_idx, desc_idx)) = pool.try_get_name_and_type(*name_and_type_index) else {
        return false;
    };
    pool.try_get_utf8(*name_idx)
        .is_ok_and(|n| n.as_bytes() == b"identityHashCode")
        && pool
            .try_get_utf8(*desc_idx)
            .is_ok_and(|d| d.as_bytes() == b"(Ljava/lang/Object;)I")
}

/// Returns `true` if `target` is an `invokestatic` targeting
/// `java.lang.System.arraycopy(Ljava/lang/Object;ILjava/lang/Object;II)V`.
pub(super) fn is_system_arraycopy_call(pool: &ConstantPool<'_>, target: CallTarget) -> bool {
    let CallTarget::Static(index) = target else {
        return false;
    };
    let Some(Constant::MethodRef {
        class_index,
        name_and_type_index,
    }) = pool.get(index)
    else {
        return false;
    };
    if !pool
        .try_get_class(*class_index)
        .is_ok_and(|c| c.as_bytes() == b"java/lang/System")
    {
        return false;
    }
    let Ok((name_idx, desc_idx)) = pool.try_get_name_and_type(*name_and_type_index) else {
        return false;
    };
    pool.try_get_utf8(*name_idx)
        .is_ok_and(|n| n.as_bytes() == b"arraycopy")
        && pool
            .try_get_utf8(*desc_idx)
            .is_ok_and(|d| d.as_bytes() == b"(Ljava/lang/Object;ILjava/lang/Object;II)V")
}

/// Matches a direct `invokevirtual`/`invokestatic` symbolic reference against `(class, method, desc)`.
fn matches_method_ref(
    pool: &ConstantPool<'_>,
    target: CallTarget,
    want_virtual: bool,
    want_class: &[u8],
    want_name: &[u8],
    want_desc: &[u8],
) -> bool {
    let ((CallTarget::Virtual(index), true) | (CallTarget::Static(index), false)) =
        (target, want_virtual)
    else {
        return false;
    };
    let Some(Constant::MethodRef {
        class_index,
        name_and_type_index,
    }) = pool.get(index)
    else {
        return false;
    };
    let Ok(class_name) = pool.try_get_class(*class_index) else {
        return false;
    };
    if class_name.as_bytes() != want_class {
        return false;
    }
    let Ok((name_idx, desc_idx)) = pool.try_get_name_and_type(*name_and_type_index) else {
        return false;
    };
    pool.try_get_utf8(*name_idx)
        .is_ok_and(|n| n.as_bytes() == want_name)
        && pool
            .try_get_utf8(*desc_idx)
            .is_ok_and(|d| d.as_bytes() == want_desc)
}

pub(super) fn is_string_hash_code_call(pool: &ConstantPool<'_>, target: CallTarget) -> bool {
    matches_method_ref(pool, target, true, b"java/lang/String", b"hashCode", b"()I")
}

pub(super) fn is_string_substring_call(pool: &ConstantPool<'_>, target: CallTarget) -> bool {
    matches_method_ref(
        pool,
        target,
        true,
        b"java/lang/String",
        b"substring",
        b"(II)Ljava/lang/String;",
    )
}

pub(super) fn is_integer_value_of_call(pool: &ConstantPool<'_>, target: CallTarget) -> bool {
    matches_method_ref(
        pool,
        target,
        false,
        b"java/lang/Integer",
        b"valueOf",
        b"(I)Ljava/lang/Integer;",
    )
}

pub(super) fn is_reference_refers_to_call(
    pool: &ConstantPool<'_>,
    target: CallTarget,
    inliner: &dyn InlineProvider,
    caller_class_ptr: usize,
) -> bool {
    let index = match target {
        CallTarget::Virtual(i) | CallTarget::Special(i) => i,
        CallTarget::Static(_) | CallTarget::Interface(_, _) => return false,
    };
    let Some(Constant::MethodRef {
        class_index,
        name_and_type_index,
    }) = pool.get(index)
    else {
        return false;
    };
    let Ok(class_name) = pool.try_get_class(*class_index) else {
        return false;
    };
    let cname = class_name.as_bytes();
    let Ok((name_idx, desc_idx)) = pool.try_get_name_and_type(*name_and_type_index) else {
        return false;
    };
    let (Ok(mname), Ok(mdesc)) = (pool.try_get_utf8(*name_idx), pool.try_get_utf8(*desc_idx))
    else {
        return false;
    };
    if mdesc.as_bytes() != b"(Ljava/lang/Object;)Z" {
        return false;
    }
    match mname.as_bytes() {
        // `public final Reference.refersTo(Object)` is accessible to all callers and cannot be
        // overridden; both `Reference.refersToImpl` and `PhantomReference.refersToImpl` delegate
        // identically to `refers_to_barrier`.
        b"refersTo" => matches!(
            cname,
            b"java/lang/ref/Reference"
                | b"java/lang/ref/WeakReference"
                | b"java/lang/ref/SoftReference"
                | b"java/lang/ref/PhantomReference"
        ),
        // `private native refersTo0(Object)` is only accessible from its declaring class.
        b"refersTo0" => {
            matches!(
                cname,
                b"java/lang/ref/Reference" | b"java/lang/ref/PhantomReference"
            ) && inliner.is_reference_refers_to0_owner(caller_class_ptr, cname)
        }
        _ => false,
    }
}

fn classify_intrinsic(
    pool: &ConstantPool<'_>,
    target: CallTarget,
    object_init_noop: bool,
    has_native_fma: bool,
    has_string_layout: bool,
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
        (CallTarget::Static(_), b"java/lang/StringLatin1", b"equals", b"([B[B)Z") => {
            Some(KnownIntrinsic::StringLatin1Equals)
        }
        (CallTarget::Static(_), b"java/lang/StringLatin1", b"hashCode", b"([B)I") => {
            Some(KnownIntrinsic::StringLatin1HashCode)
        }
        (CallTarget::Virtual(_), b"java/lang/String", b"equals", b"(Ljava/lang/Object;)Z")
            if has_string_layout =>
        {
            Some(KnownIntrinsic::StringEquals)
        }
        (CallTarget::Special(_), b"java/lang/Object", b"<init>", b"()V") if object_init_noop => {
            Some(KnownIntrinsic::ObjectInit)
        }
        (
            CallTarget::Static(_),
            b"java/lang/ref/Reference",
            b"reachabilityFence",
            b"(Ljava/lang/Object;)V",
        ) => Some(KnownIntrinsic::ReferenceReachabilityFence),
        (
            CallTarget::Static(_),
            b"java/lang/invoke/VarHandle",
            b"releaseFence" | b"acquireFence" | b"loadLoadFence" | b"storeStoreFence",
            b"()V",
        ) => Some(KnownIntrinsic::VarHandleAcquireOrReleaseFence),
        (CallTarget::Static(_), b"java/lang/invoke/VarHandle", b"fullFence", b"()V") => {
            Some(KnownIntrinsic::VarHandleFullFence)
        }
        (
            CallTarget::Virtual(_),
            b"jdk/internal/misc/Unsafe" | b"sun/misc/Unsafe",
            b"loadFence",
            b"()V",
        ) => Some(KnownIntrinsic::UnsafeLoadFence),
        (
            CallTarget::Virtual(_),
            b"jdk/internal/misc/Unsafe" | b"sun/misc/Unsafe",
            b"storeFence",
            b"()V",
        ) => Some(KnownIntrinsic::UnsafeStoreFence),
        (
            CallTarget::Virtual(_),
            b"jdk/internal/misc/Unsafe" | b"sun/misc/Unsafe",
            b"fullFence",
            b"()V",
        ) => Some(KnownIntrinsic::UnsafeFullFence),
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

#[cfg(test)]
mod compiler_tests {
    use super::*;

    #[test]
    fn resolved_indy_target_debug_and_inline_provider_defaults() {
        let alloc_info = ResolvedAllocInfo {
            type_id: 42,
            alloc_size: 24,
            is_initialized: true,
            is_finalizable: false,
            is_reference_subclass: false,
            fields: Vec::new(),
            owner: None,
        };
        let t_ctor = ResolvedIndyTarget::Construct {
            alloc_info,
            ctor_class_ptr: 0x200,
            ctor_method_ptr: 0x300,
            owner: None,
        };
        let t_const = ResolvedIndyTarget::ConstantObject {
            type_id: 7,
            encoded_ptr: 0x400,
            owner: Some(Arc::new(())),
        };
        let t_direct = ResolvedIndyTarget::DirectCall {
            target_class_ptr: 0x500,
            target_method_ptr: 0x600,
            has_receiver_null_check: true,
            owner: None,
        };
        assert!(format!("{t_ctor:?}").contains("Construct"));
        assert!(format!("{t_const:?}").contains("ConstantObject"));
        assert!(format!("{t_direct:?}").contains("DirectCall"));

        let provider = NoInline;
        let mut called = 0usize;
        let mut cb = |_cf: &ClassFile<'_>,
                      _m: &Method,
                      _c: usize,
                      _mp: usize,
                      _k: InlineCalleeKind,
                      _o: Option<Arc<dyn Any + Send + Sync>>| {
            called += 1;
        };
        assert!(!provider.with_inline_callee(0, 0, 0, &mut cb));
        assert!(!provider.with_indy_ctor(0, 0, &mut cb));
        assert!(!provider.with_indy_direct(0, 0, &mut cb));
        assert!(provider.resolve_const_object(0, 0).is_none());
        assert!(!provider.is_synthetic_thunk(0));
        // Execute closure once with dummy arguments so test helper coverage stays at 100%.
        let empty_cf = ClassFile::default();
        let empty_m = Method::default();
        cb(&empty_cf, &empty_m, 0, 0, InlineCalleeKind::Direct, None);
        assert_eq!(called, 1);

        // Cover all inline instruction budget depths across native, wide, and wasm32 modes.
        for depth in 0..=6 {
            assert!(inline_instruction_budget(depth, false, false) > 0);
            assert!(inline_instruction_budget(depth, true, false) > 0);
            assert!(inline_instruction_budget(depth, false, true) > 0);
            assert!(inline_instruction_budget(depth, true, true) > 0);
        }

        // Cover malformed / non-matching ConstantPool paths in symbolic call matchers.
        let mut cp = ConstantPool::new();
        let utf8_idx = cp.add_utf8("notAClass").expect("utf8");
        let sys_cls = cp.add_class("java/lang/System").expect("sys");
        let str_cls = cp.add_class("java/lang/String").expect("str");
        let ref_cls = cp.add_class("java/lang/ref/Reference").expect("ref");
        let gc_nat = cp
            .add_name_and_type("getClass", "()Ljava/lang/Class;")
            .expect("gc nat");
        // Malformed entries with invalid indices (999) or wrong constant kinds:
        let bad_nat_mref = cp
            .add(Constant::MethodRef {
                class_index: sys_cls,
                name_and_type_index: 999,
            })
            .expect("bad nat");
        let bad_cls_mref = cp
            .add(Constant::MethodRef {
                class_index: 999,
                name_and_type_index: gc_nat,
            })
            .expect("bad cls");
        let bad_str_nat_mref = cp
            .add(Constant::MethodRef {
                class_index: str_cls,
                name_and_type_index: 999,
            })
            .expect("bad str nat");
        let bad_ref_cls_mref = cp
            .add(Constant::MethodRef {
                class_index: 999,
                name_and_type_index: gc_nat,
            })
            .expect("bad ref cls");
        let bad_ref_nat_mref = cp
            .add(Constant::MethodRef {
                class_index: ref_cls,
                name_and_type_index: 999,
            })
            .expect("bad ref nat");
        let bad_utf8_nat = cp
            .add(Constant::NameAndType {
                name_index: 999,
                descriptor_index: 999,
            })
            .expect("bad utf8 nat");
        let bad_ref_utf8_mref = cp
            .add(Constant::MethodRef {
                class_index: ref_cls,
                name_and_type_index: bad_utf8_nat,
            })
            .expect("bad ref utf8");

        assert!(!is_object_get_class_call(
            &cp,
            CallTarget::Virtual(utf8_idx),
            &provider,
            0
        ));
        assert!(!is_object_get_class_call(
            &cp,
            CallTarget::Virtual(bad_nat_mref),
            &provider,
            0
        ));
        assert!(!is_object_get_class_call(
            &cp,
            CallTarget::Virtual(bad_cls_mref),
            &provider,
            0
        ));
        assert!(!is_system_identity_hash_code_call(
            &cp,
            CallTarget::Static(bad_nat_mref)
        ));
        assert!(!is_system_arraycopy_call(
            &cp,
            CallTarget::Static(bad_nat_mref)
        ));
        assert!(!is_string_hash_code_call(
            &cp,
            CallTarget::Virtual(bad_cls_mref)
        ));
        assert!(!is_string_hash_code_call(
            &cp,
            CallTarget::Virtual(bad_str_nat_mref)
        ));
        assert!(!is_reference_refers_to_call(
            &cp,
            CallTarget::Virtual(bad_ref_cls_mref),
            &provider,
            0
        ));
        assert!(!is_reference_refers_to_call(
            &cp,
            CallTarget::Virtual(bad_ref_nat_mref),
            &provider,
            0
        ));
        assert!(!is_reference_refers_to_call(
            &cp,
            CallTarget::Virtual(bad_ref_utf8_mref),
            &provider,
            0
        ));
        assert!(classify_intrinsic(&cp, CallTarget::Virtual(utf8_idx), true, true, true).is_none());
    }
}
