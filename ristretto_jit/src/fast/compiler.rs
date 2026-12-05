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

use crate::Error::{
    InternalError, InvalidBlockAddress, UnsupportedInstruction, UnsupportedMethod,
    UnsupportedTargetISA,
};
use crate::Result;
use crate::control_flow_graph::{self, InstructionControlFlow, StackType};
use crate::fast::abi::{
    AllocIc, CallIc, FAST_INVOKE_INTERFACE, FAST_INVOKE_SPECIAL, FAST_INVOKE_STATIC,
    FAST_INVOKE_VIRTUAL, FastFunction, FastIcTable, FastJitContext, FastShadowFrame, FastValueKind,
    FieldIc, FlatHeapAbi, InlineFrameEntry, MAX_FAST_CALL_DEPTH, MAX_REG_ARGS, StaticIc,
    TypeCheckIc, symbols,
};
use crate::instruction::{
    CallTarget, FieldKind, aconst_null, aload_ref, aload_ref_0, aload_ref_1, aload_ref_2,
    aload_ref_3, aload_ref_w, astore_ref, astore_ref_0, astore_ref_1, astore_ref_2, astore_ref_3,
    astore_ref_w, bipush, breakpoint, call_signature, d2f, d2i, d2l, dadd, dcmpg, dcmpl, dconst_0,
    dconst_1, ddiv, dload, dload_0, dload_1, dload_2, dload_3, dload_w, dmul, dneg, dstore,
    dstore_0, dstore_1, dstore_2, dstore_3, dstore_w, dsub, dup, dup_x1, dup_x2, dup2, dup2_x1,
    dup2_x2, f2d, f2i, f2l, fadd, fcmpg, fcmpl, fconst_0, fconst_1, fconst_2, fdiv, fload, fload_0,
    fload_1, fload_2, fload_3, fload_w, fmul, fneg, fstore, fstore_0, fstore_1, fstore_2, fstore_3,
    fstore_w, fsub, goto, goto_w, i2b, i2c, i2d, i2f, i2l, i2s, iadd, iand, iconst_0, iconst_1,
    iconst_2, iconst_3, iconst_4, iconst_5, iconst_m1, if_acmpeq, if_acmpne, if_icmpeq, if_icmpge,
    if_icmpgt, if_icmple, if_icmplt, if_icmpne, ifeq, ifge, ifgt, ifle, iflt, ifne, ifnonnull,
    ifnull, iinc, iinc_w, iload, iload_0, iload_1, iload_2, iload_3, iload_w, impdep1, impdep2,
    imul, ineg, ior, ishl, ishr, istore, istore_0, istore_1, istore_2, istore_3, istore_w, isub,
    iushr, ixor, l2d, l2f, l2i, ladd, land, lcmp, lconst_0, lconst_1, lload, lload_0, lload_1,
    lload_2, lload_3, lload_w, lmul, lneg, lookupswitch, lor, lshl, lshr, lstore, lstore_0,
    lstore_1, lstore_2, lstore_3, lstore_w, lsub, lushr, lxor, nop, pop, pop2,
    resolve_field_descriptor, sipush, swap, tableswitch, wide,
};
use crate::local_type::LocalType;
use crate::local_variables::LocalVariables;
use crate::operand_stack::OperandStack;
use crate::reference_liveness::ReferenceLiveness;
use ahash::{AHashMap, AHashSet};
use cranelift::codegen::ir::{
    AtomicRmwOp, BlockArg, FuncRef, MemFlagsData, SigRef, StackSlot, StackSlotData, StackSlotKind,
    UserFuncName,
};
use cranelift::codegen::isa::{OwnedTargetIsa, TargetIsa};
use cranelift::codegen::settings::Flags;
use cranelift::jit::{JITBuilder, JITModule};
use cranelift::module::{Linkage, Module, default_libcall_names};
use cranelift::prelude::*;
use ristretto_classfile::attributes::{ArrayType, Attribute, ExceptionTableEntry, Instruction};
use ristretto_classfile::{
    BaseType, ClassFile, Constant, ConstantPool, FieldType, Method, MethodAccessFlags,
};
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

/// Production flat-heap Cranelift compiler producing direct-pointer [`FastFunction`]s.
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

