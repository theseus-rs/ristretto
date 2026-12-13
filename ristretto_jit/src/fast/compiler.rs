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
mod fields;
mod pipeline;

use crate::Error::InternalError;
use crate::Result;
use crate::fast::abi::{
    AllocIc, CallIc, FAST_INVOKE_INTERFACE, FAST_INVOKE_SPECIAL, FAST_INVOKE_STATIC,
    FAST_INVOKE_VIRTUAL, FastIcTable, FastJitContext, FastShadowFrame, FieldIc, FlatHeapAbi,
    IndyIc, InlineFrameEntry, MAX_REG_ARGS, StaticIc, TypeCheckIc, header_bits,
};
use crate::fast::arena::{ArenaStats, SharedJitArena};
use crate::instruction::CallTarget;
use crate::local_variables::LocalVariables;
use crate::reference_liveness::ReferenceLiveness;
use ahash::{AHashMap, AHashSet};
use cranelift::codegen::ir::{
    AtomicRmwOp, BlockArg, FuncRef, MemFlagsData, SigRef, StackSlot, StackSlotData, StackSlotKind,
};
use cranelift::codegen::isa::{OwnedTargetIsa, TargetIsa};
use cranelift::prelude::*;
use ristretto_classfile::attributes::ExceptionTableEntry;
use ristretto_classfile::{BaseType, ClassFile, Constant, ConstantPool, FieldAccessFlags, Method};
use std::any::Any;
use std::cell::Cell;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

#[cfg(debug_assertions)]
const ENABLE_VERIFIER: &str = "true";
#[cfg(not(debug_assertions))]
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

/// Maximum recursive bytecode inlining depth for hot callees (size-tiered by depth).
const MAX_INLINE_DEPTH: usize = 5;
/// Maximum total inlined bytecode instructions accumulated into a single root compiled method.
const MAX_TOTAL_INLINE_INSTRUCTIONS: usize = 600;

/// Returns the per-callee instruction budget at recursive inline `depth` (`0` = direct callee of root).
const fn inline_instruction_budget(depth: usize) -> usize {
    match depth {
        0..=1 => 140,
        2 => 80,
        3 => 48,
        _ => 28,
    }
}

