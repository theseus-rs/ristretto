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
mod dispatch;
mod fields;
mod pipeline;

use crate::Error::InternalError;
use crate::Result;
use crate::fast::abi::{
    AllocIc, CallIc, FAST_INVOKE_INTERFACE, FAST_INVOKE_SPECIAL, FAST_INVOKE_STATIC,
    FAST_INVOKE_VIRTUAL, FastIcTable, FastJitContext, FastShadowFrame, FieldIc, FlatHeapAbi,
    InlineFrameEntry, MAX_REG_ARGS, StaticIc, TypeCheckIc, symbols,
};
use crate::instruction::CallTarget;
use crate::local_variables::LocalVariables;
use crate::reference_liveness::ReferenceLiveness;
use ahash::AHashMap;
use cranelift::codegen::ir::{AtomicRmwOp, BlockArg, FuncRef, MemFlagsData, SigRef, StackSlot};
use cranelift::codegen::isa::{OwnedTargetIsa, TargetIsa};
use cranelift::jit::JITModule;
use cranelift::module::{Linkage, Module};
use cranelift::prelude::*;
use ristretto_classfile::attributes::ExceptionTableEntry;
use ristretto_classfile::{BaseType, ClassFile, Constant, ConstantPool, Method};
use std::any::Any;
use std::sync::Arc;

#[cfg(debug_assertions)]
const ENABLE_VERIFIER: &str = "true";
#[cfg(not(debug_assertions))]
const ENABLE_VERIFIER: &str = "false";

/// Exact IEEE-754 single-precision remainder matching JVMS §6.5.frem.
extern "C" fn jit_frem(a: f32, b: f32) -> f32 {
    a % b
}

/// Exact IEEE-754 double-precision remainder matching JVMS §6.5.drem.
extern "C" fn jit_drem(a: f64, b: f64) -> f64 {
    a % b
}

/// Maximum recursive bytecode inlining depth for small hot callees.
const MAX_INLINE_DEPTH: usize = 2;
/// Maximum instruction count of an inlinable callee (covers constructors, accessors, and hot helpers).
const MAX_INLINE_INSTRUCTIONS: usize = 260;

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
}

impl std::fmt::Debug for FastCompiler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FastCompiler")
            .field("target_isa", &self.target_isa.to_string())
            .finish()
    }
}

const _: () = assert!(AllocIc::STATE_OFFSET == 0);
const _: () = assert!(FieldIc::STATE_OFFSET == 0);
const _: () = assert!(StaticIc::STATE_OFFSET == 0);
const _: () = assert!(TypeCheckIc::STATE_OFFSET == 0);
const _: () = assert!(CallIc::STATE_OFFSET == 0);

struct FastHelpers {
    safepoint_poll: FuncRef,
    satb_barrier: FuncRef,
    card_mark_slow: FuncRef,
    alloc_object_slow: FuncRef,
    newarray_slow: FuncRef,
    anewarray_slow: FuncRef,
    multianewarray_slow: FuncRef,
    getfield_slow: FuncRef,
    putfield_slow: FuncRef,
    getstatic_slow: FuncRef,
    putstatic_slow: FuncRef,
    aastore_slow: FuncRef,
    checkcast_slow: FuncRef,
    instanceof_slow: FuncRef,
    ldc_slow: FuncRef,
    invoke_slow: FuncRef,
    throw_npe: FuncRef,
    throw_aioobe: FuncRef,
    throw_arith: FuncRef,
    throw_stack_overflow: FuncRef,
    athrow: FuncRef,
    exception_matches: FuncRef,
    take_exception: FuncRef,
    nano_time: FuncRef,
    frem: FuncRef,
    drem: FuncRef,
}