fn precount_method(
    state: &mut PrecountState,
    isa: &dyn TargetIsa,
    inliner: &dyn InlineProvider,
    active_methods: &mut AHashSet<(usize, usize)>,
    scope_id: usize,
    parent_inline_frame_id: u32,
    depth: usize,
    remaining_shadow_budget: usize,
    class_file: &ClassFile<'_>,
    method: &Method,
    declaring_class_ptr: usize,
) -> Result<usize> {
    let Some((max_stack, max_locals, instructions)) = method.attributes.iter().find_map(|attr| {
        if let Attribute::Code {
            max_stack,
            max_locals,
            code,
            ..
        } = attr
        {
            Some((*max_stack, *max_locals, code))
        } else {
            None
        }
    }) else {
        return Err(InternalError("No Code attribute found".to_owned()));
    };

    let constant_pool = &class_file.constant_pool;
    let base_self_roots = usize::from(max_locals) + usize::from(max_stack);
    let mut self_max_call_args = 0usize;
    let mut max_child_shadow = 0usize;

    for (bci, ins) in Instruction::with_offsets(instructions) {
        match ins {
            Instruction::New(_) | Instruction::Anewarray(_) => state.alloc_count += 1,
            Instruction::Getfield(_) | Instruction::Putfield(_) => state.field_count += 1,
            Instruction::Getstatic(_) | Instruction::Putstatic(_) => state.static_count += 1,
            Instruction::Checkcast(_) | Instruction::Instanceof(_) => state.type_check_count += 1,
            Instruction::Multianewarray(_, dims) => {
                let d = usize::from(*dims);
                self_max_call_args = self_max_call_args.max(d);
                state.max_call_args = state.max_call_args.max(d);
            }
            _ => {
                if let Some(target) = CallTarget::from_instruction(ins)
                    && classify_intrinsic(
                        constant_pool,
                        target,
                        inliner.is_object_init_noop(declaring_class_ptr),
                    )
                    .is_none()
                {
                    let (cp_idx, has_recv, kind_code) = call_target_info(target);
                    let is_vector_inline = crate::fast::simd::supports_simd_128(isa)
                        && crate::fast::simd::classify_vector_inline_op(
                            constant_pool,
                            target,
                            isa.has_native_fma(),
                        )
                        .is_some();
                    let inlined_shadow = if !is_vector_inline
                        && depth < MAX_INLINE_DEPTH
                        && let Some(child_budget) = remaining_shadow_budget
                            .checked_sub(base_self_roots + self_max_call_args)
                        && child_budget > 0
                    {
                        let mut attempt_res: Result<Option<usize>> = Ok(None);
                        let mut attempt = |callee_cf: &ClassFile<'_>,
                                           callee_method: &Method,
                                           callee_class_ptr: usize,
                                           callee_method_ptr: usize,
                                           owner: Option<Arc<dyn Any + Send + Sync>>| {
                            let callee_key = method_inline_key(callee_class_ptr, callee_method);
                            if active_methods.contains(&callee_key)
                                || !FastCompiler::can_compile(callee_cf, callee_method)
                            {
                                return;
                            }
                            let Some((callee_code, callee_exc_table)) =
                                callee_method.attributes.iter().find_map(|attr| {
                                    if let Attribute::Code {
                                        code,
                                        exception_table,
                                        ..
                                    } = attr
                                    {
                                        Some((code, exception_table))
                                    } else {
                                        None
                                    }
                                })
                            else {
                                return;
                            };
                            if !callee_exc_table.is_empty()
                                || callee_code.len() > MAX_INLINE_INSTRUCTIONS
                            {
                                return;
                            }
                            let has_return = callee_code.iter().any(|i| {
                                matches!(
                                    i,
                                    Instruction::Return
                                        | Instruction::Ireturn
                                        | Instruction::Lreturn
                                        | Instruction::Freturn
                                        | Instruction::Dreturn
                                        | Instruction::Areturn
                                )
                            });
                            if !has_return {
                                return;
                            }
                            let child_scope_id = state.next_scope_id;
                            state.next_scope_id += 1;
                            let saved_inline_frames = state.inline_frames.len();
                            let child_inline_frame_id = (saved_inline_frames + 1) as u32;
                            state.inline_frames.push(InlineFrameEntry {
                                parent: parent_inline_frame_id,
                                caller_bci: bci as u32,
                                class_ptr: callee_class_ptr,
                                method_ptr: callee_method_ptr,
                            });
                            active_methods.insert(callee_key);
                            let res = precount_method(
                                state,
                                isa,
                                inliner,
                                active_methods,
                                child_scope_id,
                                child_inline_frame_id,
                                depth + 1,
                                child_budget,
                                callee_cf,
                                callee_method,
                                callee_class_ptr,
                            );
                            active_methods.remove(&callee_key);
                            match res {
                                Ok(child_shadow) if child_shadow <= child_budget => {
                                    state.inline_plan.insert(
                                        (scope_id, bci),
                                        (child_scope_id, child_inline_frame_id),
                                    );
                                    if let Some(o) = owner {
                                        state.retained_owners.push(o);
                                    }
                                    attempt_res = Ok(Some(child_shadow));
                                }
                                Ok(_) => {
                                    state.inline_frames.truncate(saved_inline_frames);
                                }
                                Err(err) => {
                                    state.inline_frames.truncate(saved_inline_frames);
                                    attempt_res = Err(err);
                                }
                            }
                        };
                        let _ = inliner.with_inline_callee(
                            declaring_class_ptr,
                            kind_code,
                            cp_idx,
                            &mut attempt,
                        );
                        attempt_res?
                    } else {
                        None
                    };

                    if let Some(child_shadow) = inlined_shadow {
                        max_child_shadow = max_child_shadow.max(child_shadow);
                    }
                    // Retired compiled frames can still reach an inline site after class
                    // redefinition. Reserve the same slow-call arguments and IC as a regular call.
                    state.call_count += 1;
                    let (ps, _) = call_signature(constant_pool, target)?;
                    let nargs = ps.len() + usize::from(has_recv);
                    self_max_call_args = self_max_call_args.max(nargs);
                    state.max_call_args = state.max_call_args.max(nargs);
                }
            }
        }
    }

    Ok(base_self_roots + self_max_call_args + max_child_shadow)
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
            // Atomic store orders the prior reference write before card publication on weak
            // architectures (AArch64 `stlrb`) and against concurrent card clearing.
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

impl FastCompiler {
    /// Creates a new native [`FastCompiler`] for the host ISA.
    ///
    /// Enables inline stack probing (`enable_probestack = true`, `probestack_strategy = inline`)
    /// so frames with large stack slots (e.g. shadow root buffers) probe Windows guard pages
    /// safely without requiring an external `__chkstk` runtime symbol.
    ///
    /// # Errors
    /// Returns an error if the host ISA is unsupported or Cranelift flag setup fails.
    pub fn new() -> Result<Self> {
        let isa_builder = cranelift::native::builder().map_err(UnsupportedTargetISA)?;
        let mut flag_builder = settings::builder();
        let settings = [
            ("opt_level", "speed"),
            ("enable_verifier", ENABLE_VERIFIER),
            ("enable_probestack", "true"),
            ("probestack_strategy", "inline"),
        ];
        for (name, value) in &settings {
            if flag_builder.set(name, value).is_err() {
                return Err(InternalError(
                    ["unable to set jit compiler flag '", name, "'='", value, "'"].concat(),
                ));
            }
        }
        let flags = Flags::new(flag_builder);
        let target_isa = isa_builder.finish(flags)?;
        if !matches!(target_isa.name(), "x64" | "aarch64" | "riscv64") {
            return Err(UnsupportedTargetISA(
                "fast JIT compilation is only supported on x64, aarch64, and riscv64",
            ));
        }
        Ok(Self { target_isa })
    }

    /// Returns the first reason `method` is ineligible for fast JIT compilation, or `None` if it
    /// is eligible.
    #[must_use]
    pub fn rejection_in(
        class_file: &ClassFile<'_>,
        method: &Method,
    ) -> Option<crate::CompilationRejection> {
        crate::rejection_in(class_file, method)
    }

    /// Returns `true` if `method` is eligible for production flat-heap native compilation.
    #[must_use]
    pub fn can_compile(class_file: &ClassFile<'_>, method: &Method) -> bool {
        Self::rejection_in(class_file, method).is_none()
    }

    /// Returns `true` if `method` contains at least one backward branch (loop).
    #[must_use]
    pub fn has_loop(method: &Method) -> bool {
        method.attributes.iter().any(|attr| {
            if let Attribute::Code { code, .. } = attr {
                code.iter()
                    .any(|ins| ins.branch_offsets().any(|offset| offset <= 0))
            } else {
                false
            }
        })
    }

    /// Compiles `method` into a flat-heap [`FastFunction`] with inline TLAB/barrier/IC fast paths.
    ///
    /// # Errors
    /// Returns an error if the bytecode is unsupported or Cranelift compilation fails.
    pub fn compile(
        &self,
        class_file: &ClassFile<'_>,
        method: &Method,
        declaring_class_ptr: usize,
        method_ptr: usize,
        heap: FlatHeapAbi,
        helper_symbols: &[(&str, *const u8)],
    ) -> Result<FastFunction> {
        self.compile_with_inliner(
            class_file,
            method,
            declaring_class_ptr,
            method_ptr,
            heap,
            helper_symbols,
            &NoInline,
        )
    }

    /// Compiles `method` into a flat-heap [`FastFunction`], recursively inlining eligible hot
    /// callees supplied by `inliner` up to `MAX_INLINE_DEPTH`.
    ///
    /// # Errors
    /// Returns an error if the bytecode is unsupported or Cranelift compilation fails.
    pub fn compile_with_inliner(
        &self,
        class_file: &ClassFile<'_>,
        method: &Method,
        declaring_class_ptr: usize,
        method_ptr: usize,
        heap: FlatHeapAbi,
        helper_symbols: &[(&str, *const u8)],
        inliner: &dyn InlineProvider,
    ) -> Result<FastFunction> {
        if !Self::can_compile(class_file, method) {
            return Err(UnsupportedMethod(
                "method not eligible for fast JIT".to_owned(),
            ));
        }

        let Some((max_stack, instructions, exception_table)) =
            method.attributes.iter().find_map(|attr| {
                if let Attribute::Code {
                    max_stack,
                    code,
                    exception_table,
                    ..
                } = attr
                {
                    Some((*max_stack, code, exception_table))
                } else {
                    None
                }
            })
        else {
            return Err(InternalError("No Code attribute found".to_owned()));
        };

        let constant_pool = &class_file.constant_pool;
        let descriptor = constant_pool.try_get_utf8(method.descriptor_index)?;
        let (param_types, ret_type) = FieldType::parse_method_descriptor(descriptor)?;
        let is_static = method.access_flags.contains(MethodAccessFlags::STATIC);

        let mut arg_kinds = Vec::with_capacity(param_types.len() + usize::from(!is_static));
        if !is_static {
            arg_kinds.push(FastValueKind::Object);
        }
        for ft in &param_types {
            arg_kinds.push(field_type_to_value_kind(ft));
        }
        let return_kind = ret_type
            .as_ref()
            .map_or(FastValueKind::Void, field_type_to_value_kind);
        let return_base_type = match ret_type {
            Some(FieldType::Base(bt)) => Some(bt),
            _ => None,
        };

        // Pass 1: recursively plan eligible inline sites and pre-count pinned IC slots + shadow budget.
        let mut precount = PrecountState::new();
        let mut active_methods = AHashSet::default();
        active_methods.insert(method_inline_key(declaring_class_ptr, method));
        let shadow_capacity = precount_method(
            &mut precount,
            self.target_isa.as_ref(),
            inliner,
            &mut active_methods,
            0,
            0,
            0,
            crate::FRAME_ROOT_CAPACITY,
            class_file,
            method,
            declaring_class_ptr,
        )?;
        if shadow_capacity > crate::FRAME_ROOT_CAPACITY {
            return Err(UnsupportedMethod(
                "fast JIT shadow frame exceeds capacity".to_owned(),
            ));
        }

        let ic_table = Arc::new(FastIcTable::new(
            precount.alloc_count,
            precount.field_count,
            precount.static_count,
            precount.type_check_count,
            precount.call_count,
            precount.inline_frames,
        ));
        for owner in precount.retained_owners {
            ic_table.retain_owner(owner);
        }
        let max_call_args = precount.max_call_args;
        let inline_plan = precount.inline_plan;

        let mut jit_builder =
            JITBuilder::with_isa(Arc::clone(&self.target_isa), default_libcall_names());
        jit_builder.symbol(symbols::FREM, jit_frem as *const u8);
        jit_builder.symbol(symbols::DREM, jit_drem as *const u8);
        for &(name, ptr) in helper_symbols {
            jit_builder.symbol(name, ptr);
        }
        let mut jit_module = JITModule::new(jit_builder);
        let ptr_type = jit_module.target_config().pointer_type();

        // Build function signature:
        // arity <= 4: (ctx: ptr, a0: i64, ..., a_{k-1}: i64) -> i64
        // arity >= 5: (ctx: ptr, args_ptr: ptr) -> i64
        let make_fast_sig = |module: &JITModule, arity: usize| -> Signature {
            let mut sig = module.make_signature();
            sig.params.push(AbiParam::new(ptr_type));
            if arity <= MAX_REG_ARGS {
                for _ in 0..arity {
                    sig.params.push(AbiParam::new(types::I64));
                }
            } else {
                sig.params.push(AbiParam::new(ptr_type));
            }
            sig.returns.push(AbiParam::new(types::I64));
            sig
        };

        let signature = make_fast_sig(&jit_module, arg_kinds.len());
        let class_name = class_file.class_name()?.to_str_lossy();
        let method_name = constant_pool
            .try_get_utf8(method.name_index)?
            .to_str_lossy();
        let func_name = format!(
            "fast_{}__{}",
            class_name.replace('/', "_"),
            method_name.trim_matches(|c| c == '<' || c == '>')
        );
        let func_id = jit_module.declare_function(&func_name, Linkage::Local, &signature)?;
        let mut module_ctx = jit_module.make_context();
        module_ctx.func.signature = signature;
        module_ctx.func.name = UserFuncName::user(0, func_id.as_u32());

        let mut fb_ctx = FunctionBuilderContext::new();
        let mut builder = FunctionBuilder::new(&mut module_ctx.func, &mut fb_ctx);

        let helpers = FastHelpers::declare(&mut jit_module, &mut builder)?;

        // Import direct-call indirect signatures for arities 0..=4 and wide (>=5).
        let direct_sigs = [
            builder.import_signature(make_fast_sig(&jit_module, 0)),
            builder.import_signature(make_fast_sig(&jit_module, 1)),
            builder.import_signature(make_fast_sig(&jit_module, 2)),
            builder.import_signature(make_fast_sig(&jit_module, 3)),
            builder.import_signature(make_fast_sig(&jit_module, 4)),
            builder.import_signature(make_fast_sig(&jit_module, MAX_REG_ARGS + 1)),
        ];

        let (entry_block, blocks, reference_parameters) = control_flow_graph::get_blocks(
            &mut builder,
            constant_pool,
            instructions,
            exception_table,
        )?;
        let ref_param_set: AHashSet<Value> = reference_parameters.iter().copied().collect();
        // Snapshot the exact Java operand-stack parameter signature of every bytecode block
        // BEFORE Cranelift's SSA builder lazily appends local-variable phi parameters via `use_var`.
        let block_stack_params: AHashMap<usize, Vec<(Type, bool)>> = blocks
            .iter()
            .map(|(&pc, &blk)| {
                let params = builder
                    .block_params(blk)
                    .iter()
                    .map(|&v| (builder.func.dfg.value_type(v), ref_param_set.contains(&v)))
                    .collect();
                (pc, params)
            })
            .collect();

        builder.switch_to_block(entry_block);
        builder.append_block_params_for_function_params(entry_block);
        let entry_params: Vec<Value> = builder.block_params(entry_block).to_vec();
        let ctx_ptr = *entry_params
            .first()
            .ok_or_else(|| InternalError("missing FastJitContext parameter".to_owned()))?;

        // Declare and initialize Java local variables from incoming fast ABI parameters.
        let mut locals = LocalVariables::new();
        let mut local_idx = 0usize;
        let param_stack_types: Vec<StackType> = std::iter::once(StackType::Reference)
            .take(usize::from(!is_static))
            .chain(param_types.iter().map(field_type_to_stack_type))
            .collect();
        let mut raw_entry_args = Vec::with_capacity(param_stack_types.len());
        for (arg_i, &kind) in param_stack_types.iter().enumerate() {
            let raw_u64 = if arg_kinds.len() <= MAX_REG_ARGS {
                *entry_params
                    .get(arg_i + 1)
                    .ok_or_else(|| InternalError("missing register argument".to_owned()))?
            } else {
                let args_ptr = *entry_params
                    .get(1)
                    .ok_or_else(|| InternalError("missing args_ptr".to_owned()))?;
                builder.ins().load(
                    types::I64,
                    MemFlagsData::trusted(),
                    args_ptr,
                    (arg_i * 8) as i32,
                )
            };
            raw_entry_args.push(raw_u64);
            let var = locals.declare(&mut builder, local_idx, kind);
            let typed = decode_raw_to_stack_type(&mut builder, kind, raw_u64);
            builder.def_var(var, typed);
            local_idx += if kind.is_category_two() { 2 } else { 1 };
        }
        for ins in instructions {
            if let Some((index, ft)) = ins.local_type()? {
                locals.declare(&mut builder, index, field_type_to_stack_type(&ft));
            }
        }

        // Compute backward reference liveness and allocate ShadowFrame on native stack.
        // `frame_slot` is always linked so direct JIT calls and inlined callees carry exact
        // class/method/bci metadata; `roots_slot` is only allocated when `shadow_capacity > 0`.
        let ref_local_indices = locals.reference_indices();
        let liveness = ReferenceLiveness::new(instructions, exception_table, ref_local_indices)?;
        let frame_slot = builder.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            FastShadowFrame::SIZE,
            3,
        ));
        let roots_slot = (shadow_capacity > 0).then(|| {
            builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                (shadow_capacity * 8) as u32,
                3,
            ))
        });
        let shadow = ShadowState {
            liveness,
            frame_slot,
            roots_slot,
            capacity: shadow_capacity,
            inherited_roots: Vec::new(),
            inline_frame_id: 0,
        };

        let call_args_slot = (max_call_args > 0).then(|| {
            builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                (max_call_args * 8) as u32,
                3,
            ))
        });

        // Load loop-invariant context fields once in prologue!
        let class_ptr = builder.ins().iconst(ptr_type, declaring_class_ptr as i64);
        let method_ptr_val = builder.ins().iconst(ptr_type, method_ptr as i64);
        let ic_table_ptr = builder
            .ins()
            .iconst(ptr_type, Arc::as_ptr(&ic_table) as usize as i64);
        let safepoint_flag_ptr = builder.ins().load(
            ptr_type,
            MemFlagsData::trusted(),
            ctx_ptr,
            FastJitContext::SAFEPOINT_FLAG_OFFSET,
        );
        let satb_active_ptr = builder.ins().load(
            ptr_type,
            MemFlagsData::trusted(),
            ctx_ptr,
            FastJitContext::SATB_ACTIVE_OFFSET,
        );
        let card_table_bias = builder.ins().load(
            ptr_type,
            MemFlagsData::trusted(),
            ctx_ptr,
            FastJitContext::CARD_TABLE_BIAS_OFFSET,
        );
        let arena_base = builder.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            ctx_ptr,
            FastJitContext::ARENA_BASE_OFFSET,
        );
        let arena_len = builder.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            ctx_ptr,
            FastJitContext::ARENA_LEN_OFFSET,
        );

        // Shared epilogue block: pops ShadowFrame, decrements call_depth, returns u64.
        let epilogue_block = builder.create_block();
        builder.append_block_param(epilogue_block, types::I64);

        // Call depth guard (prevents native stack overflow on unbounded Java recursion).
        let depth = builder.ins().load(
            types::I32,
            MemFlagsData::trusted(),
            ctx_ptr,
            FastJitContext::CALL_DEPTH_OFFSET,
        );
        let overflowed = builder.ins().icmp_imm_s(
            IntCC::UnsignedGreaterThanOrEqual,
            depth,
            i64::from(MAX_FAST_CALL_DEPTH),
        );
        let overflow_block = builder.create_block();
        let prologue_ok = builder.create_block();
        builder.set_cold_block(overflow_block);
        builder
            .ins()
            .brif(overflowed, overflow_block, &[], prologue_ok, &[]);

        builder.switch_to_block(overflow_block);
        let bci_zero = builder.ins().iconst(types::I32, 0);
        builder
            .ins()
            .call(helpers.throw_stack_overflow, &[ctx_ptr, bci_zero]);
        let ret_zero = builder.ins().iconst(types::I64, 0);
        builder.ins().return_(&[ret_zero]);

        builder.switch_to_block(prologue_ok);
        let depth_inc = builder.ins().iadd_imm_s(depth, 1);
        builder.ins().store(
            MemFlagsData::trusted(),
            depth_inc,
            ctx_ptr,
            FastJitContext::CALL_DEPTH_OFFSET,
        );

        // Link ShadowFrame onto thread's chain (always linked for exact call-frame metadata).
        let prev_shadow = {
            let sf = shadow.frame_slot;
            let prev = builder.ins().load(
                ptr_type,
                MemFlagsData::trusted(),
                ctx_ptr,
                FastJitContext::SHADOW_FRAME_TOP_OFFSET,
            );
            let zero_cnt = builder.ins().iconst(types::I64, 0);
            let zero_u32 = builder.ins().iconst(types::I32, 0);
            let slots_addr = if let Some(rs) = shadow.roots_slot {
                builder.ins().stack_addr(ptr_type, rs, 0)
            } else {
                builder.ins().iconst(ptr_type, 0)
            };
            let sf_addr = builder.ins().stack_addr(ptr_type, sf, 0);
            builder
                .ins()
                .stack_store(ptr_type, prev, sf, FastShadowFrame::PREV_OFFSET);
            builder
                .ins()
                .stack_store(types::I64, zero_cnt, sf, FastShadowFrame::COUNT_OFFSET);
            builder
                .ins()
                .stack_store(ptr_type, slots_addr, sf, FastShadowFrame::SLOTS_OFFSET);
            builder
                .ins()
                .stack_store(ptr_type, class_ptr, sf, FastShadowFrame::CLASS_PTR_OFFSET);
            builder.ins().stack_store(
                ptr_type,
                method_ptr_val,
                sf,
                FastShadowFrame::METHOD_PTR_OFFSET,
            );
            builder.ins().stack_store(
                ptr_type,
                ic_table_ptr,
                sf,
                FastShadowFrame::IC_TABLE_PTR_OFFSET,
            );
            builder
                .ins()
                .stack_store(ptr_type, zero_u32, sf, FastShadowFrame::CURRENT_BCI_OFFSET);
            builder.ins().stack_store(
                ptr_type,
                zero_u32,
                sf,
                FastShadowFrame::INLINE_FRAME_ID_OFFSET,
            );
            builder.ins().store(
                MemFlagsData::trusted(),
                sf_addr,
                ctx_ptr,
                FastJitContext::SHADOW_FRAME_TOP_OFFSET,
            );
            prev
        };

        let block_zero = *blocks.get(&0).ok_or(InvalidBlockAddress(0))?;
        let emitted_simd_preamble = class_name == "jdk/internal/vm/vector/VectorSupport"
            && crate::fast::simd::supports_simd_128(self.target_isa.as_ref())
            && crate::fast::simd::emit_vector_support_preamble(
                &mut builder,
                self.target_isa.as_ref(),
                &heap,
                ctx_ptr,
                method_name.as_ref(),
                descriptor.to_str_lossy().as_ref(),
                &raw_entry_args,
                block_zero,
                epilogue_block,
            );
        if !emitted_simd_preamble {
            builder.ins().jump(block_zero, &[]);
        }
        builder.switch_to_block(block_zero);

        let mut stack = OperandStack::with_capacity(max_stack);
        stack.mark_references(reference_parameters);

        let mut pending_dispatches: Vec<PendingExceptionDispatch> = Vec::new();
        let mut cursors = IcCursors::default();

        let method_kind_flags: i32 = match method_name.as_ref() {
            "<init>" => 1 << 30,
            "<clinit>" => 1 << 29,
            _ => 0,
        };
        {
            let mut emit = EmitCtx {
                isa: self.target_isa.as_ref(),
                heap,
                constant_pool,
                exception_table,
                helpers: &helpers,
                shadow: &shadow,
                ctx_ptr,
                class_ptr,
                declaring_class_ptr,
                ic_table_ptr,
                safepoint_flag_ptr,
                satb_active_ptr,
                card_table_bias,
                arena_base,
                arena_len,
                epilogue_block,
                return_block: epilogue_block,
                return_emitted: false,
                call_args_slot,
                direct_sigs,
                pending_dispatches: &mut pending_dispatches,
                throw_policy: ThrowPolicy::Local,
                ic_table: &ic_table,
                method_kind_flags,
                return_base_type,
                scope_id: 0,
                cursors: &mut cursors,
                inliner,
                inline_plan: &inline_plan,
            };
            emit_bytecode_loop(
                &mut emit,
                &mut builder,
                &blocks,
                &block_stack_params,
                &locals,
                &mut stack,
                instructions,
            )?;
        }

        // Emit all exception dispatch blocks for covered throwing instructions.
        for disp in pending_dispatches {
            builder.switch_to_block(disp.dispatch_block);
            builder.set_cold_block(disp.dispatch_block);
            // Host errors (`Error::Exit`, runtime shutdown, etc.) store `HOST_ERROR_SENTINEL`
            // rather than a Java Throwable pointer and must unwind past all Java handlers,
            // including `finally` (`catch_type == 0`).
            let pending = builder.ins().load(
                types::I64,
                MemFlagsData::trusted(),
                ctx_ptr,
                FastJitContext::PENDING_EXCEPTION_OFFSET,
            );
            let is_host_error = builder.ins().icmp_imm_u(
                IntCC::Equal,
                pending,
                i64::try_from(FastJitContext::HOST_ERROR_SENTINEL).unwrap_or(1),
            );
            let host_unwind_block = builder.create_block();
            let java_dispatch_block = builder.create_block();
            builder.ins().brif(
                is_host_error,
                host_unwind_block,
                &[],
                java_dispatch_block,
                &[],
            );

            builder.switch_to_block(host_unwind_block);
            let zero = builder.ins().iconst(types::I64, 0);
            builder.ins().jump(epilogue_block, &[BlockArg::Value(zero)]);

            builder.switch_to_block(java_dispatch_block);
            let pc_u16 = u16::try_from(disp.bci).unwrap_or(u16::MAX);
            let mut matched_catch_all = false;
            for entry in exception_table {
                if !entry.range_pc.contains(&pc_u16) {
                    continue;
                }
                let handler_pc = usize::from(entry.handler_pc);
                let handler_block = *blocks
                    .get(&handler_pc)
                    .ok_or(InvalidBlockAddress(handler_pc))?;
                if entry.catch_type == 0 {
                    shadow.spill(&mut builder, &locals, &[], &[], disp.bci)?;
                    let call = builder.ins().call(helpers.take_exception, &[ctx_ptr]);
                    let exc = builder.inst_results(call)[0];
                    builder.ins().jump(handler_block, &[BlockArg::Value(exc)]);
                    matched_catch_all = true;
                    break;
                }
                shadow.spill(&mut builder, &locals, &[], &[], disp.bci)?;
                let catch_idx = builder
                    .ins()
                    .iconst(types::I32, i64::from(entry.catch_type));
                let call = builder
                    .ins()
                    .call(helpers.exception_matches, &[ctx_ptr, class_ptr, catch_idx]);
                let is_match = builder.inst_results(call)[0];
                let take_block = builder.create_block();
                let next_entry = builder.create_block();
                builder
                    .ins()
                    .brif(is_match, take_block, &[], next_entry, &[]);

                builder.switch_to_block(take_block);
                let take_call = builder.ins().call(helpers.take_exception, &[ctx_ptr]);
                let exc = builder.inst_results(take_call)[0];
                builder.ins().jump(handler_block, &[BlockArg::Value(exc)]);

                builder.switch_to_block(next_entry);
            }
            if !matched_catch_all {
                let zero = builder.ins().iconst(types::I64, 0);
                builder.ins().jump(epilogue_block, &[BlockArg::Value(zero)]);
            }
        }

        // Emit shared epilogue block.
        builder.switch_to_block(epilogue_block);
        let ret_val = builder.block_params(epilogue_block)[0];
        builder.ins().store(
            MemFlagsData::trusted(),
            prev_shadow,
            ctx_ptr,
            FastJitContext::SHADOW_FRAME_TOP_OFFSET,
        );
        let cur_depth = builder.ins().load(
            types::I32,
            MemFlagsData::trusted(),
            ctx_ptr,
            FastJitContext::CALL_DEPTH_OFFSET,
        );
        let dec_depth = builder.ins().iadd_imm_s(cur_depth, -1);
        builder.ins().store(
            MemFlagsData::trusted(),
            dec_depth,
            ctx_ptr,
            FastJitContext::CALL_DEPTH_OFFSET,
        );
        builder.ins().return_(&[ret_val]);

        builder.seal_all_blocks();
        builder.finalize(jit_module.target_config());

        if let Err(errors) = codegen::verify_function(&module_ctx.func, &*self.target_isa) {
            return Err(InternalError(format!(
                "fast JIT IR verification failed for {method_name}{descriptor}: {errors}"
            )));
        }

        jit_module.define_function(func_id, &mut module_ctx)?;
        let code_bytes = module_ctx
            .compiled_code()
            .map_or(0, |code| code.code_buffer().len());
        jit_module.clear_context(&mut module_ctx);
        jit_module.finalize_definitions()?;
        let code = jit_module.get_finalized_function(func_id);

        Ok(FastFunction::new(
            code,
            code_bytes,
            arg_kinds,
            return_kind,
            ic_table,
            jit_module,
        ))
    }
}