/// Callback signature passed to [`InlineProvider::with_inline_callee`].
///
/// Arguments are `(class_file, method, declaring_class_ptr, method_ptr, lifetime_owner)`.
pub type InlineCalleeCallback<'a> =
    dyn FnMut(&ClassFile<'_>, &Method, usize, usize, Option<Arc<dyn Any + Send + Sync>>) + 'a;

/// Compile-time resolved instance field metadata supplied by [`InlineProvider`].
pub struct ResolvedInstanceField {
    pub byte_offset: u32,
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
    pub declaring_class_ptr: usize,
    pub owner: Option<Arc<dyn Any + Send + Sync>>,
}

impl std::fmt::Debug for ResolvedStaticField {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedStaticField")
            .field("cell_ptr", &self.cell_ptr)
            .field("is_volatile", &self.is_volatile)
            .field("is_final", &self.is_final)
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
    target_isa: OwnedTargetIsa,
    arena_slot: Arc<Mutex<Option<Arc<SharedJitArena>>>>,
    stats: Arc<ArenaStats>,
}

impl std::fmt::Debug for FastCompiler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FastCompiler")
            .field("target_isa", &self.target_isa.to_string())
            .field("arena_modules", &self.arena_module_count())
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
    liveness: ReferenceLiveness,
    frame_slot: Cell<Option<StackSlot>>,
    roots_slot: Cell<Option<StackSlot>>,
    capacity: usize,
    inherited_roots: Vec<Value>,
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
            FastShadowFrame::SIZE,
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
        // Always record exact bytecode offset and inline-frame index so slow helpers,
        // `Throwable.fillInStackTrace()`, and `StackWalker` observe exact Java frames.
        let bci_val = builder.ins().iconst(types::I32, i64::from(bci as u32));
        builder.ins().stack_store(
            types::I64,
            bci_val,
            frame_slot,
            FastShadowFrame::CURRENT_BCI_OFFSET,
        );
        let inline_val = builder
            .ins()
            .iconst(types::I32, i64::from(self.inline_frame_id));
        builder.ins().stack_store(
            types::I64,
            inline_val,
            frame_slot,
            FastShadowFrame::INLINE_FRAME_ID_OFFSET,
        );
        let Some(roots_slot) = self.ensure_roots_slot(builder) else {
            return Ok(());
        };
        let mut idx = 0usize;
        for &val in &self.inherited_roots {
            if idx >= self.capacity {
                break;
            }
            builder
                .ins()
                .stack_store(types::I64, val, roots_slot, (idx * 8) as i32);
            idx += 1;
        }
        for local_index in self.liveness.at(bci)? {
            if idx >= self.capacity {
                break;
            }
            let val = locals.get_object(builder, local_index)?;
            builder
                .ins()
                .stack_store(types::I64, val, roots_slot, (idx * 8) as i32);
            idx += 1;
        }
        for &val in stack_refs.iter().chain(extra_refs.iter()) {
            if idx >= self.capacity {
                break;
            }
            builder
                .ins()
                .stack_store(types::I64, val, roots_slot, (idx * 8) as i32);
            idx += 1;
        }
        let count_val = builder.ins().iconst(types::I64, idx as i64);
        builder.ins().stack_store(
            types::I64,
            count_val,
            frame_slot,
            FastShadowFrame::COUNT_OFFSET,
        );
        Ok(())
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
        let ptr_type = builder.func.dfg.value_type(meta.ctx_ptr);
        let sf = self.ensure_frame_slot(builder);
        let prev = builder.ins().load(
            ptr_type,
            MemFlagsData::trusted(),
            meta.ctx_ptr,
            FastJitContext::SHADOW_FRAME_TOP_OFFSET,
        );
        let slots_addr = if let Some(rs) = self.ensure_roots_slot(builder) {
            builder.ins().stack_addr(ptr_type, rs, 0)
        } else {
            let zero_cnt = builder.ins().iconst(types::I64, 0);
            builder
                .ins()
                .stack_store(types::I64, zero_cnt, sf, FastShadowFrame::COUNT_OFFSET);
            builder.ins().iconst(ptr_type, 0)
        };
        let sf_addr = builder.ins().stack_addr(ptr_type, sf, 0);
        builder
            .ins()
            .stack_store(ptr_type, prev, sf, FastShadowFrame::PREV_OFFSET);
        builder
            .ins()
            .stack_store(ptr_type, slots_addr, sf, FastShadowFrame::SLOTS_OFFSET);
        builder.ins().stack_store(
            ptr_type,
            meta.class_ptr,
            sf,
            FastShadowFrame::CLASS_PTR_OFFSET,
        );
        builder.ins().stack_store(
            ptr_type,
            meta.method_ptr,
            sf,
            FastShadowFrame::METHOD_PTR_OFFSET,
        );
        builder.ins().stack_store(
            ptr_type,
            meta.ic_table_ptr,
            sf,
            FastShadowFrame::IC_TABLE_PTR_OFFSET,
        );
        builder.ins().store(
            MemFlagsData::trusted(),
            sf_addr,
            meta.ctx_ptr,
            FastJitContext::SHADOW_FRAME_TOP_OFFSET,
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
                FastJitContext::SHADOW_FRAME_TOP_OFFSET,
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
        let bci_val = builder.ins().iconst(types::I32, bci as i64);
        builder.ins().stack_store(
            types::I64,
            bci_val,
            frame_slot,
            FastShadowFrame::CURRENT_BCI_OFFSET,
        );
        let inline_val = builder
            .ins()
            .iconst(types::I32, i64::from(self.inline_frame_id));
        builder.ins().stack_store(
            types::I64,
            inline_val,
            frame_slot,
            FastShadowFrame::INLINE_FRAME_ID_OFFSET,
        );
        let Some(roots_slot) = self.ensure_roots_slot(builder) else {
            return;
        };
        let mut idx = 0usize;
        for &val in self.inherited_roots.iter().chain(extra_refs.iter()) {
            if idx >= self.capacity {
                break;
            }
            builder
                .ins()
                .stack_store(types::I64, val, roots_slot, (idx * 8) as i32);
            idx += 1;
        }
        let count_val = builder.ins().iconst(types::I64, idx as i64);
        builder.ins().stack_store(
            types::I64,
            count_val,
            frame_slot,
            FastShadowFrame::COUNT_OFFSET,
        );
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
    indy_count: usize,
    max_call_args: usize,
    next_scope_id: usize,
    total_inlined_instructions: usize,
    has_loops: bool,
    has_allocs: bool,
    has_ref_stores: bool,
    has_monitors: bool,
    has_unfolded_ic_slow: bool,
    inline_plan: AHashMap<(usize, usize), (usize, u32)>,
    inline_frames: Vec<InlineFrameEntry>,
    retained_owners: Vec<Arc<dyn Any + Send + Sync>>,
}

impl PrecountState {
    fn new() -> Self {
        Self {
            alloc_count: 0,
            field_count: 0,
            static_count: 0,
            type_check_count: 0,
            aastore_count: 0,
            ldc_count: 0,
            call_count: 0,
            indy_count: 0,
            max_call_args: 0,
            next_scope_id: 1,
            total_inlined_instructions: 0,
            has_loops: false,
            has_allocs: false,
            has_ref_stores: false,
            has_monitors: false,
            has_unfolded_ic_slow: false,
            inline_plan: AHashMap::default(),
            inline_frames: Vec::new(),
            retained_owners: Vec::new(),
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
}

enum ThrowPolicy<'a> {
    Local,
    DirectEpilogue,
    LazyDispatch(&'a mut Option<Block>),
}

/// Immutable SSA facts propagated down the bytecode CFG dominator tree.
#[derive(Clone, Default)]
#[expect(
    clippy::struct_field_names,
    reason = "matches BarrierElisionState field names for dominator-tree snapshots"
)]
pub(super) struct ImmutableFacts {
    pub(super) known_non_null: AHashSet<Value>,
    pub(super) known_nulls: AHashSet<Value>,
    pub(super) known_array_length: AHashMap<Value, Value>,
    pub(super) known_type_id: AHashMap<Value, u32>,
}

/// Intra-procedural state for V8-style write-barrier elision and dominator-tree SSA fact
/// propagation (`known_non_null`, `known_array_length`, `known_type_id`).
#[derive(Default)]
pub(super) struct BarrierElisionState {
    fresh_young: AHashSet<Value>,
    unescaped_fresh: AHashSet<Value>,
    fresh_written_fields: AHashSet<(Value, u32)>,
    dirty_slots: AHashSet<(Value, u32)>,
    known_non_null: AHashSet<Value>,
    known_nulls: AHashSet<Value>,
    known_array_length: AHashMap<Value, Value>,
    known_type_id: AHashMap<Value, u32>,
}

impl BarrierElisionState {
    pub(super) fn snapshot_immutable(&self) -> ImmutableFacts {
        ImmutableFacts {
            known_non_null: self.known_non_null.clone(),
            known_nulls: self.known_nulls.clone(),
            known_array_length: self.known_array_length.clone(),
            known_type_id: self.known_type_id.clone(),
        }
    }

    pub(super) fn restore_from_dominator(&mut self, dom: &ImmutableFacts) {
        self.fresh_young.clear();
        self.unescaped_fresh.clear();
        self.fresh_written_fields.clear();
        self.dirty_slots.clear();
        self.known_non_null.clone_from(&dom.known_non_null);
        self.known_nulls.clone_from(&dom.known_nulls);
        self.known_array_length.clone_from(&dom.known_array_length);
        self.known_type_id.clone_from(&dom.known_type_id);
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
    }

    pub(super) fn on_safepoint_or_call(&mut self) {
        self.fresh_young.clear();
        self.unescaped_fresh.clear();
        self.fresh_written_fields.clear();
        self.dirty_slots.clear();
    }

    pub(super) fn record_fresh_young(&mut self, obj: Value) {
        self.fresh_young.insert(obj);
        self.unescaped_fresh.insert(obj);
        self.known_non_null.insert(obj);
    }

    pub(super) fn record_non_null(&mut self, obj: Value) {
        self.known_non_null.insert(obj);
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
    }

    pub(super) fn known_type_id(&self, obj: Value) -> Option<u32> {
        self.known_type_id.get(&obj).copied()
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
        let mut child = Self::default();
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
            for &(obj, off) in &self.dirty_slots {
                if obj == val {
                    child.dirty_slots.insert((obj, off));
                }
            }
        }
        child
    }
}