impl FastHelpers {
    fn declare(module: &mut JITModule, builder: &mut FunctionBuilder<'_>) -> Result<Self> {
        let ptr = module.target_config().pointer_type();
        let mut decl = |name: &str, params: &[Type], returns: &[Type]| -> Result<FuncRef> {
            let mut sig = module.make_signature();
            for &p in params {
                sig.params.push(AbiParam::new(p));
            }
            for &r in returns {
                sig.returns.push(AbiParam::new(r));
            }
            let id = module
                .declare_function(name, Linkage::Import, &sig)
                .map_err(|e| InternalError(format!("Failed to declare {name}: {e}")))?;
            Ok(module.declare_func_in_func(id, builder.func))
        };

        Ok(Self {
            // (ctx)
            safepoint_poll: decl(symbols::SAFEPOINT_POLL, &[ptr], &[])?,
            // (ctx, old_ref: i64)
            satb_barrier: decl(symbols::SATB_BARRIER, &[ptr, types::I64], &[])?,
            // (ctx, owner: i64, slot_addr: i64)
            card_mark_slow: decl(symbols::CARD_MARK_SLOW, &[ptr, types::I64, types::I64], &[])?,
            // (ctx, bci: i32, class_ptr: ptr, cp_idx: i32, ic_ptr: ptr, ic_table_ptr: ptr) -> i64
            alloc_object_slow: decl(
                symbols::ALLOC_OBJECT_SLOW,
                &[ptr, types::I32, ptr, types::I32, ptr, ptr],
                &[types::I64],
            )?,
            // (ctx, bci: i32, atype_code: i32, count: i32) -> i64
            newarray_slow: decl(
                symbols::NEWARRAY_SLOW,
                &[ptr, types::I32, types::I32, types::I32],
                &[types::I64],
            )?,
            // (ctx, bci: i32, class_ptr: ptr, cp_idx: i32, count: i32, ic_ptr: ptr, ic_table_ptr: ptr) -> i64
            anewarray_slow: decl(
                symbols::ANEWARRAY_SLOW,
                &[ptr, types::I32, ptr, types::I32, types::I32, ptr, ptr],
                &[types::I64],
            )?,
            // (ctx, bci: i32, class_ptr: ptr, cp_idx: i32, dims_ptr: ptr, dims_len: i32) -> i64
            multianewarray_slow: decl(
                symbols::MULTIANEWARRAY_SLOW,
                &[ptr, types::I32, ptr, types::I32, ptr, types::I32],
                &[types::I64],
            )?,
            // (ctx, bci: i32, class_ptr: ptr, cp_idx: i32, obj: i64, ic_ptr: ptr, ic_table_ptr: ptr) -> i64
            getfield_slow: decl(
                symbols::GETFIELD_SLOW,
                &[ptr, types::I32, ptr, types::I32, types::I64, ptr, ptr],
                &[types::I64],
            )?,
            // (ctx, bci: i32, class_ptr: ptr, cp_idx: i32, obj: i64, val: i64, ic_ptr: ptr, ic_table_ptr: ptr)
            putfield_slow: decl(
                symbols::PUTFIELD_SLOW,
                &[
                    ptr,
                    types::I32,
                    ptr,
                    types::I32,
                    types::I64,
                    types::I64,
                    ptr,
                    ptr,
                ],
                &[],
            )?,
            // (ctx, bci: i32, class_ptr: ptr, cp_idx: i32, ic_ptr: ptr, ic_table_ptr: ptr) -> i64
            getstatic_slow: decl(
                symbols::GETSTATIC_SLOW,
                &[ptr, types::I32, ptr, types::I32, ptr, ptr],
                &[types::I64],
            )?,
            // (ctx, bci: i32, class_ptr: ptr, cp_idx: i32, val: i64, ic_ptr: ptr, ic_table_ptr: ptr)
            putstatic_slow: decl(
                symbols::PUTSTATIC_SLOW,
                &[ptr, types::I32, ptr, types::I32, types::I64, ptr, ptr],
                &[],
            )?,
            // (ctx, bci: i32, arr: i64, idx: i32, val: i64)
            aastore_slow: decl(
                symbols::AASTORE_SLOW,
                &[ptr, types::I32, types::I64, types::I32, types::I64],
                &[],
            )?,
            // (ctx, bci: i32, class_ptr: ptr, cp_idx: i32, obj: i64, ic_ptr: ptr, ic_table_ptr: ptr)
            checkcast_slow: decl(
                symbols::CHECKCAST_SLOW,
                &[ptr, types::I32, ptr, types::I32, types::I64, ptr, ptr],
                &[],
            )?,
            // (ctx, bci: i32, class_ptr: ptr, cp_idx: i32, obj: i64, ic_ptr: ptr, ic_table_ptr: ptr) -> i32
            instanceof_slow: decl(
                symbols::INSTANCEOF_SLOW,
                &[ptr, types::I32, ptr, types::I32, types::I64, ptr, ptr],
                &[types::I32],
            )?,
            // (ctx, bci: i32, class_ptr: ptr, cp_idx: i32) -> i64
            ldc_slow: decl(
                symbols::LDC_SLOW,
                &[ptr, types::I32, ptr, types::I32],
                &[types::I64],
            )?,
            // (ctx, bci: i32, class_ptr: ptr, kind: i32, cp_idx: i32, ic_ptr: ptr, ic_table_ptr: ptr, args_ptr: ptr, nargs: i32) -> i64
            invoke_slow: decl(
                symbols::INVOKE_SLOW,
                &[
                    ptr,
                    types::I32,
                    ptr,
                    types::I32,
                    types::I32,
                    ptr,
                    ptr,
                    ptr,
                    types::I32,
                ],
                &[types::I64],
            )?,
            // (ctx, bci: i32)
            throw_npe: decl(symbols::THROW_NPE, &[ptr, types::I32], &[])?,
            // (ctx, bci: i32, idx: i32, len: i32)
            throw_aioobe: decl(
                symbols::THROW_AIOOBE,
                &[ptr, types::I32, types::I32, types::I32],
                &[],
            )?,
            // (ctx, bci: i32)
            throw_arith: decl(symbols::THROW_ARITH, &[ptr, types::I32], &[])?,
            // (ctx, bci: i32)
            throw_stack_overflow: decl(symbols::THROW_STACK_OVERFLOW, &[ptr, types::I32], &[])?,
            // (ctx, bci: i32, exc: i64)
            athrow: decl(symbols::ATHROW, &[ptr, types::I32, types::I64], &[])?,
            // (ctx, class_ptr: ptr, catch_type_idx: i32) -> i32
            exception_matches: decl(
                symbols::EXCEPTION_MATCHES,
                &[ptr, ptr, types::I32],
                &[types::I32],
            )?,
            // (ctx) -> i64
            take_exception: decl(symbols::TAKE_EXCEPTION, &[ptr], &[types::I64])?,
            // () -> i64
            nano_time: decl(symbols::NANO_TIME, &[], &[types::I64])?,
            // (a: f32, b: f32) -> f32
            frem: decl(symbols::FREM, &[types::F32, types::F32], &[types::F32])?,
            // (a: f64, b: f64) -> f64
            drem: decl(symbols::DREM, &[types::F64, types::F64], &[types::F64])?,
        })
    }
}