fn emit_bytecode_loop(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    blocks: &AHashMap<usize, Block>,
    block_stack_params: &AHashMap<usize, Vec<(Type, bool)>>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    instructions: &[Instruction],
) -> Result<()> {
    let mut pending_safepoints: Vec<PendingSafepoint> = Vec::new();
    let mut working_blocks = blocks.clone();
    let mut block_is_terminated = false;

    for (bci, instruction) in Instruction::with_offsets(instructions) {
        if let Some(&block) = blocks.get(&bci) {
            if bci != 0 {
                if !block_is_terminated {
                    let args = stack.as_block_arguments();
                    builder.ins().jump(block, &args);
                }
                builder.switch_to_block(block);
                stack.reset(builder)?;
            }
            block_is_terminated = false;
        } else if block_is_terminated {
            continue;
        }

        // Redirect any backward branches (loops!) through a 1-instruction safepoint poll trampoline.
        let mut redirected: Vec<(usize, Block)> = Vec::new();
        for offset in instruction.branch_offsets() {
            if offset <= 0 {
                let target_pc = usize::try_from(i64::try_from(bci)? + i64::from(offset))?;
                if redirected.iter().any(|(pc, _)| *pc == target_pc) {
                    continue;
                }
                let real_block = *blocks
                    .get(&target_pc)
                    .ok_or(InvalidBlockAddress(target_pc))?;
                let trampoline = builder.create_block();
                let stack_sig = block_stack_params
                    .get(&target_pc)
                    .ok_or(InvalidBlockAddress(target_pc))?;
                let mut ref_param_indices = Vec::new();
                for (idx, &(ty, is_ref)) in stack_sig.iter().enumerate() {
                    builder.append_block_param(trampoline, ty);
                    if is_ref {
                        ref_param_indices.push(idx);
                    }
                }
                working_blocks.insert(target_pc, trampoline);
                redirected.push((target_pc, real_block));
                pending_safepoints.push(PendingSafepoint {
                    trampoline,
                    target_pc,
                    real_block,
                    stack_param_count: stack_sig.len(),
                    ref_param_indices,
                });
            }
        }

        emit_instruction(
            emit,
            builder,
            &working_blocks,
            locals,
            stack,
            bci,
            instruction,
        )?;

        for (target_pc, real_block) in redirected {
            working_blocks.insert(target_pc, real_block);
        }

        if instruction.changes_control_flow() {
            block_is_terminated = true;
        }
    }

    // Emit all backedge safepoint poll trampolines (hot path: 1 load + predicted-not-taken branch).
    for sp in pending_safepoints {
        builder.switch_to_block(sp.trampoline);
        let params: Vec<Value> = builder
            .block_params(sp.trampoline)
            .iter()
            .take(sp.stack_param_count)
            .copied()
            .collect();
        let block_args: Vec<BlockArg> = params.iter().copied().map(BlockArg::Value).collect();
        let flag =
            builder
                .ins()
                .atomic_load(types::I8, MemFlagsData::trusted(), emit.safepoint_flag_ptr);
        let cold_poll = builder.create_block();
        builder.set_cold_block(cold_poll);
        builder
            .ins()
            .brif(flag, cold_poll, &[], sp.real_block, &block_args);

        builder.switch_to_block(cold_poll);
        let ref_params: Vec<Value> = sp
            .ref_param_indices
            .iter()
            .filter_map(|&idx| params.get(idx).copied())
            .collect();
        emit.shadow
            .spill(builder, locals, &ref_params, &[], sp.target_pc)?;
        builder
            .ins()
            .call(emit.helpers.safepoint_poll, &[emit.ctx_ptr]);
        builder.ins().jump(sp.real_block, &block_args);
    }

    Ok(())
}

fn field_type_to_value_kind(ft: &FieldType) -> FastValueKind {
    match ft {
        FieldType::Base(
            BaseType::Boolean | BaseType::Byte | BaseType::Char | BaseType::Short | BaseType::Int,
        ) => FastValueKind::Int,
        FieldType::Base(BaseType::Long) => FastValueKind::Long,
        FieldType::Base(BaseType::Float) => FastValueKind::Float,
        FieldType::Base(BaseType::Double) => FastValueKind::Double,
        FieldType::Object(_) | FieldType::Array(_) => FastValueKind::Object,
    }
}

fn field_type_to_stack_type(ft: &FieldType) -> StackType {
    match ft {
        FieldType::Base(
            BaseType::Boolean | BaseType::Byte | BaseType::Char | BaseType::Short | BaseType::Int,
        ) => StackType::Primitive(types::I32),
        FieldType::Base(BaseType::Long) => StackType::Primitive(types::I64),
        FieldType::Base(BaseType::Float) => StackType::Primitive(types::F32),
        FieldType::Base(BaseType::Double) => StackType::Primitive(types::F64),
        FieldType::Object(_) | FieldType::Array(_) => StackType::Reference,
    }
}

fn decode_raw_to_stack_type(
    builder: &mut FunctionBuilder<'_>,
    kind: StackType,
    raw: Value,
) -> Value {
    match kind {
        StackType::Primitive(types::I32) => builder.ins().ireduce(types::I32, raw),
        StackType::Primitive(types::F32) => {
            let bits = builder.ins().ireduce(types::I32, raw);
            builder.ins().bitcast(types::F32, MemFlagsData::new(), bits)
        }
        StackType::Primitive(types::F64) => {
            builder.ins().bitcast(types::F64, MemFlagsData::new(), raw)
        }
        _ => raw,
    }
}

fn encode_stack_value_to_u64(
    builder: &mut FunctionBuilder<'_>,
    kind: FastValueKind,
    val: Value,
) -> Value {
    match kind {
        FastValueKind::Int => builder.ins().sextend(types::I64, val),
        FastValueKind::Float => {
            let bits = builder.ins().bitcast(types::I32, MemFlagsData::new(), val);
            builder.ins().uextend(types::I64, bits)
        }
        FastValueKind::Double => builder.ins().bitcast(types::I64, MemFlagsData::new(), val),
        FastValueKind::Long | FastValueKind::Object => val,
        FastValueKind::Void => builder.ins().iconst(types::I64, 0),
    }
}

fn stack_live_refs(stack: &OperandStack) -> Vec<Value> {
    stack
        .as_slice()
        .iter()
        .copied()
        .filter(|v| stack.is_reference(*v))
        .collect()
}