struct EmitCtx<'a> {
    isa: &'a dyn TargetIsa,
    heap: FlatHeapAbi,
    constant_pool: &'a ConstantPool<'a>,
    exception_table: &'a [ExceptionTableEntry],
    helpers: &'a FastHelpers,
    shadow: &'a ShadowState,
    ctx_ptr: Value,
    class_ptr: Value,
    method_ptr: Value,
    declaring_class_ptr: usize,
    ic_table_ptr: Value,
    safepoint_flag_ptr: Option<Value>,
    satb_active_ptr: Option<Value>,
    card_table_bias: Option<Value>,
    arena_base: Option<Value>,
    arena_len: Option<Value>,
    has_calls: bool,
    rce_elided_bcis: AHashSet<usize>,
    epilogue_block: Block,
    return_block: Block,
    return_emitted: bool,
    call_args_slot: Option<StackSlot>,
    direct_sigs: [SigRef; MAX_REG_ARGS + 2],
    pending_dispatches: &'a mut Vec<PendingExceptionDispatch>,
    throw_policy: ThrowPolicy<'a>,
    ic_table: &'a FastIcTable,
    method_kind_flags: i32,
    emit_final_freeze: bool,
    return_base_type: Option<BaseType>,
    scope_id: usize,
    cursors: &'a mut IcCursors,
    inliner: &'a dyn InlineProvider,
    inline_plan: &'a AHashMap<(usize, usize), (usize, u32)>,
    barrier_elision: BarrierElisionState,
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
            .iconst(types::I64, std::ptr::from_ref(ptr) as usize as i64))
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
            .iconst(types::I64, std::ptr::from_ref(ptr) as usize as i64))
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
            .iconst(types::I64, std::ptr::from_ref(ptr) as usize as i64))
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
            .iconst(types::I64, std::ptr::from_ref(ptr) as usize as i64))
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
            .iconst(types::I64, std::ptr::from_ref(ptr) as usize as i64))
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
            .iconst(types::I64, std::ptr::from_ref(ptr) as usize as i64))
    }

    fn next_call_ic(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        initial_state: u32,
    ) -> Result<Value> {
        let ptr = self
            .ic_table
            .calls
            .get(self.cursors.call)
            .ok_or_else(|| InternalError("call IC index overflow".to_owned()))?;
        ptr.state.store(initial_state, Ordering::Relaxed);
        self.cursors.call += 1;
        Ok(builder
            .ins()
            .iconst(types::I64, std::ptr::from_ref(ptr) as usize as i64))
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
            .iconst(types::I64, std::ptr::from_ref(ptr) as usize as i64))
    }

    fn throw_target(&mut self, builder: &mut FunctionBuilder<'_>, bci: usize) -> Block {
        match &mut self.throw_policy {
            ThrowPolicy::Local => {
                let pc_u16 = u16::try_from(bci).unwrap_or(u16::MAX);
                if self
                    .exception_table
                    .iter()
                    .any(|e| e.range_pc.contains(&pc_u16))
                {
                    let dispatch = builder.create_block();
                    self.pending_dispatches.push(PendingExceptionDispatch {
                        dispatch_block: dispatch,
                        bci,
                    });
                    dispatch
                } else {
                    self.epilogue_block
                }
            }
            ThrowPolicy::DirectEpilogue => self.epilogue_block,
            ThrowPolicy::LazyDispatch(slot) => *slot.get_or_insert_with(|| builder.create_block()),
        }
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
            FastJitContext::PENDING_EXCEPTION_OFFSET,
        );
        let cont = builder.create_block();
        let target = self.throw_target(builder, bci);
        if target == self.epilogue_block {
            let zero = builder.ins().iconst(types::I64, 0);
            builder
                .ins()
                .brif(exc, target, &[BlockArg::Value(zero)], cont, &[]);
        } else {
            builder.ins().brif(exc, target, &[], cont, &[]);
        }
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
        let ok_block = builder.create_block();
        let null_block = builder.create_block();
        builder.set_cold_block(null_block);
        builder.ins().brif(obj, ok_block, &[], null_block, &[]);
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
        let ptr_type = builder.func.dfg.value_type(self.ctx_ptr);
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
                    FastJitContext::SATB_ACTIVE_OFFSET,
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
                .load(types::I64, MemFlagsData::trusted(), slot_addr, 0);
            let satb_call_block = builder.create_block();
            builder.set_cold_block(satb_call_block);
            builder
                .ins()
                .brif(old_val, satb_call_block, &[], after_satb, &[]);
            builder.switch_to_block(satb_call_block);
            let leaf_prev = self
                .shadow
                .spill_and_link(builder, locals, stack_refs, extra_refs, bci)?;
            builder
                .ins()
                .call(self.helpers.satb_barrier, &[self.ctx_ptr, old_val]);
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

        // 3. Flat card mark.
        //    Plain 1-byte store (`mov byte [card_addr], 0` on x86-64, `strb` on AArch64): the
        //    collector clears dirty cards *before* initiating the SeqCst mutator handshake and
        //    scans them *after* the handshake, and no safepoint exists between (2) and (3).
        if elide_card {
            return Ok(());
        }
        let card_table_bias = self.card_table_bias.unwrap_or_else(|| {
            builder.ins().load(
                ptr_type,
                MemFlagsData::trusted().with_readonly(true),
                self.ctx_ptr,
                FastJitContext::CARD_TABLE_BIAS_OFFSET,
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
                    types::I64,
                    MemFlagsData::trusted().with_readonly(true),
                    self.ctx_ptr,
                    FastJitContext::ARENA_BASE_OFFSET,
                )
            });
            let arena_len = self.arena_len.unwrap_or_else(|| {
                builder.ins().load(
                    types::I64,
                    MemFlagsData::trusted().with_readonly(true),
                    self.ctx_ptr,
                    FastJitContext::ARENA_LEN_OFFSET,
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
            builder.ins().call(
                self.helpers.card_mark_slow,
                &[self.ctx_ptr, owner_obj, slot_addr],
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
        let cur = builder.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            self.ctx_ptr,
            FastJitContext::TLAB_CURSOR_OFFSET,
        );
        let lim = builder.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            self.ctx_ptr,
            FastJitContext::TLAB_LIMIT_OFFSET,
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
            FastJitContext::TLAB_CURSOR_OFFSET,
        );
        let objs = builder.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            self.ctx_ptr,
            FastJitContext::LOCAL_ALLOC_OBJECTS_OFFSET,
        );
        let objs_next = builder.ins().iadd_imm_s(objs, 1);
        builder.ins().store(
            MemFlagsData::trusted(),
            objs_next,
            self.ctx_ptr,
            FastJitContext::LOCAL_ALLOC_OBJECTS_OFFSET,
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
            builder.append_block_param(loop32_check, types::I64);
            builder.append_block_param(tail16_check, types::I64);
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
            FastJitContext::ALLOC_MARK_WORD_OFFSET,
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
        let bit_idx = builder.ins().ushr_imm_s(cur, 4);
        let one = builder.ins().iconst(types::I64, 1);
        let bit_mask = builder.ins().ishl(one, bit_idx);
        if self.isa.name() == "x64" {
            // x86-64 TSO single-writer Release store:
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
    let reenter_block = builder.create_block();
    let inc_block = builder.create_block();
    let try_fresh_block = builder.create_block();
    let cas_check_block = builder.create_block();
    let cas_block = builder.create_block();
    let acquire_done_block = builder.create_block();
    let slow_block = builder.create_block();
    builder.set_cold_block(slow_block);
    let done_block = builder.create_block();

    let cur_obj = builder.ins().load(
        types::I64,
        MemFlagsData::trusted(),
        ctx_ptr,
        FastJitContext::THIN_LOCK_OBJ_OFFSET,
    );
    let is_same = builder.ins().icmp(IntCC::Equal, cur_obj, obj);
    builder
        .ins()
        .brif(is_same, reenter_block, &[], try_fresh_block, &[]);

    builder.switch_to_block(reenter_block);
    let depth = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        ctx_ptr,
        FastJitContext::THIN_LOCK_DEPTH_OFFSET,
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
        FastJitContext::THIN_LOCK_DEPTH_OFFSET,
    );
    builder.ins().jump(done_block, &[]);

    builder.switch_to_block(try_fresh_block);
    builder
        .ins()
        .brif(cur_obj, slow_block, &[], cas_check_block, &[]);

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
    builder.ins().store(
        MemFlagsData::trusted(),
        obj,
        ctx_ptr,
        FastJitContext::THIN_LOCK_OBJ_OFFSET,
    );
    let one = builder.ins().iconst(types::I32, 1);
    builder.ins().store(
        MemFlagsData::trusted(),
        one,
        ctx_ptr,
        FastJitContext::THIN_LOCK_DEPTH_OFFSET,
    );
    builder.ins().jump(done_block, &[]);

    builder.switch_to_block(slow_block);
    emit_slow_spill(builder)?;
    let bci_v = builder.ins().iconst(types::I32, bci as i64);
    builder
        .ins()
        .call(monitorenter_helper, &[ctx_ptr, bci_v, obj]);
    emit_slow_after_call(builder, done_block);

    builder.switch_to_block(done_block);
    Ok(())
}

/// Emits an inline uncontended thin-lock monitor release (`depth > 1` decrement or `01 -> 00` CAS
/// on `ObjectHeader::mark_word[12..14]`), falling back to `monitorexit_helper` only for inflated,
/// contended (`11`), nested, or unbalanced monitors.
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
    let check_depth_block = builder.create_block();
    let dec_block = builder.create_block();
    let release_check_block = builder.create_block();
    let cas_release_block = builder.create_block();
    let clear_slot_block = builder.create_block();
    let slow_block = builder.create_block();
    builder.set_cold_block(slow_block);
    let done_block = builder.create_block();

    let cur_obj = builder.ins().load(
        types::I64,
        MemFlagsData::trusted(),
        ctx_ptr,
        FastJitContext::THIN_LOCK_OBJ_OFFSET,
    );
    let is_same = builder.ins().icmp(IntCC::Equal, cur_obj, obj);
    builder
        .ins()
        .brif(is_same, check_depth_block, &[], slow_block, &[]);

    builder.switch_to_block(check_depth_block);
    let depth = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        ctx_ptr,
        FastJitContext::THIN_LOCK_DEPTH_OFFSET,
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
        FastJitContext::THIN_LOCK_DEPTH_OFFSET,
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
    let zero64 = builder.ins().iconst(types::I64, 0);
    builder.ins().store(
        MemFlagsData::trusted(),
        zero64,
        ctx_ptr,
        FastJitContext::THIN_LOCK_OBJ_OFFSET,
    );
    let zero32 = builder.ins().iconst(types::I32, 0);
    builder.ins().store(
        MemFlagsData::trusted(),
        zero32,
        ctx_ptr,
        FastJitContext::THIN_LOCK_DEPTH_OFFSET,
    );
    builder.ins().jump(done_block, &[]);

    builder.switch_to_block(slow_block);
    emit_slow_spill(builder)?;
    let bci_v = builder.ins().iconst(types::I32, bci as i64);
    builder
        .ins()
        .call(monitorexit_helper, &[ctx_ptr, bci_v, obj]);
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