/// Compile-time recognized Java intrinsic calls lowered directly to native IR.
#[derive(Clone, Copy)]
enum KnownIntrinsic {
    SystemNanoTime,
    LongNumberOfLeadingZeros,
    IntNumberOfLeadingZeros,
    MathMinInt,
    MathMaxInt,
    MathMinLong,
    MathMaxLong,
    ObjectInit,
}

fn classify_intrinsic(
    pool: &ConstantPool<'_>,
    target: CallTarget,
    object_init_noop: bool,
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
        (CallTarget::Static(_), b"java/lang/System", b"nanoTime", b"()J") => {
            Some(KnownIntrinsic::SystemNanoTime)
        }
        (CallTarget::Static(_), b"java/lang/Long", b"numberOfLeadingZeros", b"(J)I") => {
            Some(KnownIntrinsic::LongNumberOfLeadingZeros)
        }
        (CallTarget::Static(_), b"java/lang/Integer", b"numberOfLeadingZeros", b"(I)I") => {
            Some(KnownIntrinsic::IntNumberOfLeadingZeros)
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
        (CallTarget::Special(_), b"java/lang/Object", b"<init>", b"()V") if object_init_noop => {
            Some(KnownIntrinsic::ObjectInit)
        }
        _ => None,
    }
}

struct ShadowState {
    liveness: ReferenceLiveness,
    frame_slot: StackSlot,
    roots_slot: Option<StackSlot>,
    capacity: usize,
    inherited_roots: Vec<Value>,
    inline_frame_id: u32,
}