fn emit_instruction(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    blocks: &AHashMap<usize, Block>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    instruction: &Instruction,
) -> Result<()> {
    match instruction {
        Instruction::Nop => nop(),
        Instruction::Aconst_null => aconst_null(builder, stack)?,
        Instruction::Iconst_m1 => iconst_m1(builder, stack)?,
        Instruction::Iconst_0 => iconst_0(builder, stack)?,
        Instruction::Iconst_1 => iconst_1(builder, stack)?,
        Instruction::Iconst_2 => iconst_2(builder, stack)?,
        Instruction::Iconst_3 => iconst_3(builder, stack)?,
        Instruction::Iconst_4 => iconst_4(builder, stack)?,
        Instruction::Iconst_5 => iconst_5(builder, stack)?,
        Instruction::Lconst_0 => lconst_0(builder, stack)?,
        Instruction::Lconst_1 => lconst_1(builder, stack)?,
        Instruction::Fconst_0 => fconst_0(builder, stack)?,
        Instruction::Fconst_1 => fconst_1(builder, stack)?,
        Instruction::Fconst_2 => fconst_2(builder, stack)?,
        Instruction::Dconst_0 => dconst_0(builder, stack)?,
        Instruction::Dconst_1 => dconst_1(builder, stack)?,
        Instruction::Bipush(v) => bipush(builder, stack, *v)?,
        Instruction::Sipush(v) => sipush(builder, stack, *v)?,
        Instruction::Ldc(idx) => emit_ldc(emit, builder, locals, stack, bci, u16::from(*idx))?,
        Instruction::Ldc_w(idx) | Instruction::Ldc2_w(idx) => {
            emit_ldc(emit, builder, locals, stack, bci, *idx)?;
        }
        Instruction::Iload(i) => iload(builder, locals, stack, *i)?,
        Instruction::Lload(i) => lload(builder, locals, stack, *i)?,
        Instruction::Fload(i) => fload(builder, locals, stack, *i)?,
        Instruction::Dload(i) => dload(builder, locals, stack, *i)?,
        Instruction::Aload(i) => aload_ref(builder, locals, stack, *i)?,
        Instruction::Iload_0 => iload_0(builder, locals, stack)?,
        Instruction::Iload_1 => iload_1(builder, locals, stack)?,
        Instruction::Iload_2 => iload_2(builder, locals, stack)?,
        Instruction::Iload_3 => iload_3(builder, locals, stack)?,
        Instruction::Lload_0 => lload_0(builder, locals, stack)?,
        Instruction::Lload_1 => lload_1(builder, locals, stack)?,
        Instruction::Lload_2 => lload_2(builder, locals, stack)?,
        Instruction::Lload_3 => lload_3(builder, locals, stack)?,
        Instruction::Fload_0 => fload_0(builder, locals, stack)?,
        Instruction::Fload_1 => fload_1(builder, locals, stack)?,
        Instruction::Fload_2 => fload_2(builder, locals, stack)?,
        Instruction::Fload_3 => fload_3(builder, locals, stack)?,
        Instruction::Dload_0 => dload_0(builder, locals, stack)?,
        Instruction::Dload_1 => dload_1(builder, locals, stack)?,
        Instruction::Dload_2 => dload_2(builder, locals, stack)?,
        Instruction::Dload_3 => dload_3(builder, locals, stack)?,
        Instruction::Aload_0 => aload_ref_0(builder, locals, stack)?,
        Instruction::Aload_1 => aload_ref_1(builder, locals, stack)?,
        Instruction::Aload_2 => aload_ref_2(builder, locals, stack)?,
        Instruction::Aload_3 => aload_ref_3(builder, locals, stack)?,
        Instruction::Iload_w(i) => iload_w(builder, locals, stack, *i)?,
        Instruction::Lload_w(i) => lload_w(builder, locals, stack, *i)?,
        Instruction::Fload_w(i) => fload_w(builder, locals, stack, *i)?,
        Instruction::Dload_w(i) => dload_w(builder, locals, stack, *i)?,
        Instruction::Aload_w(i) => aload_ref_w(builder, locals, stack, *i)?,

        // Inline flat array loads
        Instruction::Iaload => {
            emit_array_load(emit, builder, locals, stack, bci, ArrayElemKind::Int)?;
        }
        Instruction::Laload => {
            emit_array_load(emit, builder, locals, stack, bci, ArrayElemKind::Long)?;
        }
        Instruction::Faload => {
            emit_array_load(emit, builder, locals, stack, bci, ArrayElemKind::Float)?;
        }
        Instruction::Daload => {
            emit_array_load(emit, builder, locals, stack, bci, ArrayElemKind::Double)?;
        }
        Instruction::Aaload => {
            emit_array_load(emit, builder, locals, stack, bci, ArrayElemKind::Object)?;
        }
        Instruction::Baload => {
            emit_array_load(emit, builder, locals, stack, bci, ArrayElemKind::Byte)?;
        }
        Instruction::Caload => {
            emit_array_load(emit, builder, locals, stack, bci, ArrayElemKind::Char)?;
        }
        Instruction::Saload => {
            emit_array_load(emit, builder, locals, stack, bci, ArrayElemKind::Short)?;
        }

        Instruction::Istore(i) => istore(builder, locals, stack, *i)?,
        Instruction::Lstore(i) => lstore(builder, locals, stack, *i)?,
        Instruction::Fstore(i) => fstore(builder, locals, stack, *i)?,
        Instruction::Dstore(i) => dstore(builder, locals, stack, *i)?,
        Instruction::Astore(i) => astore_ref(builder, locals, stack, *i)?,
        Instruction::Istore_0 => istore_0(builder, locals, stack)?,
        Instruction::Istore_1 => istore_1(builder, locals, stack)?,
        Instruction::Istore_2 => istore_2(builder, locals, stack)?,
        Instruction::Istore_3 => istore_3(builder, locals, stack)?,
        Instruction::Lstore_0 => lstore_0(builder, locals, stack)?,
        Instruction::Lstore_1 => lstore_1(builder, locals, stack)?,
        Instruction::Lstore_2 => lstore_2(builder, locals, stack)?,
        Instruction::Lstore_3 => lstore_3(builder, locals, stack)?,
        Instruction::Fstore_0 => fstore_0(builder, locals, stack)?,
        Instruction::Fstore_1 => fstore_1(builder, locals, stack)?,
        Instruction::Fstore_2 => fstore_2(builder, locals, stack)?,
        Instruction::Fstore_3 => fstore_3(builder, locals, stack)?,
        Instruction::Dstore_0 => dstore_0(builder, locals, stack)?,
        Instruction::Dstore_1 => dstore_1(builder, locals, stack)?,
        Instruction::Dstore_2 => dstore_2(builder, locals, stack)?,
        Instruction::Dstore_3 => dstore_3(builder, locals, stack)?,
        Instruction::Astore_0 => astore_ref_0(builder, locals, stack)?,
        Instruction::Astore_1 => astore_ref_1(builder, locals, stack)?,
        Instruction::Astore_2 => astore_ref_2(builder, locals, stack)?,
        Instruction::Astore_3 => astore_ref_3(builder, locals, stack)?,
        Instruction::Istore_w(i) => istore_w(builder, locals, stack, *i)?,
        Instruction::Lstore_w(i) => lstore_w(builder, locals, stack, *i)?,
        Instruction::Fstore_w(i) => fstore_w(builder, locals, stack, *i)?,
        Instruction::Dstore_w(i) => dstore_w(builder, locals, stack, *i)?,
        Instruction::Astore_w(i) => astore_ref_w(builder, locals, stack, *i)?,

        // Inline flat array stores
        Instruction::Iastore => {
            emit_prim_array_store(emit, builder, locals, stack, bci, ArrayElemKind::Int)?;
        }
        Instruction::Lastore => {
            emit_prim_array_store(emit, builder, locals, stack, bci, ArrayElemKind::Long)?;
        }
        Instruction::Fastore => {
            emit_prim_array_store(emit, builder, locals, stack, bci, ArrayElemKind::Float)?;
        }
        Instruction::Dastore => {
            emit_prim_array_store(emit, builder, locals, stack, bci, ArrayElemKind::Double)?;
        }
        Instruction::Bastore => {
            emit_prim_array_store(emit, builder, locals, stack, bci, ArrayElemKind::Byte)?;
        }
        Instruction::Castore => {
            emit_prim_array_store(emit, builder, locals, stack, bci, ArrayElemKind::Char)?;
        }
        Instruction::Sastore => {
            emit_prim_array_store(emit, builder, locals, stack, bci, ArrayElemKind::Short)?;
        }
        Instruction::Aastore => emit_aastore(emit, builder, locals, stack, bci)?,

        Instruction::Pop => pop(stack)?,
        Instruction::Pop2 => pop2(builder, stack)?,
        Instruction::Dup => dup(stack)?,
        Instruction::Dup_x1 => dup_x1(stack)?,
        Instruction::Dup_x2 => dup_x2(builder, stack)?,
        Instruction::Dup2 => dup2(builder, stack)?,
        Instruction::Dup2_x1 => dup2_x1(builder, stack)?,
        Instruction::Dup2_x2 => dup2_x2(builder, stack)?,
        Instruction::Swap => swap(stack)?,

        Instruction::Iadd => iadd(builder, stack)?,
        Instruction::Ladd => ladd(builder, stack)?,
        Instruction::Fadd => fadd(builder, stack)?,
        Instruction::Dadd => dadd(builder, stack)?,
        Instruction::Isub => isub(builder, stack)?,
        Instruction::Lsub => lsub(builder, stack)?,
        Instruction::Fsub => fsub(builder, stack)?,
        Instruction::Dsub => dsub(builder, stack)?,
        Instruction::Imul => imul(builder, stack)?,
        Instruction::Lmul => lmul(builder, stack)?,
        Instruction::Fmul => fmul(builder, stack)?,
        Instruction::Dmul => dmul(builder, stack)?,
        Instruction::Idiv => emit_int_div_rem(emit, builder, locals, stack, bci, false)?,
        Instruction::Irem => emit_int_div_rem(emit, builder, locals, stack, bci, true)?,
        Instruction::Ldiv => emit_long_div_rem(emit, builder, locals, stack, bci, false)?,
        Instruction::Lrem => emit_long_div_rem(emit, builder, locals, stack, bci, true)?,
        Instruction::Fdiv => fdiv(builder, stack)?,
        Instruction::Ddiv => ddiv(builder, stack)?,
        Instruction::Frem => {
            let rhs = stack.pop_float(builder)?;
            let lhs = stack.pop_float(builder)?;
            let call = builder.ins().call(emit.helpers.frem, &[lhs, rhs]);
            let res = builder.inst_results(call)[0];
            stack.push_float(builder, res)?;
        }
        Instruction::Drem => {
            let rhs = stack.pop_double(builder)?;
            let lhs = stack.pop_double(builder)?;
            let call = builder.ins().call(emit.helpers.drem, &[lhs, rhs]);
            let res = builder.inst_results(call)[0];
            stack.push_double(builder, res)?;
        }
        Instruction::Ineg => ineg(builder, stack)?,
        Instruction::Lneg => lneg(builder, stack)?,
        Instruction::Fneg => fneg(builder, stack)?,
        Instruction::Dneg => dneg(builder, stack)?,
        Instruction::Ishl => ishl(builder, stack)?,
        Instruction::Lshl => lshl(builder, stack)?,
        Instruction::Ishr => ishr(builder, stack)?,
        Instruction::Lshr => lshr(builder, stack)?,
        Instruction::Iushr => iushr(builder, stack)?,
        Instruction::Lushr => lushr(builder, stack)?,
        Instruction::Iand => iand(builder, stack)?,
        Instruction::Land => land(builder, stack)?,
        Instruction::Ior => ior(builder, stack)?,
        Instruction::Lor => lor(builder, stack)?,
        Instruction::Ixor => ixor(builder, stack)?,
        Instruction::Lxor => lxor(builder, stack)?,
        Instruction::Iinc(idx, c) => iinc(builder, locals, *idx, *c)?,
        Instruction::Iinc_w(idx, c) => iinc_w(builder, locals, *idx, *c)?,

        Instruction::I2l => i2l(builder, stack)?,
        Instruction::I2f => i2f(builder, stack)?,
        Instruction::I2d => i2d(builder, stack)?,
        Instruction::L2i => l2i(builder, stack)?,
        Instruction::L2f => l2f(builder, stack)?,
        Instruction::L2d => l2d(builder, stack)?,
        Instruction::F2i => f2i(builder, stack)?,
        Instruction::F2l => f2l(builder, stack)?,
        Instruction::F2d => f2d(builder, stack)?,
        Instruction::D2i => d2i(builder, stack)?,
        Instruction::D2l => d2l(builder, stack)?,
        Instruction::D2f => d2f(builder, stack)?,
        Instruction::I2b => i2b(builder, stack)?,
        Instruction::I2c => i2c(builder, stack)?,
        Instruction::I2s => i2s(builder, stack)?,

        Instruction::Lcmp => lcmp(builder, stack)?,
        Instruction::Fcmpl => fcmpl(builder, stack)?,
        Instruction::Fcmpg => fcmpg(builder, stack)?,
        Instruction::Dcmpl => dcmpl(builder, stack)?,
        Instruction::Dcmpg => dcmpg(builder, stack)?,

        Instruction::Ifeq(a) => ifeq(builder, blocks, stack, bci, *a)?,
        Instruction::Ifne(a) => ifne(builder, blocks, stack, bci, *a)?,
        Instruction::Iflt(a) => iflt(builder, blocks, stack, bci, *a)?,
        Instruction::Ifge(a) => ifge(builder, blocks, stack, bci, *a)?,
        Instruction::Ifgt(a) => ifgt(builder, blocks, stack, bci, *a)?,
        Instruction::Ifle(a) => ifle(builder, blocks, stack, bci, *a)?,
        Instruction::If_icmpeq(a) => if_icmpeq(builder, blocks, stack, bci, *a)?,
        Instruction::If_icmpne(a) => if_icmpne(builder, blocks, stack, bci, *a)?,
        Instruction::If_icmplt(a) => if_icmplt(builder, blocks, stack, bci, *a)?,
        Instruction::If_icmpge(a) => if_icmpge(builder, blocks, stack, bci, *a)?,
        Instruction::If_icmpgt(a) => if_icmpgt(builder, blocks, stack, bci, *a)?,
        Instruction::If_icmple(a) => if_icmple(builder, blocks, stack, bci, *a)?,
        Instruction::If_acmpeq(a) => if_acmpeq(builder, blocks, stack, bci, *a)?,
        Instruction::If_acmpne(a) => if_acmpne(builder, blocks, stack, bci, *a)?,
        Instruction::Goto(a) => goto(builder, blocks, stack, bci, *a)?,
        Instruction::Goto_w(a) => goto_w(builder, blocks, stack, bci, *a)?,
        Instruction::Ifnull(a) => ifnull(builder, blocks, stack, bci, *a)?,
        Instruction::Ifnonnull(a) => ifnonnull(builder, blocks, stack, bci, *a)?,
        Instruction::Tableswitch(ts) => tableswitch(builder, blocks, stack, bci, ts)?,
        Instruction::Lookupswitch(ls) => lookupswitch(builder, blocks, stack, bci, ls)?,

        Instruction::Ireturn => {
            let v = stack.pop_int(builder)?;
            // JVMS §6.5.ireturn: narrow sub-int return values according to method descriptor.
            let narrowed = match emit.return_base_type {
                Some(BaseType::Boolean) => builder.ins().band_imm_s(v, 1),
                Some(BaseType::Byte) => {
                    let b = builder.ins().ireduce(types::I8, v);
                    builder.ins().sextend(types::I32, b)
                }
                Some(BaseType::Char) => {
                    let c = builder.ins().ireduce(types::I16, v);
                    builder.ins().uextend(types::I32, c)
                }
                Some(BaseType::Short) => {
                    let s = builder.ins().ireduce(types::I16, v);
                    builder.ins().sextend(types::I32, s)
                }
                _ => v,
            };
            let raw = builder.ins().sextend(types::I64, narrowed);
            emit.return_emitted = true;
            builder
                .ins()
                .jump(emit.return_block, &[BlockArg::Value(raw)]);
        }
        Instruction::Lreturn => {
            let v = stack.pop_long(builder)?;
            emit.return_emitted = true;
            builder.ins().jump(emit.return_block, &[BlockArg::Value(v)]);
        }
        Instruction::Freturn => {
            let v = stack.pop_float(builder)?;
            let bits = builder.ins().bitcast(types::I32, MemFlagsData::new(), v);
            let raw = builder.ins().uextend(types::I64, bits);
            emit.return_emitted = true;
            builder
                .ins()
                .jump(emit.return_block, &[BlockArg::Value(raw)]);
        }
        Instruction::Dreturn => {
            let v = stack.pop_double(builder)?;
            let raw = builder.ins().bitcast(types::I64, MemFlagsData::new(), v);
            emit.return_emitted = true;
            builder
                .ins()
                .jump(emit.return_block, &[BlockArg::Value(raw)]);
        }
        Instruction::Areturn => {
            let v = stack.pop_object(builder)?;
            emit.return_emitted = true;
            builder.ins().jump(emit.return_block, &[BlockArg::Value(v)]);
        }
        Instruction::Return => {
            let zero = builder.ins().iconst(types::I64, 0);
            emit.return_emitted = true;
            builder
                .ins()
                .jump(emit.return_block, &[BlockArg::Value(zero)]);
        }

        // Allocations
        Instruction::New(cp_idx) => emit_new(emit, builder, locals, stack, bci, *cp_idx)?,
        Instruction::Newarray(atype) => emit_newarray(emit, builder, locals, stack, bci, atype)?,
        Instruction::Anewarray(cp_idx) => {
            emit_anewarray(emit, builder, locals, stack, bci, *cp_idx)?;
        }
        Instruction::Multianewarray(cp_idx, dims) => {
            emit_multianewarray(emit, builder, locals, stack, bci, *cp_idx, *dims)?;
        }
        Instruction::Arraylength => emit_arraylength(emit, builder, locals, stack, bci)?,

        // Fields & Statics
        Instruction::Getfield(cp_idx) => emit_getfield(emit, builder, locals, stack, bci, *cp_idx)?,
        Instruction::Putfield(cp_idx) => emit_putfield(emit, builder, locals, stack, bci, *cp_idx)?,
        Instruction::Getstatic(cp_idx) => {
            emit_getstatic(emit, builder, locals, stack, bci, *cp_idx)?;
        }
        Instruction::Putstatic(cp_idx) => {
            emit_putstatic(emit, builder, locals, stack, bci, *cp_idx)?;
        }

        // Type Checks
        Instruction::Checkcast(cp_idx) => {
            emit_checkcast(emit, builder, locals, stack, bci, *cp_idx)?;
        }
        Instruction::Instanceof(cp_idx) => {
            emit_instanceof(emit, builder, locals, stack, bci, *cp_idx)?;
        }

        // Invocations
        Instruction::Invokestatic(_)
        | Instruction::Invokespecial(_)
        | Instruction::Invokevirtual(_)
        | Instruction::Invokeinterface(_, _) => {
            let target = CallTarget::from_instruction(instruction)
                .ok_or_else(|| UnsupportedInstruction(instruction.clone()))?;
            emit_invoke(emit, builder, locals, stack, bci, target)?;
        }

        // Exceptions
        Instruction::Athrow => {
            let exc = stack.pop_object(builder)?;
            let refs = stack_live_refs(stack);
            emit.shadow.spill(builder, locals, &refs, &[exc], bci)?;
            let bci_v = builder.ins().iconst(types::I32, bci as i64);
            builder
                .ins()
                .call(emit.helpers.athrow, &[emit.ctx_ptr, bci_v, exc]);
            emit.jump_to_throw(builder, bci);
        }

        Instruction::Wide => wide()?,
        Instruction::Breakpoint => breakpoint(builder, stack),
        Instruction::Impdep1 => impdep1(builder, stack),
        Instruction::Impdep2 => impdep2(builder, stack),

        _ => return Err(UnsupportedInstruction(instruction.clone())),
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Inline Heap / GC / Call Emitters
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum ArrayElemKind {
    Byte,
    Char,
    Short,
    Int,
    Long,
    Float,
    Double,
    Object,
}

impl ArrayElemKind {
    const fn shift(self) -> i64 {
        match self {
            Self::Byte => 0,
            Self::Char | Self::Short => 1,
            Self::Int | Self::Float => 2,
            Self::Long | Self::Double | Self::Object => 3,
        }
    }
}

fn emit_arraylength(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
) -> Result<()> {
    let arr = stack.pop_object(builder)?;
    let refs = stack_live_refs(stack);
    emit.emit_null_check(builder, locals, &refs, arr, bci)?;
    let len = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        arr,
        emit.heap.aux_offset as i32,
    );
    stack.push_int(builder, len)
}

fn emit_array_load(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    kind: ArrayElemKind,
) -> Result<()> {
    let index = stack.pop_int(builder)?;
    let arr = stack.pop_object(builder)?;
    let refs = stack_live_refs(stack);
    emit.emit_null_check(builder, locals, &refs, arr, bci)?;

    let len = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        arr,
        emit.heap.aux_offset as i32,
    );
    let in_bounds = builder.ins().icmp(IntCC::UnsignedLessThan, index, len);
    let ok_block = builder.create_block();
    let oob_block = builder.create_block();
    builder.set_cold_block(oob_block);
    builder.ins().brif(in_bounds, ok_block, &[], oob_block, &[]);

    builder.switch_to_block(oob_block);
    emit.shadow.spill(builder, locals, &refs, &[arr], bci)?;
    let bci_v = builder.ins().iconst(types::I32, bci as i64);
    builder.ins().call(
        emit.helpers.throw_aioobe,
        &[emit.ctx_ptr, bci_v, index, len],
    );
    emit.jump_to_throw(builder, bci);

    builder.switch_to_block(ok_block);
    let idx64 = builder.ins().uextend(types::I64, index);
    let byte_off = if kind.shift() == 0 {
        idx64
    } else {
        builder.ins().ishl_imm_s(idx64, kind.shift())
    };
    let elem_addr = builder.ins().iadd(arr, byte_off);
    let hdr_off = emit.heap.header_size as i32;
    match kind {
        ArrayElemKind::Byte => {
            let v = builder
                .ins()
                .sload8(types::I32, MemFlagsData::trusted(), elem_addr, hdr_off);
            stack.push_int(builder, v)
        }
        ArrayElemKind::Char => {
            let v = builder
                .ins()
                .uload16(types::I32, MemFlagsData::trusted(), elem_addr, hdr_off);
            stack.push_int(builder, v)
        }
        ArrayElemKind::Short => {
            let v = builder
                .ins()
                .sload16(types::I32, MemFlagsData::trusted(), elem_addr, hdr_off);
            stack.push_int(builder, v)
        }
        ArrayElemKind::Int => {
            let v = builder
                .ins()
                .load(types::I32, MemFlagsData::trusted(), elem_addr, hdr_off);
            stack.push_int(builder, v)
        }
        ArrayElemKind::Long => {
            let v = builder
                .ins()
                .load(types::I64, MemFlagsData::trusted(), elem_addr, hdr_off);
            stack.push_long(builder, v)
        }
        ArrayElemKind::Float => {
            let v = builder
                .ins()
                .load(types::F32, MemFlagsData::trusted(), elem_addr, hdr_off);
            stack.push_float(builder, v)
        }
        ArrayElemKind::Double => {
            let v = builder
                .ins()
                .load(types::F64, MemFlagsData::trusted(), elem_addr, hdr_off);
            stack.push_double(builder, v)
        }
        ArrayElemKind::Object => {
            let v = builder
                .ins()
                .load(types::I64, MemFlagsData::trusted(), elem_addr, hdr_off);
            stack.push_object(builder, v)
        }
    }
}

fn emit_prim_array_store(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    kind: ArrayElemKind,
) -> Result<()> {
    let val = match kind {
        ArrayElemKind::Byte | ArrayElemKind::Char | ArrayElemKind::Short | ArrayElemKind::Int => {
            stack.pop_int(builder)?
        }
        ArrayElemKind::Long => stack.pop_long(builder)?,
        ArrayElemKind::Float => stack.pop_float(builder)?,
        ArrayElemKind::Double => stack.pop_double(builder)?,
        ArrayElemKind::Object => {
            return Err(InternalError(
                "emit_prim_array_store called for Object array".to_owned(),
            ));
        }
    };
    let index = stack.pop_int(builder)?;
    let arr = stack.pop_object(builder)?;
    let refs = stack_live_refs(stack);
    emit.emit_null_check(builder, locals, &refs, arr, bci)?;

    let len = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        arr,
        emit.heap.aux_offset as i32,
    );
    let in_bounds = builder.ins().icmp(IntCC::UnsignedLessThan, index, len);
    let ok_block = builder.create_block();
    let oob_block = builder.create_block();
    builder.set_cold_block(oob_block);
    builder.ins().brif(in_bounds, ok_block, &[], oob_block, &[]);

    builder.switch_to_block(oob_block);
    emit.shadow.spill(builder, locals, &refs, &[arr], bci)?;
    let bci_v = builder.ins().iconst(types::I32, bci as i64);
    builder.ins().call(
        emit.helpers.throw_aioobe,
        &[emit.ctx_ptr, bci_v, index, len],
    );
    emit.jump_to_throw(builder, bci);

    builder.switch_to_block(ok_block);
    let idx64 = builder.ins().uextend(types::I64, index);
    let byte_off = if kind.shift() == 0 {
        idx64
    } else {
        builder.ins().ishl_imm_s(idx64, kind.shift())
    };
    let elem_addr = builder.ins().iadd(arr, byte_off);
    let hdr_off = emit.heap.header_size as i32;
    match kind {
        ArrayElemKind::Byte => {
            // JVMS §6.5.bastore: mask value & 1 for boolean[], low 8 bits for byte[].
            let tid = builder.ins().load(
                types::I32,
                MemFlagsData::trusted(),
                arr,
                emit.heap.type_id_offset as i32,
            );
            let is_bool = builder.ins().icmp_imm_s(
                IntCC::Equal,
                tid,
                i64::from(emit.heap.type_id_boolean_array),
            );
            let masked = builder.ins().band_imm_s(val, 1);
            let stored = builder.ins().select(is_bool, masked, val);
            builder
                .ins()
                .istore8(MemFlagsData::trusted(), stored, elem_addr, hdr_off);
        }
        ArrayElemKind::Char | ArrayElemKind::Short => {
            builder
                .ins()
                .istore16(MemFlagsData::trusted(), val, elem_addr, hdr_off);
        }
        ArrayElemKind::Int | ArrayElemKind::Long | ArrayElemKind::Float | ArrayElemKind::Double => {
            builder
                .ins()
                .store(MemFlagsData::trusted(), val, elem_addr, hdr_off);
        }
        ArrayElemKind::Object => {
            return Err(InternalError(
                "emit_prim_array_store called for Object array".to_owned(),
            ));
        }
    }
    Ok(())
}

fn emit_aastore(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
) -> Result<()> {
    let val = stack.pop_object(builder)?;
    let index = stack.pop_int(builder)?;
    let arr = stack.pop_object(builder)?;
    let refs = stack_live_refs(stack);
    emit.emit_null_check(builder, locals, &refs, arr, bci)?;

    let len = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        arr,
        emit.heap.aux_offset as i32,
    );
    let in_bounds = builder.ins().icmp(IntCC::UnsignedLessThan, index, len);
    let bounds_ok = builder.create_block();
    let oob_block = builder.create_block();
    builder.set_cold_block(oob_block);
    builder
        .ins()
        .brif(in_bounds, bounds_ok, &[], oob_block, &[]);

    builder.switch_to_block(oob_block);
    emit.shadow
        .spill(builder, locals, &refs, &[arr, val], bci)?;
    let bci_v = builder.ins().iconst(types::I32, bci as i64);
    builder.ins().call(
        emit.helpers.throw_aioobe,
        &[emit.ctx_ptr, bci_v, index, len],
    );
    emit.jump_to_throw(builder, bci);

    builder.switch_to_block(bounds_ok);
    // Fast store check: `val == null` OR `arr.type_id == Object[]`.
    let store_fast = builder.create_block();
    let type_check = builder.create_block();
    let slow_block = builder.create_block();
    let done_block = builder.create_block();
    builder.set_cold_block(slow_block);
    builder.ins().brif(val, type_check, &[], store_fast, &[]);

    builder.switch_to_block(type_check);
    let arr_tid = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        arr,
        emit.heap.type_id_offset as i32,
    );
    let obj_arr_tid = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        emit.ctx_ptr,
        FastJitContext::OBJECT_ARRAY_TYPE_ID_OFFSET,
    );
    let is_obj_arr = builder.ins().icmp(IntCC::Equal, arr_tid, obj_arr_tid);
    builder
        .ins()
        .brif(is_obj_arr, store_fast, &[], slow_block, &[]);

    builder.switch_to_block(store_fast);
    let idx64 = builder.ins().uextend(types::I64, index);
    let byte_off = builder.ins().ishl_imm_s(idx64, 3);
    let base = builder
        .ins()
        .iadd_imm_s(arr, i64::from(emit.heap.header_size));
    let slot_addr = builder.ins().iadd(base, byte_off);
    emit.emit_ref_store_with_barrier(
        builder,
        locals,
        &refs,
        &[arr, val],
        arr,
        slot_addr,
        val,
        bci,
        false,
        false,
    )?;
    builder.ins().jump(done_block, &[]);

    builder.switch_to_block(slow_block);
    emit.shadow
        .spill(builder, locals, &refs, &[arr, val], bci)?;
    let bci_v = builder.ins().iconst(types::I32, bci as i64);
    builder.ins().call(
        emit.helpers.aastore_slow,
        &[emit.ctx_ptr, bci_v, arr, index, val],
    );
    emit.emit_pending_exception_check(builder, bci);
    builder.ins().jump(done_block, &[]);

    builder.switch_to_block(done_block);
    Ok(())
}

fn emit_new(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    cp_idx: u16,
) -> Result<()> {
    let refs = stack_live_refs(stack);
    let ic_ptr = emit.next_alloc_ic(builder)?;
    let state = builder
        .ins()
        .atomic_load(types::I32, MemFlagsData::trusted(), ic_ptr);
    let ready = builder
        .ins()
        .icmp_imm_s(IntCC::Equal, state, i64::from(AllocIc::READY));
    let fast_block = builder.create_block();
    let slow_block = builder.create_block();
    let done_block = builder.create_block();
    builder.set_cold_block(slow_block);
    builder.append_block_param(done_block, types::I64);
    builder.ins().brif(ready, fast_block, &[], slow_block, &[]);

    builder.switch_to_block(fast_block);
    let type_id = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        ic_ptr,
        AllocIc::TYPE_ID_OFFSET,
    );
    let const_size = emit
        .inliner
        .resolve_alloc_size(emit.declaring_class_ptr, cp_idx)
        .map(|sz| sz as usize);
    let size64 = if let Some(sz) = const_size {
        builder.ins().iconst(types::I64, sz as i64)
    } else {
        let size32 = builder.ins().load(
            types::I32,
            MemFlagsData::trusted(),
            ic_ptr,
            AllocIc::ALLOC_SIZE_OFFSET,
        );
        builder.ins().uextend(types::I64, size32)
    };
    let aux_zero = builder.ins().iconst(types::I32, 0);
    emit.emit_inline_tlab_alloc(
        builder, size64, const_size, type_id, aux_zero, slow_block, done_block,
    );

    builder.switch_to_block(slow_block);
    emit.shadow.spill(builder, locals, &refs, &[], bci)?;
    let bci_v = builder.ins().iconst(types::I32, bci as i64);
    let cp_v = builder.ins().iconst(types::I32, i64::from(cp_idx));
    let call = builder.ins().call(
        emit.helpers.alloc_object_slow,
        &[
            emit.ctx_ptr,
            bci_v,
            emit.class_ptr,
            cp_v,
            ic_ptr,
            emit.ic_table_ptr,
        ],
    );
    let obj = builder.inst_results(call)[0];
    emit.emit_pending_exception_check(builder, bci);
    builder.ins().jump(done_block, &[BlockArg::Value(obj)]);

    builder.switch_to_block(done_block);
    let result = builder.block_params(done_block)[0];
    stack.push_object(builder, result)
}

fn emit_newarray(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    atype: &ArrayType,
) -> Result<()> {
    let count = stack.pop_int(builder)?;
    let refs = stack_live_refs(stack);
    let (type_id_const, shift) = match atype {
        ArrayType::Boolean => (emit.heap.type_id_boolean_array, 0i64),
        ArrayType::Byte => (emit.heap.type_id_byte_array, 0i64),
        ArrayType::Char => (emit.heap.type_id_char_array, 1i64),
        ArrayType::Short => (emit.heap.type_id_short_array, 1i64),
        ArrayType::Int => (emit.heap.type_id_int_array, 2i64),
        ArrayType::Float => (emit.heap.type_id_float_array, 2i64),
        ArrayType::Long => (emit.heap.type_id_long_array, 3i64),
        ArrayType::Double => (emit.heap.type_id_double_array, 3i64),
    };
    let max_inline_elems =
        (emit.heap.max_immix_object_size - emit.heap.header_size) >> (shift as u32);

    // Unsigned compare catches BOTH negative counts AND LOS sizes in a single branch!
    let fast_ok = builder.ins().icmp_imm_s(
        IntCC::UnsignedLessThanOrEqual,
        count,
        i64::from(max_inline_elems),
    );
    let fast_block = builder.create_block();
    let slow_block = builder.create_block();
    let done_block = builder.create_block();
    builder.set_cold_block(slow_block);
    builder.append_block_param(done_block, types::I64);
    builder
        .ins()
        .brif(fast_ok, fast_block, &[], slow_block, &[]);

    builder.switch_to_block(fast_block);
    let cnt64 = builder.ins().uextend(types::I64, count);
    let payload_bytes = if shift == 0 {
        cnt64
    } else {
        builder.ins().ishl_imm_s(cnt64, shift)
    };
    let unaligned = builder
        .ins()
        .iadd_imm_s(payload_bytes, i64::from(emit.heap.header_size) + 15);
    let total_size = builder.ins().band_imm_s(unaligned, !15i64);
    let tid = builder.ins().iconst(types::I32, i64::from(type_id_const));
    emit.emit_inline_tlab_alloc(
        builder, total_size, None, tid, count, slow_block, done_block,
    );

    builder.switch_to_block(slow_block);
    emit.shadow.spill(builder, locals, &refs, &[], bci)?;
    let bci_v = builder.ins().iconst(types::I32, bci as i64);
    let code_v = builder.ins().iconst(types::I32, i64::from(atype.code()));
    let call = builder.ins().call(
        emit.helpers.newarray_slow,
        &[emit.ctx_ptr, bci_v, code_v, count],
    );
    let obj = builder.inst_results(call)[0];
    emit.emit_pending_exception_check(builder, bci);
    builder.ins().jump(done_block, &[BlockArg::Value(obj)]);

    builder.switch_to_block(done_block);
    let result = builder.block_params(done_block)[0];
    stack.push_object(builder, result)
}

fn emit_anewarray(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    cp_idx: u16,
) -> Result<()> {
    let count = stack.pop_int(builder)?;
    let refs = stack_live_refs(stack);
    let ic_ptr = emit.next_alloc_ic(builder)?;
    let max_inline_elems = (emit.heap.max_immix_object_size - emit.heap.header_size) >> 3;

    let state = builder
        .ins()
        .atomic_load(types::I32, MemFlagsData::trusted(), ic_ptr);
    let ready = builder
        .ins()
        .icmp_imm_s(IntCC::Equal, state, i64::from(AllocIc::READY));
    let size_ok = builder.ins().icmp_imm_s(
        IntCC::UnsignedLessThanOrEqual,
        count,
        i64::from(max_inline_elems),
    );
    let fast_ok = builder.ins().band(ready, size_ok);
    let fast_block = builder.create_block();
    let slow_block = builder.create_block();
    let done_block = builder.create_block();
    builder.set_cold_block(slow_block);
    builder.append_block_param(done_block, types::I64);
    builder
        .ins()
        .brif(fast_ok, fast_block, &[], slow_block, &[]);

    builder.switch_to_block(fast_block);
    let cnt64 = builder.ins().uextend(types::I64, count);
    let payload_bytes = builder.ins().ishl_imm_s(cnt64, 3);
    let unaligned = builder
        .ins()
        .iadd_imm_s(payload_bytes, i64::from(emit.heap.header_size) + 15);
    let total_size = builder.ins().band_imm_s(unaligned, !15i64);
    let tid = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        ic_ptr,
        AllocIc::TYPE_ID_OFFSET,
    );
    emit.emit_inline_tlab_alloc(
        builder, total_size, None, tid, count, slow_block, done_block,
    );

    builder.switch_to_block(slow_block);
    emit.shadow.spill(builder, locals, &refs, &[], bci)?;
    let bci_v = builder.ins().iconst(types::I32, bci as i64);
    let cp_v = builder.ins().iconst(types::I32, i64::from(cp_idx));
    let call = builder.ins().call(
        emit.helpers.anewarray_slow,
        &[
            emit.ctx_ptr,
            bci_v,
            emit.class_ptr,
            cp_v,
            count,
            ic_ptr,
            emit.ic_table_ptr,
        ],
    );
    let obj = builder.inst_results(call)[0];
    emit.emit_pending_exception_check(builder, bci);
    builder.ins().jump(done_block, &[BlockArg::Value(obj)]);

    builder.switch_to_block(done_block);
    let result = builder.block_params(done_block)[0];
    stack.push_object(builder, result)
}

fn emit_multianewarray(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    cp_idx: u16,
    dims: u8,
) -> Result<()> {
    let slot = emit
        .call_args_slot
        .ok_or_else(|| InternalError("missing multianewarray slot".to_owned()))?;
    let mut popped = Vec::with_capacity(usize::from(dims));
    for _ in 0..dims {
        popped.push(stack.pop_int(builder)?);
    }
    popped.reverse();
    let ptr_type = builder.func.dfg.value_type(emit.ctx_ptr);
    for (i, d) in popped.iter().enumerate() {
        builder
            .ins()
            .stack_store(ptr_type, *d, slot, (i * 4) as i32);
    }
    let refs = stack_live_refs(stack);
    emit.shadow.spill(builder, locals, &refs, &[], bci)?;
    let dims_ptr = builder.ins().stack_addr(ptr_type, slot, 0);
    let bci_v = builder.ins().iconst(types::I32, bci as i64);
    let cp_v = builder.ins().iconst(types::I32, i64::from(cp_idx));
    let dims_len = builder.ins().iconst(types::I32, i64::from(dims));
    let call = builder.ins().call(
        emit.helpers.multianewarray_slow,
        &[
            emit.ctx_ptr,
            bci_v,
            emit.class_ptr,
            cp_v,
            dims_ptr,
            dims_len,
        ],
    );
    let obj = builder.inst_results(call)[0];
    emit.emit_pending_exception_check(builder, bci);
    stack.push_object(builder, obj)
}

fn emit_plain_field_load(
    builder: &mut FunctionBuilder<'_>,
    base: Value,
    offset: i32,
    field_byte: u8,
) -> Value {
    match field_byte {
        b'Z' | b'B' => {
            let v = builder
                .ins()
                .sload8(types::I32, MemFlagsData::trusted(), base, offset);
            builder.ins().sextend(types::I64, v)
        }
        b'C' => {
            let v = builder
                .ins()
                .uload16(types::I32, MemFlagsData::trusted(), base, offset);
            builder.ins().uextend(types::I64, v)
        }
        b'S' => {
            let v = builder
                .ins()
                .sload16(types::I32, MemFlagsData::trusted(), base, offset);
            builder.ins().sextend(types::I64, v)
        }
        b'I' => {
            let v = builder
                .ins()
                .load(types::I32, MemFlagsData::trusted(), base, offset);
            builder.ins().sextend(types::I64, v)
        }
        b'F' => {
            let v = builder
                .ins()
                .load(types::I32, MemFlagsData::trusted(), base, offset);
            builder.ins().uextend(types::I64, v)
        }
        _ => builder
            .ins()
            .load(types::I64, MemFlagsData::trusted(), base, offset),
    }
}

fn emit_volatile_field_load(
    builder: &mut FunctionBuilder<'_>,
    addr: Value,
    field_byte: u8,
) -> Value {
    match field_byte {
        b'Z' | b'B' => {
            let v = builder
                .ins()
                .atomic_load(types::I8, MemFlagsData::trusted(), addr);
            builder.ins().sextend(types::I64, v)
        }
        b'C' => {
            let v = builder
                .ins()
                .atomic_load(types::I16, MemFlagsData::trusted(), addr);
            builder.ins().uextend(types::I64, v)
        }
        b'S' => {
            let v = builder
                .ins()
                .atomic_load(types::I16, MemFlagsData::trusted(), addr);
            builder.ins().sextend(types::I64, v)
        }
        b'I' => {
            let v = builder
                .ins()
                .atomic_load(types::I32, MemFlagsData::trusted(), addr);
            builder.ins().sextend(types::I64, v)
        }
        b'F' => {
            let v = builder
                .ins()
                .atomic_load(types::I32, MemFlagsData::trusted(), addr);
            builder.ins().uextend(types::I64, v)
        }
        _ => builder
            .ins()
            .atomic_load(types::I64, MemFlagsData::trusted(), addr),
    }
}

fn emit_plain_field_store(
    builder: &mut FunctionBuilder<'_>,
    base: Value,
    offset: i32,
    val: Value,
    field_byte: u8,
) {
    match field_byte {
        b'Z' => {
            let b = builder.ins().band_imm_s(val, 1);
            builder
                .ins()
                .istore8(MemFlagsData::trusted(), b, base, offset);
        }
        b'B' => {
            builder
                .ins()
                .istore8(MemFlagsData::trusted(), val, base, offset);
        }
        b'C' | b'S' => {
            builder
                .ins()
                .istore16(MemFlagsData::trusted(), val, base, offset);
        }
        _ => {
            builder
                .ins()
                .store(MemFlagsData::trusted(), val, base, offset);
        }
    }
}

fn emit_volatile_field_store(
    builder: &mut FunctionBuilder<'_>,
    addr: Value,
    val: Value,
    field_byte: u8,
) {
    match field_byte {
        b'Z' => {
            let b = builder.ins().band_imm_s(val, 1);
            let b8 = builder.ins().ireduce(types::I8, b);
            builder
                .ins()
                .atomic_store(MemFlagsData::trusted(), b8, addr);
        }
        b'B' => {
            let b8 = builder.ins().ireduce(types::I8, val);
            builder
                .ins()
                .atomic_store(MemFlagsData::trusted(), b8, addr);
        }
        b'C' | b'S' => {
            let s16 = builder.ins().ireduce(types::I16, val);
            builder
                .ins()
                .atomic_store(MemFlagsData::trusted(), s16, addr);
        }
        b'F' => {
            let bits = builder.ins().bitcast(types::I32, MemFlagsData::new(), val);
            builder
                .ins()
                .atomic_store(MemFlagsData::trusted(), bits, addr);
        }
        b'D' => {
            let bits = builder.ins().bitcast(types::I64, MemFlagsData::new(), val);
            builder
                .ins()
                .atomic_store(MemFlagsData::trusted(), bits, addr);
        }
        _ => {
            builder
                .ins()
                .atomic_store(MemFlagsData::trusted(), val, addr);
        }
    }
}

fn emit_normalize_static_primitive(
    builder: &mut FunctionBuilder<'_>,
    field_byte: u8,
    kind: FieldKind,
    val: Value,
) -> Value {
    match field_byte {
        b'Z' => {
            let b = builder.ins().band_imm_s(val, 1);
            builder.ins().sextend(types::I64, b)
        }
        b'B' => {
            let b = builder.ins().ireduce(types::I8, val);
            builder.ins().sextend(types::I64, b)
        }
        b'C' => {
            let c = builder.ins().band_imm_s(val, 0xFFFF);
            builder.ins().uextend(types::I64, c)
        }
        b'S' => {
            let s = builder.ins().ireduce(types::I16, val);
            builder.ins().sextend(types::I64, s)
        }
        _ => kind.bits(builder, val),
    }
}