impl ShadowState {
    fn spill(
        &self,
        builder: &mut FunctionBuilder<'_>,
        locals: &LocalVariables,
        stack_refs: &[Value],
        extra_refs: &[Value],
        bci: usize,
    ) -> Result<()> {
        // Always record exact bytecode offset and inline-frame index so slow helpers,
        // `Throwable.fillInStackTrace()`, and `StackWalker` observe exact Java frames.
        let bci_val = builder.ins().iconst(types::I32, i64::from(bci as u32));
        builder.ins().stack_store(
            types::I64,
            bci_val,
            self.frame_slot,
            FastShadowFrame::CURRENT_BCI_OFFSET,
        );
        let inline_val = builder
            .ins()
            .iconst(types::I32, i64::from(self.inline_frame_id));
        builder.ins().stack_store(
            types::I64,
            inline_val,
            self.frame_slot,
            FastShadowFrame::INLINE_FRAME_ID_OFFSET,
        );
        let Some(roots_slot) = self.roots_slot else {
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
            self.frame_slot,
            FastShadowFrame::COUNT_OFFSET,
        );
        Ok(())
    }
}

#[derive(Default)]
struct IcCursors {
    alloc: usize,
    field: usize,
    static_slot: usize,
    type_check: usize,
    call: usize,
}

struct PrecountState {
    alloc_count: usize,
    field_count: usize,
    static_count: usize,
    type_check_count: usize,
    call_count: usize,
    max_call_args: usize,
    next_scope_id: usize,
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
            call_count: 0,
            max_call_args: 0,
            next_scope_id: 1,
            inline_plan: AHashMap::default(),
            inline_frames: Vec::new(),
            retained_owners: Vec::new(),
        }
    }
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