fn emit_getfield(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    cp_idx: u16,
) -> Result<()> {
    let descriptor = resolve_field_descriptor(emit.constant_pool, cp_idx)?;
    let kind = FieldKind::from_descriptor(descriptor)?;
    let field_byte = descriptor.as_bytes().first().copied().unwrap_or(b'I');
    let obj = stack.pop_object(builder)?;
    let refs = stack_live_refs(stack);

    // Compile-time constant field folding (eliminates FieldIc loads, branches, and slow path).
    if let Some(resolved) = emit
        .inliner
        .resolve_instance_field(emit.declaring_class_ptr, cp_idx)
    {
        if let Some(owner) = resolved.owner {
            emit.ic_table.retain_owner(owner);
        }
        emit.emit_null_check(builder, locals, &refs, obj, bci)?;
        let bits = if resolved.is_volatile {
            let addr = builder
                .ins()
                .iadd_imm_s(obj, i64::from(resolved.byte_offset));
            emit_volatile_field_load(builder, addr, field_byte)
        } else {
            emit_plain_field_load(builder, obj, resolved.byte_offset as i32, field_byte)
        };
        return push_field_bits(builder, stack, kind, bits);
    }

    let ic_ptr = emit.next_field_ic(builder)?;

    let state = builder
        .ins()
        .atomic_load(types::I32, MemFlagsData::trusted(), ic_ptr);
    // `state == 1` (normal) or `state == 2` (volatile); `0` (unresolved) and `3` (slow) bail out.
    let state_m1 = builder.ins().iadd_imm_s(state, -1);
    let fast_ok = builder
        .ins()
        .icmp_imm_s(IntCC::UnsignedLessThanOrEqual, state_m1, 1);
    let fast_block = builder.create_block();
    let slow_block = builder.create_block();
    let done_block = builder.create_block();
    builder.set_cold_block(slow_block);
    builder.append_block_param(done_block, types::I64);
    builder
        .ins()
        .brif(fast_ok, fast_block, &[], slow_block, &[]);

    builder.switch_to_block(fast_block);
    emit.emit_null_check(builder, locals, &refs, obj, bci)?;
    let off32 = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        ic_ptr,
        FieldIc::BYTE_OFFSET_OFFSET,
    );
    let off64 = builder.ins().uextend(types::I64, off32);
    let addr = builder.ins().iadd(obj, off64);
    let is_vol = builder
        .ins()
        .icmp_imm_s(IntCC::Equal, state, i64::from(FieldIc::READY_VOLATILE));
    let plain_load_block = builder.create_block();
    let vol_load_block = builder.create_block();
    builder
        .ins()
        .brif(is_vol, vol_load_block, &[], plain_load_block, &[]);

    builder.switch_to_block(plain_load_block);
    let plain_bits = emit_plain_field_load(builder, addr, 0, field_byte);
    builder
        .ins()
        .jump(done_block, &[BlockArg::Value(plain_bits)]);

    builder.switch_to_block(vol_load_block);
    let vol_bits = emit_volatile_field_load(builder, addr, field_byte);
    builder.ins().jump(done_block, &[BlockArg::Value(vol_bits)]);

    builder.switch_to_block(slow_block);
    emit.shadow.spill(builder, locals, &refs, &[obj], bci)?;
    let bci_v = builder.ins().iconst(types::I32, bci as i64);
    let cp_v = builder.ins().iconst(types::I32, i64::from(cp_idx));
    let call = builder.ins().call(
        emit.helpers.getfield_slow,
        &[
            emit.ctx_ptr,
            bci_v,
            emit.class_ptr,
            cp_v,
            obj,
            ic_ptr,
            emit.ic_table_ptr,
        ],
    );
    let slow_bits = builder.inst_results(call)[0];
    emit.emit_pending_exception_check(builder, bci);
    builder
        .ins()
        .jump(done_block, &[BlockArg::Value(slow_bits)]);

    builder.switch_to_block(done_block);
    let bits = builder.block_params(done_block)[0];
    push_field_bits(builder, stack, kind, bits)
}

fn emit_putfield(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    cp_idx: u16,
) -> Result<()> {
    let descriptor = resolve_field_descriptor(emit.constant_pool, cp_idx)?;
    let kind = FieldKind::from_descriptor(descriptor)?;
    let field_byte = descriptor.as_bytes().first().copied().unwrap_or(b'I');
    let val = pop_field_value(builder, stack, kind)?;
    let obj = stack.pop_object(builder)?;
    let refs = stack_live_refs(stack);

    // Compile-time constant field folding (preserves JVMS final-field write checks).
    if let Some(resolved) = emit
        .inliner
        .resolve_instance_field(emit.declaring_class_ptr, cp_idx)
        && (!resolved.is_final
            || (emit.method_kind_flags == (1 << 30)
                && emit.declaring_class_ptr == resolved.declaring_class_ptr))
    {
        if let Some(owner) = resolved.owner {
            emit.ic_table.retain_owner(owner);
        }
        let extra_for_npe: &[Value] = if matches!(kind, FieldKind::Object) {
            &[val]
        } else {
            &[]
        };
        let mut npe_refs = refs.clone();
        npe_refs.extend_from_slice(extra_for_npe);
        emit.emit_null_check(builder, locals, &npe_refs, obj, bci)?;
        if matches!(kind, FieldKind::Object) {
            let addr = builder
                .ins()
                .iadd_imm_s(obj, i64::from(resolved.byte_offset));
            emit.emit_ref_store_with_barrier(
                builder,
                locals,
                &refs,
                &[obj, val],
                obj,
                addr,
                val,
                bci,
                resolved.is_volatile,
                resolved.in_arena,
            )?;
        } else if resolved.is_volatile {
            let addr = builder
                .ins()
                .iadd_imm_s(obj, i64::from(resolved.byte_offset));
            emit_volatile_field_store(builder, addr, val, field_byte);
        } else {
            emit_plain_field_store(builder, obj, resolved.byte_offset as i32, val, field_byte);
        }
        return Ok(());
    }

    let ic_ptr = emit.next_field_ic(builder)?;

    let state = builder
        .ins()
        .atomic_load(types::I32, MemFlagsData::trusted(), ic_ptr);
    let state_m1 = builder.ins().iadd_imm_s(state, -1);
    let fast_ok = builder
        .ins()
        .icmp_imm_s(IntCC::UnsignedLessThanOrEqual, state_m1, 1);
    let fast_block = builder.create_block();
    let slow_block = builder.create_block();
    let done_block = builder.create_block();
    builder.set_cold_block(slow_block);
    builder
        .ins()
        .brif(fast_ok, fast_block, &[], slow_block, &[]);

    builder.switch_to_block(fast_block);
    let extra_for_npe: &[Value] = if matches!(kind, FieldKind::Object) {
        &[val]
    } else {
        &[]
    };
    let mut npe_refs = refs.clone();
    npe_refs.extend_from_slice(extra_for_npe);
    emit.emit_null_check(builder, locals, &npe_refs, obj, bci)?;
    let off32 = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        ic_ptr,
        FieldIc::BYTE_OFFSET_OFFSET,
    );
    let off64 = builder.ins().uextend(types::I64, off32);
    let addr = builder.ins().iadd(obj, off64);
    let is_vol = builder
        .ins()
        .icmp_imm_s(IntCC::Equal, state, i64::from(FieldIc::READY_VOLATILE));

    if matches!(kind, FieldKind::Object) {
        let vol_block = builder.create_block();
        let plain_block = builder.create_block();
        builder.ins().brif(is_vol, vol_block, &[], plain_block, &[]);

        builder.switch_to_block(plain_block);
        emit.emit_ref_store_with_barrier(
            builder,
            locals,
            &refs,
            &[obj, val],
            obj,
            addr,
            val,
            bci,
            false,
            false,
        )?;
        builder.ins().jump(done_block, &[]);

        builder.switch_to_block(vol_block);
        emit.emit_ref_store_with_barrier(
            builder,
            locals,
            &refs,
            &[obj, val],
            obj,
            addr,
            val,
            bci,
            true,
            false,
        )?;
    } else {
        let vol_store_block = builder.create_block();
        let plain_store_block = builder.create_block();
        builder
            .ins()
            .brif(is_vol, vol_store_block, &[], plain_store_block, &[]);

        builder.switch_to_block(plain_store_block);
        emit_plain_field_store(builder, addr, 0, val, field_byte);
        builder.ins().jump(done_block, &[]);

        builder.switch_to_block(vol_store_block);
        emit_volatile_field_store(builder, addr, val, field_byte);
    }
    builder.ins().jump(done_block, &[]);

    builder.switch_to_block(slow_block);
    let extra_slow: &[Value] = if matches!(kind, FieldKind::Object) {
        &[obj, val]
    } else {
        &[obj]
    };
    emit.shadow.spill(builder, locals, &refs, extra_slow, bci)?;
    let bci_v = builder
        .ins()
        .iconst(types::I32, i64::from((bci as i32) | emit.method_kind_flags));
    let cp_v = builder.ins().iconst(types::I32, i64::from(cp_idx));
    let val_bits = kind.bits(builder, val);
    builder.ins().call(
        emit.helpers.putfield_slow,
        &[
            emit.ctx_ptr,
            bci_v,
            emit.class_ptr,
            cp_v,
            obj,
            val_bits,
            ic_ptr,
            emit.ic_table_ptr,
        ],
    );
    emit.emit_pending_exception_check(builder, bci);
    builder.ins().jump(done_block, &[]);

    builder.switch_to_block(done_block);
    Ok(())
}

fn emit_getstatic(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    cp_idx: u16,
) -> Result<()> {
    let descriptor = resolve_field_descriptor(emit.constant_pool, cp_idx)?;
    let kind = FieldKind::from_descriptor(descriptor)?;
    let refs = stack_live_refs(stack);

    if let Some(resolved) = emit
        .inliner
        .resolve_static_field(emit.declaring_class_ptr, cp_idx)
    {
        if let Some(owner) = resolved.owner {
            emit.ic_table.retain_owner(owner);
        }
        let cell_ptr = builder.ins().iconst(types::I64, resolved.cell_ptr as i64);
        let bits = if resolved.is_volatile {
            builder
                .ins()
                .atomic_load(types::I64, MemFlagsData::trusted(), cell_ptr)
        } else {
            builder
                .ins()
                .load(types::I64, MemFlagsData::trusted(), cell_ptr, 0)
        };
        return push_field_bits(builder, stack, kind, bits);
    }

    let ic_ptr = emit.next_static_ic(builder)?;

    let state = builder
        .ins()
        .atomic_load(types::I32, MemFlagsData::trusted(), ic_ptr);
    let ready = builder
        .ins()
        .icmp_imm_s(IntCC::Equal, state, i64::from(StaticIc::READY));
    let fast_block = builder.create_block();
    let slow_block = builder.create_block();
    let done_block = builder.create_block();
    builder.set_cold_block(slow_block);
    builder.append_block_param(done_block, types::I64);
    builder.ins().brif(ready, fast_block, &[], slow_block, &[]);

    builder.switch_to_block(fast_block);
    let cell_ptr = builder.ins().load(
        types::I64,
        MemFlagsData::trusted(),
        ic_ptr,
        StaticIc::CELL_PTR_OFFSET,
    );
    let is_vol = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        ic_ptr,
        StaticIc::VOLATILE_OFFSET,
    );
    let vol_load = builder.create_block();
    let plain_load = builder.create_block();
    builder.ins().brif(is_vol, vol_load, &[], plain_load, &[]);
    builder.switch_to_block(plain_load);
    let plain_bits = builder
        .ins()
        .load(types::I64, MemFlagsData::trusted(), cell_ptr, 0);
    builder
        .ins()
        .jump(done_block, &[BlockArg::Value(plain_bits)]);
    builder.switch_to_block(vol_load);
    let vol_bits = builder
        .ins()
        .atomic_load(types::I64, MemFlagsData::trusted(), cell_ptr);
    builder.ins().jump(done_block, &[BlockArg::Value(vol_bits)]);

    builder.switch_to_block(slow_block);
    emit.shadow.spill(builder, locals, &refs, &[], bci)?;
    let bci_v = builder.ins().iconst(types::I32, bci as i64);
    let cp_v = builder.ins().iconst(types::I32, i64::from(cp_idx));
    let call = builder.ins().call(
        emit.helpers.getstatic_slow,
        &[
            emit.ctx_ptr,
            bci_v,
            emit.class_ptr,
            cp_v,
            ic_ptr,
            emit.ic_table_ptr,
        ],
    );
    let slow_bits = builder.inst_results(call)[0];
    emit.emit_pending_exception_check(builder, bci);
    builder
        .ins()
        .jump(done_block, &[BlockArg::Value(slow_bits)]);

    builder.switch_to_block(done_block);
    let bits = builder.block_params(done_block)[0];
    push_field_bits(builder, stack, kind, bits)
}

fn emit_putstatic(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    cp_idx: u16,
) -> Result<()> {
    let descriptor = resolve_field_descriptor(emit.constant_pool, cp_idx)?;
    let kind = FieldKind::from_descriptor(descriptor)?;
    let field_byte = descriptor.as_bytes().first().copied().unwrap_or(b'I');
    let val = pop_field_value(builder, stack, kind)?;
    let refs = stack_live_refs(stack);

    if !matches!(kind, FieldKind::Object)
        && let Some(resolved) = emit
            .inliner
            .resolve_static_field(emit.declaring_class_ptr, cp_idx)
        && (!resolved.is_final
            || (emit.method_kind_flags == (1 << 29)
                && emit.declaring_class_ptr == resolved.declaring_class_ptr))
    {
        if let Some(owner) = resolved.owner {
            emit.ic_table.retain_owner(owner);
        }
        let normalized = emit_normalize_static_primitive(builder, field_byte, kind, val);
        let cell_ptr = builder.ins().iconst(types::I64, resolved.cell_ptr as i64);
        if resolved.is_volatile {
            builder
                .ins()
                .atomic_store(MemFlagsData::trusted(), normalized, cell_ptr);
        } else {
            builder
                .ins()
                .store(MemFlagsData::trusted(), normalized, cell_ptr, 0);
        }
        return Ok(());
    }

    let ic_ptr = emit.next_static_ic(builder)?;

    if matches!(kind, FieldKind::Object) {
        // Static reference stores update rooted `StaticFieldStorage::value` + `raw` mirror.
        emit.shadow.spill(builder, locals, &refs, &[val], bci)?;
        let bci_v = builder
            .ins()
            .iconst(types::I32, i64::from((bci as i32) | emit.method_kind_flags));
        let cp_v = builder.ins().iconst(types::I32, i64::from(cp_idx));
        builder.ins().call(
            emit.helpers.putstatic_slow,
            &[
                emit.ctx_ptr,
                bci_v,
                emit.class_ptr,
                cp_v,
                val,
                ic_ptr,
                emit.ic_table_ptr,
            ],
        );
        emit.emit_pending_exception_check(builder, bci);
        return Ok(());
    }

    let state = builder
        .ins()
        .atomic_load(types::I32, MemFlagsData::trusted(), ic_ptr);
    let ready = builder
        .ins()
        .icmp_imm_s(IntCC::Equal, state, i64::from(StaticIc::READY));
    let fast_block = builder.create_block();
    let slow_block = builder.create_block();
    let done_block = builder.create_block();
    builder.set_cold_block(slow_block);
    builder.ins().brif(ready, fast_block, &[], slow_block, &[]);

    builder.switch_to_block(fast_block);
    let normalized = emit_normalize_static_primitive(builder, field_byte, kind, val);
    let cell_ptr = builder.ins().load(
        types::I64,
        MemFlagsData::trusted(),
        ic_ptr,
        StaticIc::CELL_PTR_OFFSET,
    );
    let is_vol = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        ic_ptr,
        StaticIc::VOLATILE_OFFSET,
    );
    let vol_store = builder.create_block();
    let plain_store = builder.create_block();
    builder.ins().brif(is_vol, vol_store, &[], plain_store, &[]);
    builder.switch_to_block(plain_store);
    builder
        .ins()
        .store(MemFlagsData::trusted(), normalized, cell_ptr, 0);
    builder.ins().jump(done_block, &[]);

    builder.switch_to_block(vol_store);
    builder
        .ins()
        .atomic_store(MemFlagsData::trusted(), normalized, cell_ptr);
    builder.ins().jump(done_block, &[]);

    builder.switch_to_block(slow_block);
    emit.shadow.spill(builder, locals, &refs, &[], bci)?;
    let bci_v = builder
        .ins()
        .iconst(types::I32, i64::from((bci as i32) | emit.method_kind_flags));
    let cp_v = builder.ins().iconst(types::I32, i64::from(cp_idx));
    let val_bits = kind.bits(builder, val);
    builder.ins().call(
        emit.helpers.putstatic_slow,
        &[
            emit.ctx_ptr,
            bci_v,
            emit.class_ptr,
            cp_v,
            val_bits,
            ic_ptr,
            emit.ic_table_ptr,
        ],
    );
    emit.emit_pending_exception_check(builder, bci);
    builder.ins().jump(done_block, &[]);

    builder.switch_to_block(done_block);
    Ok(())
}

fn emit_checkcast(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    cp_idx: u16,
) -> Result<()> {
    let obj = stack.pop_object(builder)?;
    let refs = stack_live_refs(stack);
    let ic_ptr = emit.next_type_check_ic(builder)?;

    let non_null = builder.create_block();
    let slow_block = builder.create_block();
    let done_block = builder.create_block();
    builder.set_cold_block(slow_block);
    builder.ins().brif(obj, non_null, &[], done_block, &[]);

    builder.switch_to_block(non_null);
    let state = builder
        .ins()
        .atomic_load(types::I32, MemFlagsData::trusted(), ic_ptr);
    let is_any = builder
        .ins()
        .icmp_imm_s(IntCC::Equal, state, i64::from(TypeCheckIc::ANY_OBJECT));
    let check_tid = builder.create_block();
    builder.ins().brif(is_any, done_block, &[], check_tid, &[]);

    builder.switch_to_block(check_tid);
    let resolved =
        builder
            .ins()
            .icmp_imm_s(IntCC::NotEqual, state, i64::from(TypeCheckIc::UNRESOLVED));
    let cmp_block = builder.create_block();
    builder
        .ins()
        .brif(resolved, cmp_block, &[], slow_block, &[]);

    builder.switch_to_block(cmp_block);
    let actual_tid = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        obj,
        emit.heap.type_id_offset as i32,
    );
    let target_tid = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        ic_ptr,
        TypeCheckIc::TARGET_TYPE_ID_OFFSET,
    );
    let eq = builder.ins().icmp(IntCC::Equal, actual_tid, target_tid);
    builder.ins().brif(eq, done_block, &[], slow_block, &[]);

    builder.switch_to_block(slow_block);
    emit.shadow.spill(builder, locals, &refs, &[obj], bci)?;
    let bci_v = builder.ins().iconst(types::I32, bci as i64);
    let cp_v = builder.ins().iconst(types::I32, i64::from(cp_idx));
    builder.ins().call(
        emit.helpers.checkcast_slow,
        &[
            emit.ctx_ptr,
            bci_v,
            emit.class_ptr,
            cp_v,
            obj,
            ic_ptr,
            emit.ic_table_ptr,
        ],
    );
    emit.emit_pending_exception_check(builder, bci);
    builder.ins().jump(done_block, &[]);

    builder.switch_to_block(done_block);
    stack.push_object(builder, obj)
}

fn emit_instanceof(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    cp_idx: u16,
) -> Result<()> {
    let obj = stack.pop_object(builder)?;
    let refs = stack_live_refs(stack);
    let ic_ptr = emit.next_type_check_ic(builder)?;

    let non_null = builder.create_block();
    let slow_block = builder.create_block();
    let done_block = builder.create_block();
    builder.set_cold_block(slow_block);
    builder.append_block_param(done_block, types::I32);

    let zero32 = builder.ins().iconst(types::I32, 0);
    builder
        .ins()
        .brif(obj, non_null, &[], done_block, &[BlockArg::Value(zero32)]);

    builder.switch_to_block(non_null);
    let state = builder
        .ins()
        .atomic_load(types::I32, MemFlagsData::trusted(), ic_ptr);
    let one32 = builder.ins().iconst(types::I32, 1);
    let is_any = builder
        .ins()
        .icmp_imm_s(IntCC::Equal, state, i64::from(TypeCheckIc::ANY_OBJECT));
    let check_tid = builder.create_block();
    builder.ins().brif(
        is_any,
        done_block,
        &[BlockArg::Value(one32)],
        check_tid,
        &[],
    );

    builder.switch_to_block(check_tid);
    let resolved =
        builder
            .ins()
            .icmp_imm_s(IntCC::NotEqual, state, i64::from(TypeCheckIc::UNRESOLVED));
    let cmp_block = builder.create_block();
    builder
        .ins()
        .brif(resolved, cmp_block, &[], slow_block, &[]);

    builder.switch_to_block(cmp_block);
    let actual_tid = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        obj,
        emit.heap.type_id_offset as i32,
    );
    let target_tid = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        ic_ptr,
        TypeCheckIc::TARGET_TYPE_ID_OFFSET,
    );
    let eq = builder.ins().icmp(IntCC::Equal, actual_tid, target_tid);
    let mismatch = builder.create_block();
    builder
        .ins()
        .brif(eq, done_block, &[BlockArg::Value(one32)], mismatch, &[]);

    builder.switch_to_block(mismatch);
    // Exact iff states (3 = primitive array, 4 = final non-array class) definitely return 0.
    let is_iff = builder.ins().icmp_imm_s(
        IntCC::UnsignedGreaterThanOrEqual,
        state,
        i64::from(TypeCheckIc::EXACT_IFF_PRIM_ARRAY),
    );
    builder.ins().brif(
        is_iff,
        done_block,
        &[BlockArg::Value(zero32)],
        slow_block,
        &[],
    );

    builder.switch_to_block(slow_block);
    emit.shadow.spill(builder, locals, &refs, &[obj], bci)?;
    let bci_v = builder.ins().iconst(types::I32, bci as i64);
    let cp_v = builder.ins().iconst(types::I32, i64::from(cp_idx));
    let call = builder.ins().call(
        emit.helpers.instanceof_slow,
        &[
            emit.ctx_ptr,
            bci_v,
            emit.class_ptr,
            cp_v,
            obj,
            ic_ptr,
            emit.ic_table_ptr,
        ],
    );
    let slow_val = builder.inst_results(call)[0];
    emit.emit_pending_exception_check(builder, bci);
    builder.ins().jump(done_block, &[BlockArg::Value(slow_val)]);

    builder.switch_to_block(done_block);
    let result = builder.block_params(done_block)[0];
    stack.push_int(builder, result)
}

fn emit_ldc(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    cp_idx: u16,
) -> Result<()> {
    match emit.constant_pool.try_get(cp_idx)? {
        Constant::Integer(v) => {
            let c = builder.ins().iconst(types::I32, i64::from(*v));
            stack.push_int(builder, c)
        }
        Constant::Float(v) => {
            let c = builder.ins().f32const(*v);
            stack.push_float(builder, c)
        }
        Constant::Long(v) => {
            let c = builder.ins().iconst(types::I64, *v);
            stack.push_long(builder, c)
        }
        Constant::Double(v) => {
            let c = builder.ins().f64const(*v);
            stack.push_double(builder, c)
        }
        _ => {
            let refs = stack_live_refs(stack);
            emit.shadow.spill(builder, locals, &refs, &[], bci)?;
            let bci_v = builder.ins().iconst(types::I32, bci as i64);
            let cp_v = builder.ins().iconst(types::I32, i64::from(cp_idx));
            let call = builder.ins().call(
                emit.helpers.ldc_slow,
                &[emit.ctx_ptr, bci_v, emit.class_ptr, cp_v],
            );
            let obj = builder.inst_results(call)[0];
            emit.emit_pending_exception_check(builder, bci);
            stack.push_object(builder, obj)
        }
    }
}

fn emit_slow_invoke(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    bci: usize,
    target: CallTarget,
    ic_ptr: Value,
    raw_args: &[Value],
) -> Value {
    let (cp_idx, _, kind_code) = call_target_info(target);
    let ptr_type = builder.func.dfg.value_type(emit.ctx_ptr);
    let args_ptr = if let Some(slot) = emit.call_args_slot {
        for (i, &arg) in raw_args.iter().enumerate() {
            builder
                .ins()
                .stack_store(types::I64, arg, slot, (i * 8) as i32);
        }
        builder.ins().stack_addr(ptr_type, slot, 0)
    } else {
        builder.ins().iconst(ptr_type, 0)
    };
    let bci_v = builder.ins().iconst(types::I32, bci as i64);
    let kind_v = builder.ins().iconst(types::I32, i64::from(kind_code));
    let cp_v = builder.ins().iconst(types::I32, i64::from(cp_idx));
    let nargs_v = builder.ins().iconst(types::I32, raw_args.len() as i64);
    let call = builder.ins().call(
        emit.helpers.invoke_slow,
        &[
            emit.ctx_ptr,
            bci_v,
            emit.class_ptr,
            kind_v,
            cp_v,
            ic_ptr,
            emit.ic_table_ptr,
            args_ptr,
            nargs_v,
        ],
    );
    let slow_ret = builder.inst_results(call)[0];
    emit.emit_pending_exception_check(builder, bci);
    slow_ret
}

fn emit_invoke(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    target: CallTarget,
) -> Result<()> {
    // 1. Inline compile-time recognized intrinsics!
    if let Some(intrinsic) = classify_intrinsic(
        emit.constant_pool,
        target,
        emit.inliner.is_object_init_noop(emit.declaring_class_ptr),
    ) {
        match intrinsic {
            KnownIntrinsic::SystemNanoTime => {
                let call = builder.ins().call(emit.helpers.nano_time, &[]);
                let ns = builder.inst_results(call)[0];
                return stack.push_long(builder, ns);
            }
            KnownIntrinsic::LongNumberOfLeadingZeros => {
                let v = stack.pop_long(builder)?;
                let lz64 = builder.ins().clz(v);
                let lz32 = builder.ins().ireduce(types::I32, lz64);
                return stack.push_int(builder, lz32);
            }
            KnownIntrinsic::IntNumberOfLeadingZeros => {
                let v = stack.pop_int(builder)?;
                let lz = builder.ins().clz(v);
                return stack.push_int(builder, lz);
            }
            KnownIntrinsic::MathMinInt => {
                let b = stack.pop_int(builder)?;
                let a = stack.pop_int(builder)?;
                let m = builder.ins().smin(a, b);
                return stack.push_int(builder, m);
            }
            KnownIntrinsic::MathMaxInt => {
                let b = stack.pop_int(builder)?;
                let a = stack.pop_int(builder)?;
                let m = builder.ins().smax(a, b);
                return stack.push_int(builder, m);
            }
            KnownIntrinsic::MathMinLong => {
                let b = stack.pop_long(builder)?;
                let a = stack.pop_long(builder)?;
                let m = builder.ins().smin(a, b);
                return stack.push_long(builder, m);
            }
            KnownIntrinsic::MathMaxLong => {
                let b = stack.pop_long(builder)?;
                let a = stack.pop_long(builder)?;
                let m = builder.ins().smax(a, b);
                return stack.push_long(builder, m);
            }
            KnownIntrinsic::ObjectInit => {
                let recv = stack.pop_object(builder)?;
                let refs = stack_live_refs(stack);
                emit.emit_null_check(builder, locals, &refs, recv, bci)?;
                return Ok(());
            }
        }
    }

    // 2. Inline planned hot callees directly into the caller's Cranelift CFG.
    let (cp_idx, has_recv, kind_code) = call_target_info(target);
    let (param_types, ret_type) = call_signature(emit.constant_pool, target)?;

    if let Some(&(child_scope_id, child_inline_frame_id)) =
        emit.inline_plan.get(&(emit.scope_id, bci))
    {
        let mut typed_args: Vec<(StackType, Value)> =
            Vec::with_capacity(param_types.len() + usize::from(has_recv));
        for ft in param_types.iter().rev() {
            let vk = field_type_to_value_kind(ft);
            let st = field_type_to_stack_type(ft);
            let val = pop_value_by_kind(builder, stack, vk)?;
            typed_args.push((st, val));
        }
        let recv_val = if has_recv {
            let r = stack.pop_object(builder)?;
            typed_args.push((StackType::Reference, r));
            Some(r)
        } else {
            None
        };
        typed_args.reverse();

        let remaining_refs = stack_live_refs(stack);
        if let Some(recv) = recv_val {
            emit.emit_null_check(builder, locals, &remaining_refs, recv, bci)?;
        }

        // Capture all live caller roots (strictly dominates every block in the inlined callee).
        let mut caller_live_roots = emit.shadow.inherited_roots.clone();
        for local_idx in emit.shadow.liveness.at(bci)? {
            let v = locals.get_object(builder, local_idx)?;
            if !caller_live_roots.contains(&v) {
                caller_live_roots.push(v);
            }
        }
        for &v in &remaining_refs {
            if !caller_live_roots.contains(&v) {
                caller_live_roots.push(v);
            }
        }

        let inline_done_block = builder.create_block();
        builder.append_block_param(inline_done_block, types::I64);

        let ic = emit.next_call_ic(builder, CallIc::INLINED)?;
        let state = builder
            .ins()
            .atomic_load(types::I32, MemFlagsData::trusted(), ic);
        let valid = builder
            .ins()
            .icmp_imm_s(IntCC::Equal, state, i64::from(CallIc::INLINED));
        let inline_body = builder.create_block();
        let invalidated = builder.create_block();
        builder.set_cold_block(invalidated);
        builder
            .ins()
            .brif(valid, inline_body, &[], invalidated, &[]);

        // An active caller keeps its own bytecode and constant pool. A new invocation from
        // that frame must resolve the current callee, even if it was inlined before redefinition.
        builder.switch_to_block(invalidated);
        let kinds = has_recv
            .then_some(FastValueKind::Object)
            .into_iter()
            .chain(param_types.iter().map(field_type_to_value_kind));
        let mut raw_args = Vec::with_capacity(typed_args.len());
        let mut ref_args = Vec::new();
        for ((_, value), kind) in typed_args.iter().zip(kinds) {
            raw_args.push(encode_stack_value_to_u64(builder, kind, *value));
            if kind == FastValueKind::Object {
                ref_args.push(*value);
            }
        }
        emit.shadow
            .spill(builder, locals, &remaining_refs, &ref_args, bci)?;
        let result = emit_slow_invoke(emit, builder, bci, target, ic, &raw_args);
        builder
            .ins()
            .jump(inline_done_block, &[BlockArg::Value(result)]);
        builder.switch_to_block(inline_body);

        let mut local_lazy_dispatch: Option<Block> = None;
        let caller_has_handler = matches!(emit.throw_policy, ThrowPolicy::Local) && {
            let pc_u16 = u16::try_from(bci).unwrap_or(u16::MAX);
            emit.exception_table
                .iter()
                .any(|e| e.range_pc.contains(&pc_u16))
        };

        let inliner = emit.inliner;
        let inline_plan = emit.inline_plan;
        let caller_class_ptr = emit.declaring_class_ptr;
        let mut emitted_return = false;
        let mut inline_err: Option<crate::Error> = None;
        let found = {
            let mut run_inline =
                |callee_cf: &ClassFile<'_>,
                 callee_method: &Method,
                 callee_class_ptr: usize,
                 _callee_method_ptr: usize,
                 _owner: Option<Arc<dyn Any + Send + Sync>>| {
                    let child_policy = match &mut emit.throw_policy {
                        ThrowPolicy::LazyDispatch(parent_slot) => {
                            ThrowPolicy::LazyDispatch(parent_slot)
                        }
                        ThrowPolicy::Local if caller_has_handler => {
                            ThrowPolicy::LazyDispatch(&mut local_lazy_dispatch)
                        }
                        ThrowPolicy::Local | ThrowPolicy::DirectEpilogue => {
                            ThrowPolicy::DirectEpilogue
                        }
                    };
                    match emit_inlined_callee(
                        emit.isa,
                        emit.heap,
                        emit.helpers,
                        emit.shadow,
                        emit.ctx_ptr,
                        emit.ic_table_ptr,
                        emit.safepoint_flag_ptr,
                        emit.satb_active_ptr,
                        emit.card_table_bias,
                        emit.arena_base,
                        emit.arena_len,
                        emit.epilogue_block,
                        inline_done_block,
                        emit.call_args_slot,
                        emit.direct_sigs,
                        emit.pending_dispatches,
                        child_policy,
                        emit.ic_table,
                        child_scope_id,
                        child_inline_frame_id,
                        emit.cursors,
                        inliner,
                        inline_plan,
                        builder,
                        callee_cf,
                        callee_method,
                        callee_class_ptr,
                        &typed_args,
                        std::mem::take(&mut caller_live_roots),
                    ) {
                        Ok(did_return) => emitted_return = did_return,
                        Err(err) => inline_err = Some(err),
                    }
                };
            inliner.with_inline_callee(caller_class_ptr, kind_code, cp_idx, &mut run_inline)
        };

        if let Some(err) = inline_err {
            return Err(err);
        }
        if !found {
            return Err(InternalError(
                "planned inline callee unavailable during codegen".to_owned(),
            ));
        }
        if let Some(dispatch_block) = local_lazy_dispatch {
            emit.pending_dispatches.push(PendingExceptionDispatch {
                dispatch_block,
                bci,
            });
        }
        if !emitted_return {
            return Err(UnsupportedMethod(
                "inlined callee has no reachable return".to_owned(),
            ));
        }

        builder.switch_to_block(inline_done_block);
        let result_bits = builder.block_params(inline_done_block)[0];
        if let Some(rt) = ret_type {
            let vk = field_type_to_value_kind(&rt);
            push_value_by_kind(builder, stack, vk, result_bits)?;
        }
        return Ok(());
    }

    // 3. General call via per-site CallIc (direct register call_indirect on fast path!).
    let total_args = param_types.len() + usize::from(has_recv);
    let mut raw_args = vec![builder.ins().iconst(types::I64, 0); total_args];
    let mut ref_args = Vec::new();
    for (pos, ft) in param_types.iter().enumerate().rev() {
        let vk = field_type_to_value_kind(ft);
        let val = pop_value_by_kind(builder, stack, vk)?;
        let encoded = encode_stack_value_to_u64(builder, vk, val);
        if let Some(slot) = raw_args.get_mut(pos + usize::from(has_recv)) {
            *slot = encoded;
        }
        if vk == FastValueKind::Object {
            ref_args.push(val);
        }
    }
    let recv_val = if has_recv {
        let r = stack.pop_object(builder)?;
        if let Some(slot) = raw_args.first_mut() {
            *slot = r;
        }
        ref_args.push(r);
        Some(r)
    } else {
        None
    };

    let refs = stack_live_refs(stack);
    let ic_ptr = emit.next_call_ic(builder, CallIc::UNRESOLVED)?;

    let done_block = builder.create_block();
    builder.append_block_param(done_block, types::I64);

    // Tier 2 inline 128-bit SIMD fast path for hot `jdk/incubator/vector/*Vector` calls,
    // falling back cleanly to normal `CallIc` dispatch on any guard miss.
    if crate::fast::simd::supports_simd_128(emit.isa)
        && let Some(vec_op) = crate::fast::simd::classify_vector_inline_op(
            emit.constant_pool,
            target,
            emit.isa.has_native_fma(),
        )
    {
        let call_ic_fallback = builder.create_block();
        builder.set_cold_block(call_ic_fallback);
        crate::fast::simd::emit_vector_inline_fast_path(
            builder,
            emit.isa,
            &emit.heap,
            emit.ctx_ptr,
            vec_op,
            &raw_args,
            call_ic_fallback,
            done_block,
        );
        builder.switch_to_block(call_ic_fallback);
    }

    // Spill live refs + call ref arguments ONCE before calling (covers both direct & slow paths!).
    emit.shadow.spill(builder, locals, &refs, &ref_args, bci)?;

    let state = builder
        .ins()
        .atomic_load(types::I32, MemFlagsData::trusted(), ic_ptr);

    let direct_block = builder.create_block();
    let mono_block = builder.create_block();
    let slow_block = builder.create_block();
    builder.set_cold_block(slow_block);

    if has_recv {
        // Null-check receiver before direct/monomorphic/noop dispatch (JVMS NPE semantics).
        let recv = recv_val.ok_or_else(|| InternalError("missing call receiver".to_owned()))?;
        let is_direct =
            builder
                .ins()
                .icmp_imm_s(IntCC::Equal, state, i64::from(CallIc::DIRECT_FAST));
        let check_mono = builder.create_block();
        builder
            .ins()
            .brif(is_direct, direct_block, &[], check_mono, &[]);

        builder.switch_to_block(check_mono);
        let is_mono =
            builder
                .ins()
                .icmp_imm_s(IntCC::Equal, state, i64::from(CallIc::MONOMORPHIC_FAST));
        let check_noop = builder.create_block();
        builder
            .ins()
            .brif(is_mono, mono_block, &[], check_noop, &[]);

        builder.switch_to_block(check_noop);
        let is_noop = builder
            .ins()
            .icmp_imm_s(IntCC::Equal, state, i64::from(CallIc::NOOP_INIT));
        let noop_block = builder.create_block();
        builder
            .ins()
            .brif(is_noop, noop_block, &[], slow_block, &[]);

        builder.switch_to_block(noop_block);
        emit.emit_null_check(builder, locals, &refs, recv, bci)?;
        let zero = builder.ins().iconst(types::I64, 0);
        builder.ins().jump(done_block, &[BlockArg::Value(zero)]);

        builder.switch_to_block(mono_block);
        emit.emit_null_check(builder, locals, &refs, recv, bci)?;
        let actual_tid = builder.ins().load(
            types::I32,
            MemFlagsData::trusted(),
            recv,
            emit.heap.type_id_offset as i32,
        );
        let expected_tid = builder.ins().load(
            types::I32,
            MemFlagsData::trusted(),
            ic_ptr,
            CallIc::EXPECTED_TYPE_ID_OFFSET,
        );
        let tid_ok = builder.ins().icmp(IntCC::Equal, actual_tid, expected_tid);
        let mono_call = builder.create_block();
        builder.ins().brif(tid_ok, mono_call, &[], slow_block, &[]);
        builder.switch_to_block(mono_call);
        let fn_ptr = builder.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            ic_ptr,
            CallIc::FN_PTR_OFFSET,
        );
        let ret = emit_direct_call_indirect(emit, builder, fn_ptr, &raw_args)?;
        emit.emit_pending_exception_check(builder, bci);
        builder.ins().jump(done_block, &[BlockArg::Value(ret)]);

        builder.switch_to_block(direct_block);
        emit.emit_null_check(builder, locals, &refs, recv, bci)?;
    } else {
        let is_direct =
            builder
                .ins()
                .icmp_imm_s(IntCC::Equal, state, i64::from(CallIc::DIRECT_FAST));
        builder
            .ins()
            .brif(is_direct, direct_block, &[], slow_block, &[]);

        builder.switch_to_block(direct_block);
    }
    let fn_ptr = builder.ins().load(
        types::I64,
        MemFlagsData::trusted(),
        ic_ptr,
        CallIc::FN_PTR_OFFSET,
    );
    let ret = emit_direct_call_indirect(emit, builder, fn_ptr, &raw_args)?;
    emit.emit_pending_exception_check(builder, bci);
    builder.ins().jump(done_block, &[BlockArg::Value(ret)]);

    builder.switch_to_block(slow_block);
    let slow_ret = emit_slow_invoke(emit, builder, bci, target, ic_ptr, &raw_args);
    builder.ins().jump(done_block, &[BlockArg::Value(slow_ret)]);

    builder.switch_to_block(done_block);
    let result_bits = builder.block_params(done_block)[0];
    if let Some(rt) = ret_type {
        let vk = field_type_to_value_kind(&rt);
        push_value_by_kind(builder, stack, vk, result_bits)?;
    }
    Ok(())
}