struct EmitCtx<'a> {
    isa: &'a dyn TargetIsa,
    heap: FlatHeapAbi,
    constant_pool: &'a ConstantPool<'a>,
    exception_table: &'a [ExceptionTableEntry],
    helpers: &'a FastHelpers,
    shadow: &'a ShadowState,
    ctx_ptr: Value,
    class_ptr: Value,
    declaring_class_ptr: usize,
    ic_table_ptr: Value,
    safepoint_flag_ptr: Value,
    satb_active_ptr: Value,
    card_table_bias: Value,
    arena_base: Value,
    arena_len: Value,
    epilogue_block: Block,
    return_block: Block,
    return_emitted: bool,
    call_args_slot: Option<StackSlot>,
    direct_sigs: [SigRef; MAX_REG_ARGS + 2],
    pending_dispatches: &'a mut Vec<PendingExceptionDispatch>,
    throw_policy: ThrowPolicy<'a>,
    ic_table: &'a FastIcTable,
    method_kind_flags: i32,
    return_base_type: Option<BaseType>,
    scope_id: usize,
    cursors: &'a mut IcCursors,
    inliner: &'a dyn InlineProvider,
    inline_plan: &'a AHashMap<(usize, usize), (usize, u32)>,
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
        ptr.state
            .store(initial_state, std::sync::atomic::Ordering::Relaxed);
        self.cursors.call += 1;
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
    /// dispatches to exception handler / epilogue.
    fn emit_null_check(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        locals: &LocalVariables,
        stack_refs: &[Value],
        obj: Value,
        bci: usize,
    ) -> Result<()> {
        let ok_block = builder.create_block();
        let null_block = builder.create_block();
        builder.set_cold_block(null_block);
        builder.ins().brif(obj, ok_block, &[], null_block, &[]);
        builder.switch_to_block(null_block);
        self.shadow.spill(builder, locals, stack_refs, &[], bci)?;
        let bci_v = builder.ins().iconst(types::I32, bci as i64);
        builder
            .ins()
            .call(self.helpers.throw_npe, &[self.ctx_ptr, bci_v]);
        self.jump_to_throw(builder, bci);
        builder.switch_to_block(ok_block);
        Ok(())
    }

    /// Emits an inline reference write barrier (SATB pre-write check + flat card mark with
    /// non-arena / External LOS fallback) surrounding `store_val` into `slot_addr` of `owner_obj`.
    fn emit_ref_store_with_barrier(
        &self,
        builder: &mut FunctionBuilder<'_>,
        locals: &LocalVariables,
        stack_refs: &[Value],
        extra_refs: &[Value],
        owner_obj: Value,
        slot_addr: Value,
        new_val: Value,
        bci: usize,
        volatile: bool,
        slot_in_arena: bool,
    ) -> Result<()> {
        // 1. SATB pre-write check (1-byte Acquire load, predicted-not-taken when marking is inactive).
        let satb_flag =
            builder
                .ins()
                .atomic_load(types::I8, MemFlagsData::trusted(), self.satb_active_ptr);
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
        self.shadow
            .spill(builder, locals, stack_refs, extra_refs, bci)?;
        builder
            .ins()
            .call(self.helpers.satb_barrier, &[self.ctx_ptr, old_val]);
        builder.ins().jump(after_satb, &[]);

        builder.switch_to_block(after_satb);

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
        //    When `slot_addr` is guaranteed to lie inside the contiguous Unix `mmap` arena
        //    (e.g. a final non-LOS class), emit an unconditional branchless atomic card mark
        //    (dirtying a card on a null write is a harmless conservative false positive).
        if slot_in_arena && self.heap.arena_always_contiguous {
            let shifted = builder
                .ins()
                .ushr_imm_s(slot_addr, i64::from(self.heap.card_shift));
            let card_addr = builder.ins().iadd(self.card_table_bias, shifted);
            let dirty = builder
                .ins()
                .iconst(types::I8, i64::from(self.heap.card_dirty));
            // Full SeqCst fence + atomic card store closes the Dekker store-load race against
            // concurrent `scan_and_clear_dirty_cards` on x86-64, AArch64, and RISC-V.
            builder.ins().fence();
            builder
                .ins()
                .atomic_store(MemFlagsData::trusted(), dirty, card_addr);
        } else {
            let card_check = builder.create_block();
            let after_card = builder.create_block();
            builder
                .ins()
                .brif(new_val, card_check, &[], after_card, &[]);

            builder.switch_to_block(card_check);
            let rel = builder.ins().isub(slot_addr, self.arena_base);
            let in_arena = builder
                .ins()
                .icmp(IntCC::UnsignedLessThan, rel, self.arena_len);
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
            let card_addr = builder.ins().iadd(self.card_table_bias, shifted);
            let dirty = builder
                .ins()
                .iconst(types::I8, i64::from(self.heap.card_dirty));
            // Full SeqCst fence + atomic card store closes the Dekker store-load race against
            // concurrent `scan_and_clear_dirty_cards` on x86-64, AArch64, and RISC-V.
            builder.ins().fence();
            builder
                .ins()
                .atomic_store(MemFlagsData::trusted(), dirty, card_addr);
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
        builder.ins().atomic_rmw(
            types::I64,
            MemFlagsData::trusted(),
            AtomicRmwOp::Or,
            word_addr,
            bit_mask,
        );
        builder.ins().jump(done_block, &[BlockArg::Value(cur)]);
    }
}