fn emit_inlined_callee<'a>(
    isa: &'a dyn TargetIsa,
    heap: FlatHeapAbi,
    helpers: &'a FastHelpers,
    parent_shadow: &ShadowState,
    ctx_ptr: Value,
    ic_table_ptr: Value,
    safepoint_flag_ptr: Value,
    satb_active_ptr: Value,
    card_table_bias: Value,
    arena_base: Value,
    arena_len: Value,
    epilogue_block: Block,
    inline_done_block: Block,
    call_args_slot: Option<StackSlot>,
    direct_sigs: [SigRef; MAX_REG_ARGS + 2],
    pending_dispatches: &'a mut Vec<PendingExceptionDispatch>,
    throw_policy: ThrowPolicy<'a>,
    ic_table: &'a FastIcTable,
    child_scope_id: usize,
    child_inline_frame_id: u32,
    cursors: &'a mut IcCursors,
    inliner: &'a dyn InlineProvider,
    inline_plan: &'a AHashMap<(usize, usize), (usize, u32)>,
    builder: &mut FunctionBuilder<'_>,
    callee_cf: &'a ClassFile<'a>,
    callee_method: &Method,
    callee_class_ptr: usize,
    typed_args: &[(StackType, Value)],
    caller_live_roots: Vec<Value>,
) -> Result<bool> {
    let Some((max_stack, instructions, exception_table)) =
        callee_method.attributes.iter().find_map(|attr| {
            if let Attribute::Code {
                max_stack,
                code,
                exception_table,
                ..
            } = attr
            {
                Some((*max_stack, code, exception_table))
            } else {
                None
            }
        })
    else {
        return Err(InternalError(
            "Inlined callee missing Code attribute".to_owned(),
        ));
    };

    let callee_pool = &callee_cf.constant_pool;
    let (callee_entry, callee_blocks, callee_ref_params) =
        control_flow_graph::get_blocks(builder, callee_pool, instructions, exception_table)?;
    let ref_param_set: AHashSet<Value> = callee_ref_params.iter().copied().collect();
    let callee_block_stack_params: AHashMap<usize, Vec<(Type, bool)>> = callee_blocks
        .iter()
        .map(|(&pc, &blk)| {
            let params = builder
                .block_params(blk)
                .iter()
                .map(|&v| (builder.func.dfg.value_type(v), ref_param_set.contains(&v)))
                .collect();
            (pc, params)
        })
        .collect();

    builder.ins().jump(callee_entry, &[]);
    builder.switch_to_block(callee_entry);

    let mut callee_locals = LocalVariables::new();
    let mut local_idx = 0usize;
    for &(kind, val) in typed_args {
        let var = callee_locals.declare(builder, local_idx, kind);
        builder.def_var(var, val);
        local_idx += if kind.is_category_two() { 2 } else { 1 };
    }
    for ins in instructions {
        if let Some((index, ft)) = ins.local_type()? {
            callee_locals.declare(builder, index, field_type_to_stack_type(&ft));
        }
    }

    let callee_ref_indices = callee_locals.reference_indices();
    let callee_liveness =
        ReferenceLiveness::new(instructions, exception_table, callee_ref_indices)?;
    let callee_shadow = ShadowState {
        liveness: callee_liveness,
        frame_slot: parent_shadow.frame_slot,
        roots_slot: parent_shadow.roots_slot,
        capacity: parent_shadow.capacity,
        inherited_roots: caller_live_roots,
        inline_frame_id: child_inline_frame_id,
    };

    let ptr_type = builder.func.dfg.value_type(ctx_ptr);
    let callee_class_ptr_val = builder.ins().iconst(ptr_type, callee_class_ptr as i64);
    let callee_method_name = callee_pool
        .try_get_utf8(callee_method.name_index)?
        .to_str_lossy();
    let callee_descriptor = callee_pool.try_get_utf8(callee_method.descriptor_index)?;
    let (_, callee_ret_type) = FieldType::parse_method_descriptor(callee_descriptor)?;
    let callee_return_base_type = match callee_ret_type {
        Some(FieldType::Base(bt)) => Some(bt),
        _ => None,
    };
    let callee_method_kind_flags: i32 = match callee_method_name.as_ref() {
        "<init>" => 1 << 30,
        "<clinit>" => 1 << 29,
        _ => 0,
    };

    let block_zero = *callee_blocks.get(&0).ok_or(InvalidBlockAddress(0))?;
    builder.ins().jump(block_zero, &[]);
    builder.switch_to_block(block_zero);

    let mut callee_stack = OperandStack::with_capacity(max_stack);
    callee_stack.mark_references(callee_ref_params);

    let mut child_emit = EmitCtx {
        isa,
        heap,
        constant_pool: callee_pool,
        exception_table,
        helpers,
        shadow: &callee_shadow,
        ctx_ptr,
        class_ptr: callee_class_ptr_val,
        declaring_class_ptr: callee_class_ptr,
        ic_table_ptr,
        safepoint_flag_ptr,
        satb_active_ptr,
        card_table_bias,
        arena_base,
        arena_len,
        epilogue_block,
        return_block: inline_done_block,
        return_emitted: false,
        call_args_slot,
        direct_sigs,
        pending_dispatches,
        throw_policy,
        ic_table,
        method_kind_flags: callee_method_kind_flags,
        return_base_type: callee_return_base_type,
        scope_id: child_scope_id,
        cursors,
        inliner,
        inline_plan,
    };

    emit_bytecode_loop(
        &mut child_emit,
        builder,
        &callee_blocks,
        &callee_block_stack_params,
        &callee_locals,
        &mut callee_stack,
        instructions,
    )?;

    Ok(child_emit.return_emitted)
}

fn emit_direct_call_indirect(
    emit: &EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    fn_ptr: Value,
    raw_args: &[Value],
) -> Result<Value> {
    if raw_args.len() <= MAX_REG_ARGS {
        let sig = *emit
            .direct_sigs
            .get(raw_args.len())
            .ok_or_else(|| InternalError("invalid register arity".to_owned()))?;
        let mut call_args = Vec::with_capacity(raw_args.len() + 1);
        call_args.push(emit.ctx_ptr);
        call_args.extend_from_slice(raw_args);
        let call = builder.ins().call_indirect(sig, fn_ptr, &call_args);
        Ok(builder.inst_results(call)[0])
    } else {
        let slot = emit
            .call_args_slot
            .ok_or_else(|| InternalError("missing wide call args slot".to_owned()))?;
        for (i, &arg) in raw_args.iter().enumerate() {
            builder
                .ins()
                .stack_store(types::I64, arg, slot, (i * 8) as i32);
        }
        let ptr_type = builder.func.dfg.value_type(emit.ctx_ptr);
        let args_ptr = builder.ins().stack_addr(ptr_type, slot, 0);
        let sig = emit.direct_sigs[MAX_REG_ARGS + 1];
        let call = builder
            .ins()
            .call_indirect(sig, fn_ptr, &[emit.ctx_ptr, args_ptr]);
        Ok(builder.inst_results(call)[0])
    }
}

fn emit_int_div_rem(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    is_rem: bool,
) -> Result<()> {
    let rhs = stack.pop_int(builder)?;
    let lhs = stack.pop_int(builder)?;
    let refs = stack_live_refs(stack);

    let nz_block = builder.create_block();
    let zero_block = builder.create_block();
    builder.set_cold_block(zero_block);
    builder.ins().brif(rhs, nz_block, &[], zero_block, &[]);

    builder.switch_to_block(zero_block);
    emit.shadow.spill(builder, locals, &refs, &[], bci)?;
    let bci_v = builder.ins().iconst(types::I32, bci as i64);
    builder
        .ins()
        .call(emit.helpers.throw_arith, &[emit.ctx_ptr, bci_v]);
    emit.jump_to_throw(builder, bci);

    builder.switch_to_block(nz_block);
    let is_min = builder
        .ins()
        .icmp_imm_s(IntCC::Equal, lhs, i64::from(i32::MIN));
    let is_m1 = builder.ins().icmp_imm_s(IntCC::Equal, rhs, -1);
    let is_ovf = builder.ins().band(is_min, is_m1);
    let ovf_block = builder.create_block();
    let normal_block = builder.create_block();
    let done_block = builder.create_block();
    builder.append_block_param(done_block, types::I32);
    builder
        .ins()
        .brif(is_ovf, ovf_block, &[], normal_block, &[]);

    builder.switch_to_block(ovf_block);
    let ovf_res = if is_rem {
        builder.ins().iconst(types::I32, 0)
    } else {
        builder.ins().iconst(types::I32, i64::from(i32::MIN))
    };
    builder.ins().jump(done_block, &[BlockArg::Value(ovf_res)]);

    builder.switch_to_block(normal_block);
    let norm_res = if is_rem {
        builder.ins().srem(lhs, rhs)
    } else {
        builder.ins().sdiv(lhs, rhs)
    };
    builder.ins().jump(done_block, &[BlockArg::Value(norm_res)]);

    builder.switch_to_block(done_block);
    let quot = builder.block_params(done_block)[0];
    stack.push_int(builder, quot)
}

fn emit_long_div_rem(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    is_rem: bool,
) -> Result<()> {
    let rhs = stack.pop_long(builder)?;
    let lhs = stack.pop_long(builder)?;
    let refs = stack_live_refs(stack);

    let nz_block = builder.create_block();
    let zero_block = builder.create_block();
    builder.set_cold_block(zero_block);
    builder.ins().brif(rhs, nz_block, &[], zero_block, &[]);

    builder.switch_to_block(zero_block);
    emit.shadow.spill(builder, locals, &refs, &[], bci)?;
    let bci_v = builder.ins().iconst(types::I32, bci as i64);
    builder
        .ins()
        .call(emit.helpers.throw_arith, &[emit.ctx_ptr, bci_v]);
    emit.jump_to_throw(builder, bci);

    builder.switch_to_block(nz_block);
    let min_v = builder.ins().iconst(types::I64, i64::MIN);
    let is_min = builder.ins().icmp(IntCC::Equal, lhs, min_v);
    let is_m1 = builder.ins().icmp_imm_s(IntCC::Equal, rhs, -1);
    let is_ovf = builder.ins().band(is_min, is_m1);
    let ovf_block = builder.create_block();
    let normal_block = builder.create_block();
    let done_block = builder.create_block();
    builder.append_block_param(done_block, types::I64);
    builder
        .ins()
        .brif(is_ovf, ovf_block, &[], normal_block, &[]);

    builder.switch_to_block(ovf_block);
    let ovf_res = if is_rem {
        builder.ins().iconst(types::I64, 0)
    } else {
        min_v
    };
    builder.ins().jump(done_block, &[BlockArg::Value(ovf_res)]);

    builder.switch_to_block(normal_block);
    let norm_res = if is_rem {
        builder.ins().srem(lhs, rhs)
    } else {
        builder.ins().sdiv(lhs, rhs)
    };
    builder.ins().jump(done_block, &[BlockArg::Value(norm_res)]);

    builder.switch_to_block(done_block);
    let quot = builder.block_params(done_block)[0];
    stack.push_long(builder, quot)
}

fn pop_field_value(
    builder: &FunctionBuilder<'_>,
    stack: &mut OperandStack,
    kind: FieldKind,
) -> Result<Value> {
    match kind {
        FieldKind::Int => stack.pop_int(builder),
        FieldKind::Long => stack.pop_long(builder),
        FieldKind::Float => stack.pop_float(builder),
        FieldKind::Double => stack.pop_double(builder),
        FieldKind::Object => stack.pop_object(builder),
    }
}

fn push_field_bits(
    builder: &mut FunctionBuilder<'_>,
    stack: &mut OperandStack,
    kind: FieldKind,
    bits: Value,
) -> Result<()> {
    let v = kind.value(builder, bits);
    match kind {
        FieldKind::Int => stack.push_int(builder, v),
        FieldKind::Long => stack.push_long(builder, v),
        FieldKind::Float => stack.push_float(builder, v),
        FieldKind::Double => stack.push_double(builder, v),
        FieldKind::Object => stack.push_object(builder, v),
    }
}

fn pop_value_by_kind(
    builder: &FunctionBuilder<'_>,
    stack: &mut OperandStack,
    kind: FastValueKind,
) -> Result<Value> {
    match kind {
        FastValueKind::Int => stack.pop_int(builder),
        FastValueKind::Long => stack.pop_long(builder),
        FastValueKind::Float => stack.pop_float(builder),
        FastValueKind::Double => stack.pop_double(builder),
        FastValueKind::Object => stack.pop_object(builder),
        FastValueKind::Void => Err(InternalError("cannot pop Void value".to_owned())),
    }
}

fn push_value_by_kind(
    builder: &mut FunctionBuilder<'_>,
    stack: &mut OperandStack,
    kind: FastValueKind,
    bits: Value,
) -> Result<()> {
    match kind {
        FastValueKind::Void => Ok(()),
        FastValueKind::Int => {
            let v = builder.ins().ireduce(types::I32, bits);
            stack.push_int(builder, v)
        }
        FastValueKind::Long => stack.push_long(builder, bits),
        FastValueKind::Float => {
            let i = builder.ins().ireduce(types::I32, bits);
            let f = builder.ins().bitcast(types::F32, MemFlagsData::new(), i);
            stack.push_float(builder, f)
        }
        FastValueKind::Double => {
            let d = builder.ins().bitcast(types::F64, MemFlagsData::new(), bits);
            stack.push_double(builder, d)
        }
        FastValueKind::Object => stack.push_object(builder, bits),
    }
}
