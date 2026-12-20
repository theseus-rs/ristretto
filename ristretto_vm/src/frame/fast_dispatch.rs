//! Register-resident, zero-refcount synchronous bytecode interpreter operating on compact
//! 8-byte [`FastOp`] streams with in-loop calls, returns, lock-free statics, and fast monitors.

use super::{
    BatchExit, CallParameters, ExecutionResult, Frame, FrameState, INSTRUCTION_BATCH_SIZE,
    IntrinsicBinding, MethodCall,
};
use crate::Error::{
    InternalError, InvalidLocalVariable, InvalidLocalVariableIndex, InvalidOperand,
    InvalidProgramCounter, InvalidStackValue, OperandStackOverflow, OperandStackUnderflow,
};
use crate::JavaError::{
    ArithmeticException, ArrayIndexOutOfBoundsException, NegativeArraySizeException,
    NullPointerException,
};
use crate::flat_fast;
use crate::instruction::{athrow, goto_w, jsr, jsr_w, ldc, ldc_w, ldc2_w, ret_w};
use crate::intrinsic_methods::{BoundIntrinsic, IntrinsicMethod, SyncIntrinsicMethod};
use crate::local_variables::FrameValue;
use crate::method_ref_cache::{InvokeKind, ReceiverTarget, ResolvedMethodRef, SpecialTarget};
use crate::thread::{ClassRefBundle, InstructionBudget, JavaStack};
use crate::{Result, Thread, VM};
use ristretto_classfile::attributes::{ArrayType, Instruction};
use ristretto_classfile::{BaseType, MethodAccessFlags};
use ristretto_classloader::gc_object::{flat_array_alloc_size, primitive_array_type_info};
use ristretto_classloader::{
    AtomicPrimitiveElement, Class, FAST_INVALID_TARGET, FastArrayAccess, FastCode, FastOp,
    FastOpcode, FastRefStore, GcObject, Method, Value,
};
use ristretto_gc::{
    GarbageCollector, HeapRef, TYPE_ID_CHAR_ARRAY, TYPE_ID_DOUBLE_ARRAY, TYPE_ID_FLOAT_ARRAY,
    TYPE_ID_INT_ARRAY, TYPE_ID_LONG_ARRAY, TYPE_ID_SHORT_ARRAY,
};
use std::cmp::Ordering as CmpOrdering;
use std::sync::{Arc, OnceLock};

/// Configuration flags invariant across an entire synchronous interpreter batch.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FastDispatchConfig {
    pub(crate) allow_inline_calls: bool,
    pub(crate) allow_inline_intrinsics: bool,
    pub(crate) finalization_enabled: bool,
}

/// Control-flow exit returned from [`run_fast_sync_loop`] to `Thread::run_sync_interpreter`.
#[derive(Debug)]
pub(crate) enum FastSyncLoopExit {
    /// Batch completed normally or stopped for a pending safepoint / thread-control event.
    Continue,
    /// Root frame of `Thread::execute` completed synchronously.
    Completed(Option<Value>),
    /// Execute a synchronous intrinsic without leasing or pinning `ActiveFrame`.
    InlineSyncIntrinsic {
        func: SyncIntrinsicMethod,
        params: crate::Parameters,
        has_return_type: bool,
        class: Arc<Class>,
        method: Arc<Method>,
    },
    /// Yield to async interpreter / slow boundary.
    Boundary(BatchExit),
    /// Fatal VM error (such as `InvalidProgramCounter`) propagating directly as `Err`.
    Fatal(crate::Error),
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum InlineTargetKind {
    Static,
    Special,
    VirtualPrivate,
    ReceiverSlot(u8),
}

enum OpsExit {
    SliceDone,
    ColdOp(FastOp),
    InlineCall {
        cp_idx: u16,
        invoke_kind: InvokeKind,
        target: InlineTargetKind,
        arg_count: usize,
        has_return_type: bool,
    },
    InlineReturn(Option<FrameValue>),
    InlineSyncIntrinsic {
        func: SyncIntrinsicMethod,
        arg_count: usize,
        has_return_type: bool,
        class: Arc<Class>,
        method: Arc<Method>,
    },
    SlowCall(MethodCall),
    Async(Instruction),
    Fault(crate::Error),
    Fatal(crate::Error),
}

struct OpsOutcome {
    exit: OpsExit,
    cursor: usize,
    sp: usize,
    steps: usize,
}

/// Read-only per-frame execution context passed as a single pointer into [`execute_fast_ops`]
/// so hot loop registers (`ops`, `locals`, `stack`, `cursor`, `sp`, `steps`) stay in CPU registers.
struct FastExecCtx<'a> {
    thread: &'a Thread,
    vm: &'a VM,
    gc: &'a Arc<GarbageCollector>,
    frame: &'a Frame,
    fast_code: &'a FastCode,
    refs: &'a ClassRefBundle,
    cfg: FastDispatchConfig,
}

#[cold]
#[inline(never)]
fn invalid_operand_error(
    expected: &str,
    actual: FrameValue,
    gc: &Arc<GarbageCollector>,
) -> crate::Error {
    InvalidOperand {
        expected: expected.to_owned(),
        actual: actual.format_for_error(Some(gc), None),
    }
}

#[cold]
#[inline(never)]
fn invalid_local_error(
    expected: &str,
    actual: FrameValue,
    gc: &Arc<GarbageCollector>,
) -> crate::Error {
    InvalidLocalVariable {
        expected: expected.to_owned(),
        actual: actual.format_for_error(Some(gc), None),
    }
}

#[cold]
#[inline(never)]
fn invalid_array_type_error(
    expected: &str,
    href: HeapRef,
    gc: &Arc<GarbageCollector>,
) -> crate::Error {
    let actual = GcObject::from_heap_ref_rooted(gc, href)
        .map_or_else(|| "<managed>".to_owned(), |o| o.to_string());
    InvalidStackValue {
        expected: expected.to_owned(),
        actual,
    }
}

#[cold]
#[inline(never)]
fn fault_local_load(
    locals: &[FrameValue],
    idx: usize,
    expected: &str,
    gc: &Arc<GarbageCollector>,
) -> OpsExit {
    match locals.get(idx) {
        Some(&actual) => OpsExit::Fault(invalid_local_error(expected, actual, gc)),
        None => OpsExit::Fault(InvalidLocalVariableIndex(idx)),
    }
}

#[cold]
#[inline(never)]
fn fault_pop_type(
    stack: &[FrameValue],
    idx: usize,
    expected: &str,
    gc: &Arc<GarbageCollector>,
) -> OpsExit {
    match stack.get(idx) {
        Some(&actual) => OpsExit::Fault(invalid_operand_error(expected, actual, gc)),
        None => OpsExit::Fault(OperandStackUnderflow),
    }
}

#[cold]
#[inline(never)]
fn fault_binary_type(
    sp: &mut usize,
    base: usize,
    a: &FrameValue,
    b: &FrameValue,
    expected: &str,
    is_expected: fn(&FrameValue) -> bool,
    gc: &Arc<GarbageCollector>,
) -> OpsExit {
    if is_expected(b) {
        *sp = base;
        OpsExit::Fault(invalid_operand_error(expected, *a, gc))
    } else {
        *sp = base + 1;
        OpsExit::Fault(invalid_operand_error(expected, *b, gc))
    }
}

#[cold]
#[inline(never)]
fn fault_long_shift_type(
    sp: &mut usize,
    base: usize,
    a: &FrameValue,
    b: &FrameValue,
    gc: &Arc<GarbageCollector>,
) -> OpsExit {
    if matches!(b, FrameValue::Int(_)) {
        *sp = base;
        OpsExit::Fault(invalid_operand_error("long", *a, gc))
    } else {
        *sp = base + 1;
        OpsExit::Fault(invalid_operand_error("int", *b, gc))
    }
}

#[cold]
#[inline(never)]
fn fault_div_by_zero() -> OpsExit {
    OpsExit::Fault(ArithmeticException("/ by zero".to_owned()).into())
}

#[cold]
#[inline(never)]
fn fault_npe() -> OpsExit {
    OpsExit::Fault(NullPointerException(None).into())
}

#[cold]
#[inline(never)]
fn fault_aioob(index: i32, length: usize) -> OpsExit {
    OpsExit::Fault(ArrayIndexOutOfBoundsException { index, length }.into())
}

#[cold]
#[inline(never)]
fn fault_invalid_pc(frame: &Frame, cursor: usize) -> OpsExit {
    let pc = frame
        .method()
        .instruction_offset(cursor)
        .unwrap_or_else(|| frame.invalid_program_counter_raw());
    OpsExit::Fatal(InvalidProgramCounter(pc))
}

#[cold]
#[inline(never)]
fn fault_array_load_prim<T: AtomicPrimitiveElement>(
    sp: &mut usize,
    base: usize,
    arr_v: &FrameValue,
    idx_v: &FrameValue,
    type_id: u32,
    expected_array: &str,
    gc: &Arc<GarbageCollector>,
) -> OpsExit {
    let &FrameValue::Int(index) = idx_v else {
        *sp = base + 1;
        return OpsExit::Fault(invalid_operand_error("int", *idx_v, gc));
    };
    *sp = base;
    let &FrameValue::Object(href) = arr_v else {
        return OpsExit::Fault(invalid_operand_error("object", *arr_v, gc));
    };
    if href.is_null() {
        return fault_npe();
    }
    match flat_fast::read_prim_elem::<T>(href, type_id, index) {
        FastArrayAccess::OutOfBounds { index, length } => fault_aioob(index, length),
        FastArrayAccess::WrongType | FastArrayAccess::Ok(_) => {
            OpsExit::Fault(invalid_array_type_error(expected_array, href, gc))
        }
    }
}

#[cold]
#[inline(never)]
fn fault_array_load_byte(
    sp: &mut usize,
    base: usize,
    arr_v: &FrameValue,
    idx_v: &FrameValue,
    gc: &Arc<GarbageCollector>,
) -> OpsExit {
    let &FrameValue::Int(index) = idx_v else {
        *sp = base + 1;
        return OpsExit::Fault(invalid_operand_error("int", *idx_v, gc));
    };
    *sp = base;
    let &FrameValue::Object(href) = arr_v else {
        return OpsExit::Fault(invalid_operand_error("object", *arr_v, gc));
    };
    if href.is_null() {
        return fault_npe();
    }
    match flat_fast::read_byte_elem(href, index) {
        FastArrayAccess::OutOfBounds { index, length } => fault_aioob(index, length),
        FastArrayAccess::WrongType | FastArrayAccess::Ok(_) => {
            OpsExit::Fault(invalid_array_type_error("byte or boolean array", href, gc))
        }
    }
}

#[cold]
#[inline(never)]
fn fault_array_load_ref(
    sp: &mut usize,
    base: usize,
    arr_v: &FrameValue,
    idx_v: &FrameValue,
    gc: &Arc<GarbageCollector>,
) -> OpsExit {
    let &FrameValue::Int(index) = idx_v else {
        *sp = base + 1;
        return OpsExit::Fault(invalid_operand_error("int", *idx_v, gc));
    };
    *sp = base;
    let &FrameValue::Object(href) = arr_v else {
        return OpsExit::Fault(invalid_operand_error("object", *arr_v, gc));
    };
    if href.is_null() {
        return fault_npe();
    }
    match flat_fast::read_ref_elem(gc, href, index) {
        FastArrayAccess::OutOfBounds { index, length } => fault_aioob(index, length),
        FastArrayAccess::WrongType | FastArrayAccess::Ok(_) => {
            OpsExit::Fault(invalid_array_type_error("reference array", href, gc))
        }
    }
}

#[cold]
#[inline(never)]
#[expect(clippy::too_many_arguments)]
fn fault_array_store_prim<T: AtomicPrimitiveElement>(
    sp: &mut usize,
    base: usize,
    arr_v: &FrameValue,
    idx_v: &FrameValue,
    val_v: &FrameValue,
    expected_val: &str,
    is_val: fn(&FrameValue) -> bool,
    type_id: u32,
    expected_array: &str,
    gc: &Arc<GarbageCollector>,
) -> OpsExit {
    if !is_val(val_v) {
        *sp = base + 2;
        return OpsExit::Fault(invalid_operand_error(expected_val, *val_v, gc));
    }
    let &FrameValue::Int(index) = idx_v else {
        *sp = base + 1;
        return OpsExit::Fault(invalid_operand_error("int", *idx_v, gc));
    };
    *sp = base;
    let &FrameValue::Object(href) = arr_v else {
        return OpsExit::Fault(invalid_operand_error("object", *arr_v, gc));
    };
    if href.is_null() {
        return fault_npe();
    }
    match flat_fast::read_prim_elem::<T>(href, type_id, index) {
        FastArrayAccess::OutOfBounds { index, length } => fault_aioob(index, length),
        FastArrayAccess::WrongType | FastArrayAccess::Ok(_) => {
            OpsExit::Fault(invalid_array_type_error(expected_array, href, gc))
        }
    }
}

#[cold]
#[inline(never)]
fn fault_array_store_byte(
    sp: &mut usize,
    base: usize,
    arr_v: &FrameValue,
    idx_v: &FrameValue,
    val_v: &FrameValue,
    gc: &Arc<GarbageCollector>,
) -> OpsExit {
    if !matches!(val_v, FrameValue::Int(_)) {
        *sp = base + 2;
        return OpsExit::Fault(invalid_operand_error("int", *val_v, gc));
    }
    let &FrameValue::Int(index) = idx_v else {
        *sp = base + 1;
        return OpsExit::Fault(invalid_operand_error("int", *idx_v, gc));
    };
    *sp = base;
    let &FrameValue::Object(href) = arr_v else {
        return OpsExit::Fault(invalid_operand_error("object", *arr_v, gc));
    };
    if href.is_null() {
        return fault_npe();
    }
    match flat_fast::read_byte_elem(href, index) {
        FastArrayAccess::OutOfBounds { index, length } => fault_aioob(index, length),
        FastArrayAccess::WrongType | FastArrayAccess::Ok(_) => {
            OpsExit::Fault(invalid_array_type_error("byte or boolean array", href, gc))
        }
    }
}

#[cold]
#[inline(never)]
fn invalid_branch_target(frame: &Frame, cursor: usize) -> crate::Error {
    let code = frame.method().code();
    let pc = frame.method().instruction_offset(cursor).unwrap_or(0);
    let displacement = match code.get(cursor) {
        Some(
            Instruction::Ifeq(d)
            | Instruction::Ifne(d)
            | Instruction::Iflt(d)
            | Instruction::Ifge(d)
            | Instruction::Ifgt(d)
            | Instruction::Ifle(d)
            | Instruction::If_icmpeq(d)
            | Instruction::If_icmpne(d)
            | Instruction::If_icmplt(d)
            | Instruction::If_icmpge(d)
            | Instruction::If_icmpgt(d)
            | Instruction::If_icmple(d)
            | Instruction::If_acmpeq(d)
            | Instruction::If_acmpne(d)
            | Instruction::Goto(d)
            | Instruction::Ifnull(d)
            | Instruction::Ifnonnull(d),
        ) => i32::from(*d),
        Some(Instruction::Goto_w(d)) => *d,
        _ => return InvalidProgramCounter(pc),
    };
    match goto_w(pc, displacement) {
        Ok(byte_offset) => InvalidProgramCounter(byte_offset),
        Err(err) => err,
    }
}

#[cold]
#[inline(never)]
fn resolve_slow_tableswitch(frame: &Frame, cursor: usize, key: i32) -> Result<usize> {
    let Some(Instruction::Tableswitch(ts)) = frame.method().code().get(cursor) else {
        return Err(InternalError("Expected tableswitch instruction".to_owned()));
    };
    let pc = frame.method().instruction_offset(cursor).unwrap_or(0);
    let offset = if key < ts.low || key > ts.high {
        ts.default
    } else {
        let idx = usize::try_from(key - ts.low)?;
        *ts.offsets
            .get(idx)
            .ok_or_else(|| InternalError(format!("tableswitch offset index {idx} out of bounds")))?
    };
    let byte_offset = usize::try_from(i64::try_from(pc)? + i64::from(offset))?;
    frame
        .method()
        .instruction_index(byte_offset)
        .ok_or(InvalidProgramCounter(byte_offset))
}

#[cold]
#[inline(never)]
fn resolve_slow_lookupswitch(frame: &Frame, cursor: usize, key: i32) -> Result<usize> {
    let Some(Instruction::Lookupswitch(ls)) = frame.method().code().get(cursor) else {
        return Err(InternalError(
            "Expected lookupswitch instruction".to_owned(),
        ));
    };
    let pc = frame.method().instruction_offset(cursor).unwrap_or(0);
    let offset = ls.pairs.get(&key).copied().unwrap_or(ls.default);
    let byte_offset = usize::try_from(i64::try_from(pc)? + i64::from(offset))?;
    frame
        .method()
        .instruction_index(byte_offset)
        .ok_or(InvalidProgramCounter(byte_offset))
}

#[cold]
#[inline(never)]
fn execute_getfield_slow(
    resolved: &crate::field_ref_cache::ResolvedFieldRef,
    gc: &Arc<GarbageCollector>,
    href: HeapRef,
) -> Result<Value> {
    let obj = GcObject::from_heap_ref_rooted(gc, href).ok_or(NullPointerException(None))?;
    let object = obj.as_object_view()?;
    resolved.get(&object)
}

#[cold]
#[inline(never)]
fn execute_putfield_slow(
    resolved: &crate::field_ref_cache::ResolvedFieldRef,
    gc: &Arc<GarbageCollector>,
    href: HeapRef,
    value: FrameValue,
) -> Result<()> {
    let obj = GcObject::from_heap_ref_rooted(gc, href).ok_or(NullPointerException(None))?;
    let rooted_val = value.into_value(Some(gc), None);
    let mut object = obj.as_reference_mut()?;
    resolved.put(&mut object, rooted_val)
}

#[cold]
#[inline(never)]
fn execute_putstatic_slow(
    resolved: &crate::field_ref_cache::ResolvedFieldRef,
    gc: &Arc<GarbageCollector>,
    fv: FrameValue,
) -> Result<()> {
    let rooted = fv.into_value(Some(gc), None);
    resolved.put_static(rooted)
}

#[cold]
#[inline(never)]
fn build_non_inline_resolved_call(
    resolution: &ResolvedMethodRef,
    arg_count: usize,
    allow_inline_intrinsics: bool,
) -> OpsExit {
    if allow_inline_intrinsics
        && let Some(BoundIntrinsic::Builtin(IntrinsicMethod::Sync(func))) = resolution.intrinsic
        && !resolution.method.is_scoped_memory_access()
        && !resolution
            .method
            .access_flags()
            .contains(MethodAccessFlags::SYNCHRONIZED)
    {
        return OpsExit::InlineSyncIntrinsic {
            func,
            arg_count,
            has_return_type: resolution.has_return_type,
            class: resolution.declaring_class.clone(),
            method: resolution.method.clone(),
        };
    }
    OpsExit::SlowCall(MethodCall {
        intrinsic: IntrinsicBinding::Resolved(resolution.intrinsic),
        class: resolution.declaring_class.clone(),
        method: resolution.method.clone(),
        parameters: CallParameters::Stack(arg_count),
        has_return_type: resolution.has_return_type,
    })
}

#[cold]
#[inline(never)]
fn build_non_inline_special_call(
    target: &SpecialTarget,
    arg_count: usize,
    has_return_type: bool,
    allow_inline_intrinsics: bool,
) -> OpsExit {
    if allow_inline_intrinsics
        && let Some(BoundIntrinsic::Builtin(IntrinsicMethod::Sync(func))) = target.intrinsic
        && !target.method.is_scoped_memory_access()
        && !target
            .method
            .access_flags()
            .contains(MethodAccessFlags::SYNCHRONIZED)
    {
        return OpsExit::InlineSyncIntrinsic {
            func,
            arg_count,
            has_return_type,
            class: target.class.clone(),
            method: target.method.clone(),
        };
    }
    OpsExit::SlowCall(MethodCall {
        intrinsic: IntrinsicBinding::Resolved(target.intrinsic),
        class: target.class.clone(),
        method: target.method.clone(),
        parameters: CallParameters::Stack(arg_count),
        has_return_type,
    })
}

#[cold]
#[inline(never)]
fn build_non_inline_receiver_call(
    target: &ReceiverTarget,
    arg_count: usize,
    has_return_type: bool,
    allow_inline_intrinsics: bool,
) -> OpsExit {
    if allow_inline_intrinsics
        && let Some(BoundIntrinsic::Builtin(IntrinsicMethod::Sync(func))) = target.intrinsic
        && !target.method.is_scoped_memory_access()
        && !target
            .method
            .access_flags()
            .contains(MethodAccessFlags::SYNCHRONIZED)
    {
        return OpsExit::InlineSyncIntrinsic {
            func,
            arg_count,
            has_return_type,
            class: target.class.clone(),
            method: target.method.clone(),
        };
    }
    OpsExit::SlowCall(MethodCall {
        intrinsic: IntrinsicBinding::Resolved(target.intrinsic),
        class: target.class.clone(),
        method: target.method.clone(),
        parameters: CallParameters::Stack(arg_count),
        has_return_type,
    })
}

#[inline]
fn array_type_from_aux(aux: u8) -> (ArrayType, BaseType) {
    match aux {
        0 => (ArrayType::Boolean, BaseType::Boolean),
        1 => (ArrayType::Byte, BaseType::Byte),
        2 => (ArrayType::Char, BaseType::Char),
        3 => (ArrayType::Float, BaseType::Float),
        4 => (ArrayType::Double, BaseType::Double),
        5 => (ArrayType::Short, BaseType::Short),
        6 => (ArrayType::Int, BaseType::Int),
        _ => (ArrayType::Long, BaseType::Long),
    }
}

#[inline(never)]
fn exec_newarray(
    ctx: &FastExecCtx<'_>,
    stack_slots: &mut [FrameValue],
    sp: &mut usize,
    aux: u8,
) -> Option<OpsExit> {
    let (array_type, base_type) = array_type_from_aux(aux);
    let Some(top) = sp.checked_sub(1) else {
        return Some(OpsExit::Async(Instruction::Newarray(array_type)));
    };
    let Some(slot) = stack_slots.get_mut(top) else {
        return Some(OpsExit::Async(Instruction::Newarray(array_type)));
    };
    let &mut FrameValue::Int(count) = slot else {
        return Some(OpsExit::Async(Instruction::Newarray(array_type)));
    };
    if count < 0 {
        *sp = top;
        return Some(OpsExit::Fault(
            NegativeArraySizeException(count.to_string()).into(),
        ));
    }
    let (type_id, elem_size) = primitive_array_type_info(&base_type);
    if let Ok(len) = usize::try_from(count)
        && let Ok((total_size, hdr_aux)) = flat_array_alloc_size(len, elem_size)
        && total_size <= ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE
        && let Some(href) = ctx
            .gc
            .try_alloc_flat_fast_unrooted(total_size, type_id, hdr_aux, 0)
    {
        *slot = FrameValue::Object(href);
        return None;
    }
    Some(OpsExit::Async(Instruction::Newarray(array_type)))
}

#[inline(never)]
fn exec_anewarray(
    ctx: &FastExecCtx<'_>,
    stack_slots: &mut [FrameValue],
    sp: &mut usize,
    cp_idx: u16,
) -> Option<OpsExit> {
    let Some(entry) = ctx.refs.alloc_refs.get(cp_idx) else {
        return Some(OpsExit::Async(Instruction::Anewarray(cp_idx)));
    };
    let Some(&(type_id, _)) = entry.ref_array.get() else {
        return Some(OpsExit::Async(Instruction::Anewarray(cp_idx)));
    };
    let Some(top) = sp.checked_sub(1) else {
        return Some(OpsExit::Async(Instruction::Anewarray(cp_idx)));
    };
    let Some(slot) = stack_slots.get_mut(top) else {
        return Some(OpsExit::Async(Instruction::Anewarray(cp_idx)));
    };
    let &mut FrameValue::Int(count) = slot else {
        return Some(OpsExit::Async(Instruction::Anewarray(cp_idx)));
    };
    if count < 0 {
        *sp = top;
        return Some(OpsExit::Fault(
            NegativeArraySizeException(count.to_string()).into(),
        ));
    }
    if let Ok(len) = usize::try_from(count)
        && let Ok((total_size, hdr_aux)) = flat_array_alloc_size(len, size_of::<HeapRef>())
        && total_size <= ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE
        && let Some(href) = ctx
            .gc
            .try_alloc_flat_fast_unrooted(total_size, type_id, hdr_aux, 0)
    {
        *slot = FrameValue::Object(href);
        return None;
    }
    Some(OpsExit::Async(Instruction::Anewarray(cp_idx)))
}

#[inline(never)]
fn exec_checkcast(
    ctx: &FastExecCtx<'_>,
    stack_slots: &[FrameValue],
    sp: usize,
    cp_idx: u16,
) -> Option<OpsExit> {
    let Some(top) = sp.checked_sub(1) else {
        return Some(OpsExit::Async(Instruction::Checkcast(cp_idx)));
    };
    let Some(&FrameValue::Object(href)) = stack_slots.get(top) else {
        return Some(OpsExit::Async(Instruction::Checkcast(cp_idx)));
    };
    if href.is_null() {
        return None;
    }
    if let Some(entry) = ctx.refs.alloc_refs.get(cp_idx)
        && let Some(&check) = entry.type_check.get()
    {
        let matched = match check {
            flat_fast::CachedTypeCheck::AnyObject => true,
            flat_fast::CachedTypeCheck::PrimitiveArray(tid)
            | flat_fast::CachedTypeCheck::ExactClass { type_id: tid, .. } => {
                flat_fast::header_type_id(href) == tid
            }
        };
        if matched {
            return None;
        }
    }
    Some(OpsExit::Async(Instruction::Checkcast(cp_idx)))
}

#[inline(never)]
fn exec_instanceof(
    ctx: &FastExecCtx<'_>,
    stack_slots: &mut [FrameValue],
    sp: usize,
    cp_idx: u16,
) -> Option<OpsExit> {
    let Some(top) = sp.checked_sub(1) else {
        return Some(OpsExit::Async(Instruction::Instanceof(cp_idx)));
    };
    let Some(slot) = stack_slots.get_mut(top) else {
        return Some(OpsExit::Async(Instruction::Instanceof(cp_idx)));
    };
    let &mut FrameValue::Object(href) = slot else {
        return Some(OpsExit::Async(Instruction::Instanceof(cp_idx)));
    };
    if href.is_null() {
        *slot = FrameValue::Int(0);
        return None;
    }
    if let Some(entry) = ctx.refs.alloc_refs.get(cp_idx)
        && let Some(&check) = entry.type_check.get()
    {
        let flag = match check {
            flat_fast::CachedTypeCheck::AnyObject => Some(1),
            flat_fast::CachedTypeCheck::PrimitiveArray(tid) => {
                Some(i32::from(flat_fast::header_type_id(href) == tid))
            }
            flat_fast::CachedTypeCheck::ExactClass {
                type_id: tid,
                is_final_non_array,
            } => {
                if flat_fast::header_type_id(href) == tid {
                    Some(1)
                } else if is_final_non_array {
                    Some(0)
                } else {
                    None
                }
            }
        };
        if let Some(v) = flag {
            *slot = FrameValue::Int(v);
            return None;
        }
    }
    Some(OpsExit::Async(Instruction::Instanceof(cp_idx)))
}

#[cold]
#[inline(never)]
#[expect(
    clippy::cast_possible_truncation,
    reason = "jsr operand is a 16-bit displacement when op.aux == 3"
)]
fn exec_cold_op(
    frame: &Frame,
    state: &mut FrameState,
    cursor: usize,
    op: FastOp,
) -> Result<Option<Instruction>> {
    match op.op {
        FastOpcode::LdcSlow => {
            let r = if let Ok(idx8) = u8::try_from(op.u16_arg) {
                ldc(frame, &mut state.stack, idx8)
            } else {
                ldc_w(frame, &mut state.stack, op.u16_arg)
            };
            match r {
                Ok(super::InstructionResult::Sync(ExecutionResult::Continue)) => {
                    frame.set_instruction_index(cursor + 1);
                    Ok(None)
                }
                Ok(super::InstructionResult::Sync(ExecutionResult::ContinueAtInstruction(
                    next,
                ))) => {
                    frame.set_instruction_index(next);
                    Ok(None)
                }
                Ok(super::InstructionResult::Async(inst)) => Ok(Some(inst)),
                Ok(super::InstructionResult::Sync(other)) => {
                    Err(InternalError(format!("Unexpected ldc result: {other:?}")))
                }
                Err(err) => Err(err),
            }
        }
        FastOpcode::Ldc2Slow => match ldc2_w(frame, &mut state.stack, op.u16_arg) {
            Ok(super::InstructionResult::Sync(_)) => {
                frame.set_instruction_index(cursor + 1);
                Ok(None)
            }
            Ok(super::InstructionResult::Async(inst)) => Ok(Some(inst)),
            Err(err) => Err(err),
        },
        FastOpcode::DupX2 => crate::instruction::dup_x2(&mut state.stack).map(|()| {
            frame.set_instruction_index(cursor + 1);
            None
        }),
        FastOpcode::Dup2 => crate::instruction::dup2(&mut state.stack).map(|()| {
            frame.set_instruction_index(cursor + 1);
            None
        }),
        FastOpcode::Dup2X1 => crate::instruction::dup2_x1(&mut state.stack).map(|()| {
            frame.set_instruction_index(cursor + 1);
            None
        }),
        FastOpcode::Dup2X2 => crate::instruction::dup2_x2(&mut state.stack).map(|()| {
            frame.set_instruction_index(cursor + 1);
            None
        }),
        FastOpcode::Jsr => {
            let pc = frame.method().instruction_offset(cursor).unwrap_or(0);
            let byte_target = if op.aux == 3 {
                jsr(&mut state.stack, pc, op.imm as i16)
            } else {
                jsr_w(&mut state.stack, pc, op.imm)
            };
            byte_target
                .and_then(|b| {
                    frame
                        .method()
                        .instruction_index(b)
                        .ok_or(InvalidProgramCounter(b))
                })
                .map(|next| {
                    frame.set_instruction_index(next);
                    None
                })
        }
        FastOpcode::Ret => ret_w(&state.locals, op.u16_arg)
            .and_then(|b| {
                frame
                    .method()
                    .instruction_index(b)
                    .ok_or(InvalidProgramCounter(b))
            })
            .map(|next| {
                frame.set_instruction_index(next);
                None
            }),
        FastOpcode::Athrow => athrow(&mut state.stack).map(|()| {
            frame.set_instruction_index(cursor + 1);
            None
        }),
        _ => Err(InternalError(format!(
            "Unexpected cold opcode: {:?}",
            op.op
        ))),
    }
}

#[inline]
const fn is_int(v: &FrameValue) -> bool {
    matches!(v, FrameValue::Int(_))
}
#[inline]
const fn is_long(v: &FrameValue) -> bool {
    matches!(v, FrameValue::Long(_))
}
#[inline]
const fn is_float(v: &FrameValue) -> bool {
    matches!(v, FrameValue::Float(_))
}
#[inline]
const fn is_double(v: &FrameValue) -> bool {
    matches!(v, FrameValue::Double(_))
}
#[inline]
const fn is_object(v: &FrameValue) -> bool {
    matches!(v, FrameValue::Object(_))
}

/// Dedicated register-resident inner bytecode dispatch loop.
///
/// Kept isolated from frame push/pop/budget accounting so `ops`, `locals_slots`, `stack_slots`,
/// `cursor`, `sp`, and `steps` remain live in CPU registers without spilling across hot opcodes.
#[expect(
    clippy::too_many_lines,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::float_cmp,
    reason = "Tight single-loop JVM bytecode dispatch with register-resident cursor/sp/steps"
)]
#[inline(never)]
fn execute_fast_ops(
    ops: &[FastOp],
    locals_slots: &mut [FrameValue],
    stack_slots: &mut [FrameValue],
    mut cursor: usize,
    mut sp: usize,
    mut steps: usize,
    ctx: &FastExecCtx<'_>,
) -> OpsOutcome {
    let exit = loop {
        if steps == 0 {
            break OpsExit::SliceDone;
        }
        let Some(&op) = ops.get(cursor) else {
            break fault_invalid_pc(ctx.frame, cursor);
        };
        steps -= 1;

        match op.op {
            FastOpcode::Nop => {
                cursor += 1;
            }
            FastOpcode::AconstNull => {
                let Some(slot) = stack_slots.get_mut(sp) else {
                    break OpsExit::Fault(OperandStackOverflow);
                };
                *slot = FrameValue::Object(HeapRef::NULL);
                sp += 1;
                cursor += 1;
            }
            FastOpcode::PushInt => {
                let Some(slot) = stack_slots.get_mut(sp) else {
                    break OpsExit::Fault(OperandStackOverflow);
                };
                *slot = FrameValue::Int(op.imm);
                sp += 1;
                cursor += 1;
            }
            FastOpcode::PushFloat => {
                let Some(slot) = stack_slots.get_mut(sp) else {
                    break OpsExit::Fault(OperandStackOverflow);
                };
                *slot = FrameValue::Float(f32::from_bits(op.imm as u32));
                sp += 1;
                cursor += 1;
            }
            FastOpcode::PushLong => {
                let Some(&bits) = ctx.fast_code.consts64.get(usize::from(op.u16_arg)) else {
                    break OpsExit::Fault(InternalError("Invalid long constant slot".to_owned()));
                };
                let Some(slot) = stack_slots.get_mut(sp) else {
                    break OpsExit::Fault(OperandStackOverflow);
                };
                *slot = FrameValue::Long(bits as i64);
                sp += 1;
                cursor += 1;
            }
            FastOpcode::PushDouble => {
                let Some(&bits) = ctx.fast_code.consts64.get(usize::from(op.u16_arg)) else {
                    break OpsExit::Fault(InternalError("Invalid double constant slot".to_owned()));
                };
                let Some(slot) = stack_slots.get_mut(sp) else {
                    break OpsExit::Fault(OperandStackOverflow);
                };
                *slot = FrameValue::Double(f64::from_bits(bits));
                sp += 1;
                cursor += 1;
            }
            FastOpcode::LdcSlow
            | FastOpcode::Ldc2Slow
            | FastOpcode::DupX2
            | FastOpcode::Dup2
            | FastOpcode::Dup2X1
            | FastOpcode::Dup2X2
            | FastOpcode::Jsr
            | FastOpcode::Ret
            | FastOpcode::Athrow => {
                break OpsExit::ColdOp(op);
            }
            FastOpcode::Iload => {
                let idx = usize::from(op.u16_arg);
                if let Some(&FrameValue::Int(v)) = locals_slots.get(idx) {
                    let Some(slot) = stack_slots.get_mut(sp) else {
                        break OpsExit::Fault(OperandStackOverflow);
                    };
                    *slot = FrameValue::Int(v);
                    sp += 1;
                    cursor += 1;
                } else {
                    break fault_local_load(locals_slots, idx, "int", ctx.gc);
                }
            }
            FastOpcode::Lload => {
                let idx = usize::from(op.u16_arg);
                if let Some(&FrameValue::Long(v)) = locals_slots.get(idx) {
                    let Some(slot) = stack_slots.get_mut(sp) else {
                        break OpsExit::Fault(OperandStackOverflow);
                    };
                    *slot = FrameValue::Long(v);
                    sp += 1;
                    cursor += 1;
                } else {
                    break fault_local_load(locals_slots, idx, "long", ctx.gc);
                }
            }
            FastOpcode::Fload => {
                let idx = usize::from(op.u16_arg);
                if let Some(&FrameValue::Float(v)) = locals_slots.get(idx) {
                    let Some(slot) = stack_slots.get_mut(sp) else {
                        break OpsExit::Fault(OperandStackOverflow);
                    };
                    *slot = FrameValue::Float(v);
                    sp += 1;
                    cursor += 1;
                } else {
                    break fault_local_load(locals_slots, idx, "float", ctx.gc);
                }
            }
            FastOpcode::Dload => {
                let idx = usize::from(op.u16_arg);
                if let Some(&FrameValue::Double(v)) = locals_slots.get(idx) {
                    let Some(slot) = stack_slots.get_mut(sp) else {
                        break OpsExit::Fault(OperandStackOverflow);
                    };
                    *slot = FrameValue::Double(v);
                    sp += 1;
                    cursor += 1;
                } else {
                    break fault_local_load(locals_slots, idx, "double", ctx.gc);
                }
            }
            FastOpcode::Aload => {
                let idx = usize::from(op.u16_arg);
                if let Some(&FrameValue::Object(href)) = locals_slots.get(idx) {
                    let Some(slot) = stack_slots.get_mut(sp) else {
                        break OpsExit::Fault(OperandStackOverflow);
                    };
                    *slot = FrameValue::Object(href);
                    sp += 1;
                    cursor += 1;
                } else {
                    break fault_local_load(locals_slots, idx, "object", ctx.gc);
                }
            }
            FastOpcode::Istore => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Int(v)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "int", ctx.gc);
                };
                sp = new_sp;
                let idx = usize::from(op.u16_arg);
                let Some(local) = locals_slots.get_mut(idx) else {
                    break OpsExit::Fault(InvalidLocalVariableIndex(idx));
                };
                *local = FrameValue::Int(v);
                cursor += 1;
            }
            FastOpcode::Lstore => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Long(v)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "long", ctx.gc);
                };
                sp = new_sp;
                let idx = usize::from(op.u16_arg);
                let Some(local) = locals_slots.get_mut(idx) else {
                    break OpsExit::Fault(InvalidLocalVariableIndex(idx));
                };
                *local = FrameValue::Long(v);
                cursor += 1;
            }
            FastOpcode::Fstore => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Float(v)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "float", ctx.gc);
                };
                sp = new_sp;
                let idx = usize::from(op.u16_arg);
                let Some(local) = locals_slots.get_mut(idx) else {
                    break OpsExit::Fault(InvalidLocalVariableIndex(idx));
                };
                *local = FrameValue::Float(v);
                cursor += 1;
            }
            FastOpcode::Dstore => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Double(v)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "double", ctx.gc);
                };
                sp = new_sp;
                let idx = usize::from(op.u16_arg);
                let Some(local) = locals_slots.get_mut(idx) else {
                    break OpsExit::Fault(InvalidLocalVariableIndex(idx));
                };
                *local = FrameValue::Double(v);
                cursor += 1;
            }
            FastOpcode::Astore => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(val) = stack_slots.get(new_sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                sp = new_sp;
                let stored = match *val {
                    FrameValue::Object(href) => FrameValue::Object(href),
                    FrameValue::Int(addr) => FrameValue::Int(addr),
                    other => {
                        break OpsExit::Fault(InvalidStackValue {
                            expected: "reference or returnAddress".to_owned(),
                            actual: other.format_for_error(Some(ctx.gc), None),
                        });
                    }
                };
                let idx = usize::from(op.u16_arg);
                let Some(local) = locals_slots.get_mut(idx) else {
                    break OpsExit::Fault(InvalidLocalVariableIndex(idx));
                };
                *local = stored;
                cursor += 1;
            }
            FastOpcode::Iinc => {
                let idx = usize::from(op.u16_arg);
                if let Some(FrameValue::Int(v)) = locals_slots.get_mut(idx) {
                    *v = v.wrapping_add(op.imm);
                    cursor += 1;
                } else {
                    break fault_local_load(locals_slots, idx, "int", ctx.gc);
                }
            }
            FastOpcode::Iaload => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([arr_slot, idx_slot]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Object(href), &mut FrameValue::Int(index)) =
                    (&mut *arr_slot, &mut *idx_slot)
                    && !href.is_null()
                    && let FastArrayAccess::Ok(value) =
                        flat_fast::read_prim_elem::<i32>(href, TYPE_ID_INT_ARRAY, index)
                {
                    *arr_slot = FrameValue::Int(value);
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_array_load_prim::<i32>(
                        &mut sp,
                        base,
                        arr_slot,
                        idx_slot,
                        TYPE_ID_INT_ARRAY,
                        "int array",
                        ctx.gc,
                    );
                }
            }
            FastOpcode::Laload => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([arr_slot, idx_slot]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Object(href), &mut FrameValue::Int(index)) =
                    (&mut *arr_slot, &mut *idx_slot)
                    && !href.is_null()
                    && let FastArrayAccess::Ok(value) =
                        flat_fast::read_prim_elem::<i64>(href, TYPE_ID_LONG_ARRAY, index)
                {
                    *arr_slot = FrameValue::Long(value);
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_array_load_prim::<i64>(
                        &mut sp,
                        base,
                        arr_slot,
                        idx_slot,
                        TYPE_ID_LONG_ARRAY,
                        "long array",
                        ctx.gc,
                    );
                }
            }
            FastOpcode::Faload => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([arr_slot, idx_slot]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Object(href), &mut FrameValue::Int(index)) =
                    (&mut *arr_slot, &mut *idx_slot)
                    && !href.is_null()
                    && let FastArrayAccess::Ok(bits) =
                        flat_fast::read_prim_elem::<u32>(href, TYPE_ID_FLOAT_ARRAY, index)
                {
                    *arr_slot = FrameValue::Float(f32::from_bits(bits));
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_array_load_prim::<u32>(
                        &mut sp,
                        base,
                        arr_slot,
                        idx_slot,
                        TYPE_ID_FLOAT_ARRAY,
                        "float array",
                        ctx.gc,
                    );
                }
            }
            FastOpcode::Daload => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([arr_slot, idx_slot]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Object(href), &mut FrameValue::Int(index)) =
                    (&mut *arr_slot, &mut *idx_slot)
                    && !href.is_null()
                    && let FastArrayAccess::Ok(bits) =
                        flat_fast::read_prim_elem::<u64>(href, TYPE_ID_DOUBLE_ARRAY, index)
                {
                    *arr_slot = FrameValue::Double(f64::from_bits(bits));
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_array_load_prim::<u64>(
                        &mut sp,
                        base,
                        arr_slot,
                        idx_slot,
                        TYPE_ID_DOUBLE_ARRAY,
                        "double array",
                        ctx.gc,
                    );
                }
            }
            FastOpcode::Aaload => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([arr_slot, idx_slot]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Object(href), &mut FrameValue::Int(index)) =
                    (&mut *arr_slot, &mut *idx_slot)
                    && !href.is_null()
                    && let FastArrayAccess::Ok(elem) = flat_fast::read_ref_elem(ctx.gc, href, index)
                {
                    *arr_slot = FrameValue::Object(elem);
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_array_load_ref(&mut sp, base, arr_slot, idx_slot, ctx.gc);
                }
            }
            FastOpcode::Baload => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([arr_slot, idx_slot]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Object(href), &mut FrameValue::Int(index)) =
                    (&mut *arr_slot, &mut *idx_slot)
                    && !href.is_null()
                    && let FastArrayAccess::Ok(value) = flat_fast::read_byte_elem(href, index)
                {
                    *arr_slot = FrameValue::Int(i32::from(value));
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_array_load_byte(&mut sp, base, arr_slot, idx_slot, ctx.gc);
                }
            }
            FastOpcode::Caload => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([arr_slot, idx_slot]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Object(href), &mut FrameValue::Int(index)) =
                    (&mut *arr_slot, &mut *idx_slot)
                    && !href.is_null()
                    && let FastArrayAccess::Ok(value) =
                        flat_fast::read_prim_elem::<u16>(href, TYPE_ID_CHAR_ARRAY, index)
                {
                    *arr_slot = FrameValue::Int(i32::from(value));
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_array_load_prim::<u16>(
                        &mut sp,
                        base,
                        arr_slot,
                        idx_slot,
                        TYPE_ID_CHAR_ARRAY,
                        "char array",
                        ctx.gc,
                    );
                }
            }
            FastOpcode::Saload => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([arr_slot, idx_slot]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Object(href), &mut FrameValue::Int(index)) =
                    (&mut *arr_slot, &mut *idx_slot)
                    && !href.is_null()
                    && let FastArrayAccess::Ok(value) =
                        flat_fast::read_prim_elem::<i16>(href, TYPE_ID_SHORT_ARRAY, index)
                {
                    *arr_slot = FrameValue::Int(i32::from(value));
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_array_load_prim::<i16>(
                        &mut sp,
                        base,
                        arr_slot,
                        idx_slot,
                        TYPE_ID_SHORT_ARRAY,
                        "short array",
                        ctx.gc,
                    );
                }
            }
            FastOpcode::Iastore => {
                let Some(base) = sp.checked_sub(3) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([arr_slot, idx_slot, val_slot]) = stack_slots.get(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&FrameValue::Object(href), &FrameValue::Int(index), &FrameValue::Int(value)) =
                    (arr_slot, idx_slot, val_slot)
                    && !href.is_null()
                    && matches!(
                        flat_fast::write_prim_elem::<i32>(href, TYPE_ID_INT_ARRAY, index, value),
                        FastArrayAccess::Ok(())
                    )
                {
                    sp = base;
                    cursor += 1;
                } else {
                    break fault_array_store_prim::<i32>(
                        &mut sp,
                        base,
                        arr_slot,
                        idx_slot,
                        val_slot,
                        "int",
                        is_int,
                        TYPE_ID_INT_ARRAY,
                        "int array",
                        ctx.gc,
                    );
                }
            }
            FastOpcode::Lastore => {
                let Some(base) = sp.checked_sub(3) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([arr_slot, idx_slot, val_slot]) = stack_slots.get(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (
                    &FrameValue::Object(href),
                    &FrameValue::Int(index),
                    &FrameValue::Long(value),
                ) = (arr_slot, idx_slot, val_slot)
                    && !href.is_null()
                    && matches!(
                        flat_fast::write_prim_elem::<i64>(href, TYPE_ID_LONG_ARRAY, index, value),
                        FastArrayAccess::Ok(())
                    )
                {
                    sp = base;
                    cursor += 1;
                } else {
                    break fault_array_store_prim::<i64>(
                        &mut sp,
                        base,
                        arr_slot,
                        idx_slot,
                        val_slot,
                        "long",
                        is_long,
                        TYPE_ID_LONG_ARRAY,
                        "long array",
                        ctx.gc,
                    );
                }
            }
            FastOpcode::Fastore => {
                let Some(base) = sp.checked_sub(3) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([arr_slot, idx_slot, val_slot]) = stack_slots.get(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (
                    &FrameValue::Object(href),
                    &FrameValue::Int(index),
                    &FrameValue::Float(value),
                ) = (arr_slot, idx_slot, val_slot)
                    && !href.is_null()
                    && matches!(
                        flat_fast::write_prim_elem::<u32>(
                            href,
                            TYPE_ID_FLOAT_ARRAY,
                            index,
                            value.to_bits(),
                        ),
                        FastArrayAccess::Ok(())
                    )
                {
                    sp = base;
                    cursor += 1;
                } else {
                    break fault_array_store_prim::<u32>(
                        &mut sp,
                        base,
                        arr_slot,
                        idx_slot,
                        val_slot,
                        "float",
                        is_float,
                        TYPE_ID_FLOAT_ARRAY,
                        "float array",
                        ctx.gc,
                    );
                }
            }
            FastOpcode::Dastore => {
                let Some(base) = sp.checked_sub(3) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([arr_slot, idx_slot, val_slot]) = stack_slots.get(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (
                    &FrameValue::Object(href),
                    &FrameValue::Int(index),
                    &FrameValue::Double(value),
                ) = (arr_slot, idx_slot, val_slot)
                    && !href.is_null()
                    && matches!(
                        flat_fast::write_prim_elem::<u64>(
                            href,
                            TYPE_ID_DOUBLE_ARRAY,
                            index,
                            value.to_bits(),
                        ),
                        FastArrayAccess::Ok(())
                    )
                {
                    sp = base;
                    cursor += 1;
                } else {
                    break fault_array_store_prim::<u64>(
                        &mut sp,
                        base,
                        arr_slot,
                        idx_slot,
                        val_slot,
                        "double",
                        is_double,
                        TYPE_ID_DOUBLE_ARRAY,
                        "double array",
                        ctx.gc,
                    );
                }
            }
            FastOpcode::Aastore => {
                if let Some(base) = sp.checked_sub(3)
                    && let Some(
                        [
                            FrameValue::Object(arr_href),
                            FrameValue::Int(index),
                            FrameValue::Object(val_href),
                        ],
                    ) = stack_slots.get(base..sp)
                {
                    let arr_href = *arr_href;
                    let index = *index;
                    let val_href = *val_href;
                    if arr_href.is_null() {
                        sp = base;
                        break fault_npe();
                    }
                    match flat_fast::try_write_ref_elem(ctx.gc, arr_href, index, val_href) {
                        FastRefStore::Stored => {
                            sp = base;
                            cursor += 1;
                        }
                        FastRefStore::OutOfBounds { index, length } => {
                            sp = base;
                            break fault_aioob(index, length);
                        }
                        FastRefStore::SlowPath => {
                            break OpsExit::Async(Instruction::Aastore);
                        }
                    }
                } else {
                    break OpsExit::Async(Instruction::Aastore);
                }
            }
            FastOpcode::Bastore => {
                let Some(base) = sp.checked_sub(3) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([arr_slot, idx_slot, val_slot]) = stack_slots.get(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&FrameValue::Object(href), &FrameValue::Int(index), &FrameValue::Int(value)) =
                    (arr_slot, idx_slot, val_slot)
                    && !href.is_null()
                    && matches!(
                        flat_fast::write_byte_elem(href, index, value),
                        FastArrayAccess::Ok(())
                    )
                {
                    sp = base;
                    cursor += 1;
                } else {
                    break fault_array_store_byte(
                        &mut sp, base, arr_slot, idx_slot, val_slot, ctx.gc,
                    );
                }
            }
            FastOpcode::Castore => {
                let Some(base) = sp.checked_sub(3) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([arr_slot, idx_slot, val_slot]) = stack_slots.get(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&FrameValue::Object(href), &FrameValue::Int(index), &FrameValue::Int(value)) =
                    (arr_slot, idx_slot, val_slot)
                    && !href.is_null()
                    && matches!(
                        flat_fast::write_prim_elem::<u16>(
                            href,
                            TYPE_ID_CHAR_ARRAY,
                            index,
                            value as u32 as u16,
                        ),
                        FastArrayAccess::Ok(())
                    )
                {
                    sp = base;
                    cursor += 1;
                } else {
                    break fault_array_store_prim::<u16>(
                        &mut sp,
                        base,
                        arr_slot,
                        idx_slot,
                        val_slot,
                        "int",
                        is_int,
                        TYPE_ID_CHAR_ARRAY,
                        "char array",
                        ctx.gc,
                    );
                }
            }
            FastOpcode::Sastore => {
                let Some(base) = sp.checked_sub(3) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([arr_slot, idx_slot, val_slot]) = stack_slots.get(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&FrameValue::Object(href), &FrameValue::Int(index), &FrameValue::Int(value)) =
                    (arr_slot, idx_slot, val_slot)
                    && !href.is_null()
                    && matches!(
                        flat_fast::write_prim_elem::<i16>(
                            href,
                            TYPE_ID_SHORT_ARRAY,
                            index,
                            value as i16,
                        ),
                        FastArrayAccess::Ok(())
                    )
                {
                    sp = base;
                    cursor += 1;
                } else {
                    break fault_array_store_prim::<i16>(
                        &mut sp,
                        base,
                        arr_slot,
                        idx_slot,
                        val_slot,
                        "int",
                        is_int,
                        TYPE_ID_SHORT_ARRAY,
                        "short array",
                        ctx.gc,
                    );
                }
            }
            FastOpcode::Pop => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                sp = new_sp;
                cursor += 1;
            }
            FastOpcode::Pop2 => {
                let Some(top_idx) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(v1) = stack_slots.get(top_idx) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if v1.is_category_1() {
                    let Some(new_sp) = top_idx.checked_sub(1) else {
                        sp = top_idx;
                        break OpsExit::Fault(OperandStackUnderflow);
                    };
                    sp = new_sp;
                } else {
                    sp = top_idx;
                }
                cursor += 1;
            }
            FastOpcode::Dup => {
                let Some(top_idx) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([src, dst]) = stack_slots.get_mut(top_idx..=sp) else {
                    break OpsExit::Fault(if sp >= stack_slots.len() {
                        OperandStackOverflow
                    } else {
                        OperandStackUnderflow
                    });
                };
                *dst = *src;
                sp += 1;
                cursor += 1;
            }
            FastOpcode::DupX1 => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([a, b, c]) = stack_slots.get_mut(base..=sp) else {
                    break OpsExit::Fault(if sp >= stack_slots.len() {
                        OperandStackOverflow
                    } else {
                        OperandStackUnderflow
                    });
                };
                let v2 = *a;
                let v1 = *b;
                *a = v1;
                *b = v2;
                *c = v1;
                sp += 1;
                cursor += 1;
            }
            FastOpcode::Swap => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([a, b]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                std::mem::swap(a, b);
                cursor += 1;
            }
            FastOpcode::Iadd => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Int(a), &mut FrameValue::Int(b)) = (&mut *sa, &mut *sb) {
                    *sa = FrameValue::Int(a.wrapping_add(b));
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "int", is_int, ctx.gc);
                }
            }
            FastOpcode::Ladd => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Long(a), &mut FrameValue::Long(b)) = (&mut *sa, &mut *sb) {
                    *sa = FrameValue::Long(a.wrapping_add(b));
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "long", is_long, ctx.gc);
                }
            }
            FastOpcode::Fadd => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Float(a), &mut FrameValue::Float(b)) = (&mut *sa, &mut *sb)
                {
                    *sa = FrameValue::Float(a + b);
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "float", is_float, ctx.gc);
                }
            }
            FastOpcode::Dadd => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Double(a), &mut FrameValue::Double(b)) =
                    (&mut *sa, &mut *sb)
                {
                    *sa = FrameValue::Double(a + b);
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "double", is_double, ctx.gc);
                }
            }
            FastOpcode::Isub => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Int(a), &mut FrameValue::Int(b)) = (&mut *sa, &mut *sb) {
                    *sa = FrameValue::Int(a.wrapping_sub(b));
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "int", is_int, ctx.gc);
                }
            }
            FastOpcode::Lsub => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Long(a), &mut FrameValue::Long(b)) = (&mut *sa, &mut *sb) {
                    *sa = FrameValue::Long(a.wrapping_sub(b));
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "long", is_long, ctx.gc);
                }
            }
            FastOpcode::Fsub => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Float(a), &mut FrameValue::Float(b)) = (&mut *sa, &mut *sb)
                {
                    *sa = FrameValue::Float(a - b);
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "float", is_float, ctx.gc);
                }
            }
            FastOpcode::Dsub => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Double(a), &mut FrameValue::Double(b)) =
                    (&mut *sa, &mut *sb)
                {
                    *sa = FrameValue::Double(a - b);
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "double", is_double, ctx.gc);
                }
            }
            FastOpcode::Imul => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Int(a), &mut FrameValue::Int(b)) = (&mut *sa, &mut *sb) {
                    *sa = FrameValue::Int(a.wrapping_mul(b));
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "int", is_int, ctx.gc);
                }
            }
            FastOpcode::Lmul => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Long(a), &mut FrameValue::Long(b)) = (&mut *sa, &mut *sb) {
                    *sa = FrameValue::Long(a.wrapping_mul(b));
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "long", is_long, ctx.gc);
                }
            }
            FastOpcode::Fmul => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Float(a), &mut FrameValue::Float(b)) = (&mut *sa, &mut *sb)
                {
                    *sa = FrameValue::Float(a * b);
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "float", is_float, ctx.gc);
                }
            }
            FastOpcode::Dmul => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Double(a), &mut FrameValue::Double(b)) =
                    (&mut *sa, &mut *sb)
                {
                    *sa = FrameValue::Double(a * b);
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "double", is_double, ctx.gc);
                }
            }
            FastOpcode::Idiv => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Int(a), &mut FrameValue::Int(b)) = (&mut *sa, &mut *sb) {
                    if b == 0 {
                        sp = base;
                        break fault_div_by_zero();
                    }
                    *sa = FrameValue::Int(a.wrapping_div(b));
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "int", is_int, ctx.gc);
                }
            }
            FastOpcode::Ldiv => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Long(a), &mut FrameValue::Long(b)) = (&mut *sa, &mut *sb) {
                    if b == 0 {
                        sp = base;
                        break fault_div_by_zero();
                    }
                    *sa = FrameValue::Long(a.wrapping_div(b));
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "long", is_long, ctx.gc);
                }
            }
            FastOpcode::Fdiv => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Float(a), &mut FrameValue::Float(b)) = (&mut *sa, &mut *sb)
                {
                    *sa = FrameValue::Float(a / b);
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "float", is_float, ctx.gc);
                }
            }
            FastOpcode::Ddiv => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Double(a), &mut FrameValue::Double(b)) =
                    (&mut *sa, &mut *sb)
                {
                    *sa = FrameValue::Double(a / b);
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "double", is_double, ctx.gc);
                }
            }
            FastOpcode::Irem => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Int(a), &mut FrameValue::Int(b)) = (&mut *sa, &mut *sb) {
                    if b == 0 {
                        sp = base;
                        break fault_div_by_zero();
                    }
                    *sa = FrameValue::Int(a.wrapping_rem(b));
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "int", is_int, ctx.gc);
                }
            }
            FastOpcode::Lrem => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Long(a), &mut FrameValue::Long(b)) = (&mut *sa, &mut *sb) {
                    if b == 0 {
                        sp = base;
                        break fault_div_by_zero();
                    }
                    *sa = FrameValue::Long(a.wrapping_rem(b));
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "long", is_long, ctx.gc);
                }
            }
            FastOpcode::Frem => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Float(a), &mut FrameValue::Float(b)) = (&mut *sa, &mut *sb)
                {
                    *sa = FrameValue::Float(a % b);
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "float", is_float, ctx.gc);
                }
            }
            FastOpcode::Drem => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Double(a), &mut FrameValue::Double(b)) =
                    (&mut *sa, &mut *sb)
                {
                    *sa = FrameValue::Double(a % b);
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "double", is_double, ctx.gc);
                }
            }
            FastOpcode::Ineg => {
                let Some(top) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let Some(FrameValue::Int(v)) = stack_slots.get_mut(top) {
                    *v = v.wrapping_neg();
                    cursor += 1;
                } else {
                    sp = top;
                    break fault_pop_type(stack_slots, top, "int", ctx.gc);
                }
            }
            FastOpcode::Lneg => {
                let Some(top) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let Some(FrameValue::Long(v)) = stack_slots.get_mut(top) {
                    *v = v.wrapping_neg();
                    cursor += 1;
                } else {
                    sp = top;
                    break fault_pop_type(stack_slots, top, "long", ctx.gc);
                }
            }
            FastOpcode::Fneg => {
                let Some(top) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let Some(FrameValue::Float(v)) = stack_slots.get_mut(top) {
                    *v = -*v;
                    cursor += 1;
                } else {
                    sp = top;
                    break fault_pop_type(stack_slots, top, "float", ctx.gc);
                }
            }
            FastOpcode::Dneg => {
                let Some(top) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let Some(FrameValue::Double(v)) = stack_slots.get_mut(top) {
                    *v = -*v;
                    cursor += 1;
                } else {
                    sp = top;
                    break fault_pop_type(stack_slots, top, "double", ctx.gc);
                }
            }
            FastOpcode::Ishl => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Int(a), &mut FrameValue::Int(b)) = (&mut *sa, &mut *sb) {
                    *sa = FrameValue::Int(a.wrapping_shl(b as u32));
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "int", is_int, ctx.gc);
                }
            }
            FastOpcode::Lshl => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Long(a), &mut FrameValue::Int(b)) = (&mut *sa, &mut *sb) {
                    *sa = FrameValue::Long(a.wrapping_shl(b as u32));
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_long_shift_type(&mut sp, base, sa, sb, ctx.gc);
                }
            }
            FastOpcode::Ishr => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Int(a), &mut FrameValue::Int(b)) = (&mut *sa, &mut *sb) {
                    *sa = FrameValue::Int(a.wrapping_shr(b as u32));
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "int", is_int, ctx.gc);
                }
            }
            FastOpcode::Lshr => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Long(a), &mut FrameValue::Int(b)) = (&mut *sa, &mut *sb) {
                    *sa = FrameValue::Long(a.wrapping_shr(b as u32));
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_long_shift_type(&mut sp, base, sa, sb, ctx.gc);
                }
            }
            FastOpcode::Iushr => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Int(a), &mut FrameValue::Int(b)) = (&mut *sa, &mut *sb) {
                    *sa = FrameValue::Int(((a as u32).wrapping_shr(b as u32)) as i32);
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "int", is_int, ctx.gc);
                }
            }
            FastOpcode::Lushr => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Long(a), &mut FrameValue::Int(b)) = (&mut *sa, &mut *sb) {
                    *sa = FrameValue::Long(((a as u64).wrapping_shr(b as u32)) as i64);
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_long_shift_type(&mut sp, base, sa, sb, ctx.gc);
                }
            }
            FastOpcode::Iand => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Int(a), &mut FrameValue::Int(b)) = (&mut *sa, &mut *sb) {
                    *sa = FrameValue::Int(a & b);
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "int", is_int, ctx.gc);
                }
            }
            FastOpcode::Land => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Long(a), &mut FrameValue::Long(b)) = (&mut *sa, &mut *sb) {
                    *sa = FrameValue::Long(a & b);
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "long", is_long, ctx.gc);
                }
            }
            FastOpcode::Ior => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Int(a), &mut FrameValue::Int(b)) = (&mut *sa, &mut *sb) {
                    *sa = FrameValue::Int(a | b);
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "int", is_int, ctx.gc);
                }
            }
            FastOpcode::Lor => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Long(a), &mut FrameValue::Long(b)) = (&mut *sa, &mut *sb) {
                    *sa = FrameValue::Long(a | b);
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "long", is_long, ctx.gc);
                }
            }
            FastOpcode::Ixor => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Int(a), &mut FrameValue::Int(b)) = (&mut *sa, &mut *sb) {
                    *sa = FrameValue::Int(a ^ b);
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "int", is_int, ctx.gc);
                }
            }
            FastOpcode::Lxor => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Long(a), &mut FrameValue::Long(b)) = (&mut *sa, &mut *sb) {
                    *sa = FrameValue::Long(a ^ b);
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "long", is_long, ctx.gc);
                }
            }
            FastOpcode::I2l => {
                let Some(top) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let Some(slot) = stack_slots.get_mut(top)
                    && let FrameValue::Int(v) = *slot
                {
                    *slot = FrameValue::Long(i64::from(v));
                    cursor += 1;
                } else {
                    sp = top;
                    break fault_pop_type(stack_slots, top, "int", ctx.gc);
                }
            }
            FastOpcode::I2f => {
                let Some(top) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let Some(slot) = stack_slots.get_mut(top)
                    && let FrameValue::Int(v) = *slot
                {
                    *slot = FrameValue::Float(v as f32);
                    cursor += 1;
                } else {
                    sp = top;
                    break fault_pop_type(stack_slots, top, "int", ctx.gc);
                }
            }
            FastOpcode::I2d => {
                let Some(top) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let Some(slot) = stack_slots.get_mut(top)
                    && let FrameValue::Int(v) = *slot
                {
                    *slot = FrameValue::Double(f64::from(v));
                    cursor += 1;
                } else {
                    sp = top;
                    break fault_pop_type(stack_slots, top, "int", ctx.gc);
                }
            }
            FastOpcode::L2i => {
                let Some(top) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let Some(slot) = stack_slots.get_mut(top)
                    && let FrameValue::Long(v) = *slot
                {
                    *slot = FrameValue::Int(v as i32);
                    cursor += 1;
                } else {
                    sp = top;
                    break fault_pop_type(stack_slots, top, "long", ctx.gc);
                }
            }
            FastOpcode::L2f => {
                let Some(top) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let Some(slot) = stack_slots.get_mut(top)
                    && let FrameValue::Long(v) = *slot
                {
                    *slot = FrameValue::Float(v as f32);
                    cursor += 1;
                } else {
                    sp = top;
                    break fault_pop_type(stack_slots, top, "long", ctx.gc);
                }
            }
            FastOpcode::L2d => {
                let Some(top) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let Some(slot) = stack_slots.get_mut(top)
                    && let FrameValue::Long(v) = *slot
                {
                    *slot = FrameValue::Double(v as f64);
                    cursor += 1;
                } else {
                    sp = top;
                    break fault_pop_type(stack_slots, top, "long", ctx.gc);
                }
            }
            FastOpcode::F2i => {
                let Some(top) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let Some(slot) = stack_slots.get_mut(top)
                    && let FrameValue::Float(v) = *slot
                {
                    *slot = FrameValue::Int(v as i32);
                    cursor += 1;
                } else {
                    sp = top;
                    break fault_pop_type(stack_slots, top, "float", ctx.gc);
                }
            }
            FastOpcode::F2l => {
                let Some(top) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let Some(slot) = stack_slots.get_mut(top)
                    && let FrameValue::Float(v) = *slot
                {
                    *slot = FrameValue::Long(v as i64);
                    cursor += 1;
                } else {
                    sp = top;
                    break fault_pop_type(stack_slots, top, "float", ctx.gc);
                }
            }
            FastOpcode::F2d => {
                let Some(top) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let Some(slot) = stack_slots.get_mut(top)
                    && let FrameValue::Float(v) = *slot
                {
                    *slot = FrameValue::Double(f64::from(v));
                    cursor += 1;
                } else {
                    sp = top;
                    break fault_pop_type(stack_slots, top, "float", ctx.gc);
                }
            }
            FastOpcode::D2i => {
                let Some(top) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let Some(slot) = stack_slots.get_mut(top)
                    && let FrameValue::Double(v) = *slot
                {
                    *slot = FrameValue::Int(v as i32);
                    cursor += 1;
                } else {
                    sp = top;
                    break fault_pop_type(stack_slots, top, "double", ctx.gc);
                }
            }
            FastOpcode::D2l => {
                let Some(top) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let Some(slot) = stack_slots.get_mut(top)
                    && let FrameValue::Double(v) = *slot
                {
                    *slot = FrameValue::Long(v as i64);
                    cursor += 1;
                } else {
                    sp = top;
                    break fault_pop_type(stack_slots, top, "double", ctx.gc);
                }
            }
            FastOpcode::D2f => {
                let Some(top) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let Some(slot) = stack_slots.get_mut(top)
                    && let FrameValue::Double(v) = *slot
                {
                    *slot = FrameValue::Float(v as f32);
                    cursor += 1;
                } else {
                    sp = top;
                    break fault_pop_type(stack_slots, top, "double", ctx.gc);
                }
            }
            FastOpcode::I2b => {
                let Some(top) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let Some(FrameValue::Int(v)) = stack_slots.get_mut(top) {
                    *v = i32::from(*v as i8);
                    cursor += 1;
                } else {
                    sp = top;
                    break fault_pop_type(stack_slots, top, "int", ctx.gc);
                }
            }
            FastOpcode::I2c => {
                let Some(top) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let Some(FrameValue::Int(v)) = stack_slots.get_mut(top) {
                    *v = i32::from(*v as u16);
                    cursor += 1;
                } else {
                    sp = top;
                    break fault_pop_type(stack_slots, top, "int", ctx.gc);
                }
            }
            FastOpcode::I2s => {
                let Some(top) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let Some(FrameValue::Int(v)) = stack_slots.get_mut(top) {
                    *v = i32::from(*v as i16);
                    cursor += 1;
                } else {
                    sp = top;
                    break fault_pop_type(stack_slots, top, "int", ctx.gc);
                }
            }
            FastOpcode::Lcmp => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Long(a), &mut FrameValue::Long(b)) = (&mut *sa, &mut *sb) {
                    *sa = FrameValue::Int(match a.cmp(&b) {
                        CmpOrdering::Greater => 1,
                        CmpOrdering::Equal => 0,
                        CmpOrdering::Less => -1,
                    });
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "long", is_long, ctx.gc);
                }
            }
            FastOpcode::Fcmpl | FastOpcode::Fcmpg => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Float(a), &mut FrameValue::Float(b)) = (&mut *sa, &mut *sb)
                {
                    let res = if a > b {
                        1
                    } else if a == b {
                        0
                    } else if a < b {
                        -1
                    } else if matches!(op.op, FastOpcode::Fcmpg) {
                        1
                    } else {
                        -1
                    };
                    *sa = FrameValue::Int(res);
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "float", is_float, ctx.gc);
                }
            }
            FastOpcode::Dcmpl | FastOpcode::Dcmpg => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get_mut(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&mut FrameValue::Double(a), &mut FrameValue::Double(b)) =
                    (&mut *sa, &mut *sb)
                {
                    let res = if a > b {
                        1
                    } else if a == b {
                        0
                    } else if a < b {
                        -1
                    } else if matches!(op.op, FastOpcode::Dcmpg) {
                        1
                    } else {
                        -1
                    };
                    *sa = FrameValue::Int(res);
                    sp = base + 1;
                    cursor += 1;
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "double", is_double, ctx.gc);
                }
            }
            FastOpcode::Ifeq => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Int(v)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "int", ctx.gc);
                };
                sp = new_sp;
                if v == 0 {
                    let target = op.imm as u32;
                    if target == FAST_INVALID_TARGET {
                        break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                    }
                    cursor = target as usize;
                } else {
                    cursor += 1;
                }
            }
            FastOpcode::Ifne => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Int(v)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "int", ctx.gc);
                };
                sp = new_sp;
                if v != 0 {
                    let target = op.imm as u32;
                    if target == FAST_INVALID_TARGET {
                        break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                    }
                    cursor = target as usize;
                } else {
                    cursor += 1;
                }
            }
            FastOpcode::Iflt => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Int(v)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "int", ctx.gc);
                };
                sp = new_sp;
                if v < 0 {
                    let target = op.imm as u32;
                    if target == FAST_INVALID_TARGET {
                        break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                    }
                    cursor = target as usize;
                } else {
                    cursor += 1;
                }
            }
            FastOpcode::Ifge => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Int(v)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "int", ctx.gc);
                };
                sp = new_sp;
                if v >= 0 {
                    let target = op.imm as u32;
                    if target == FAST_INVALID_TARGET {
                        break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                    }
                    cursor = target as usize;
                } else {
                    cursor += 1;
                }
            }
            FastOpcode::Ifgt => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Int(v)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "int", ctx.gc);
                };
                sp = new_sp;
                if v > 0 {
                    let target = op.imm as u32;
                    if target == FAST_INVALID_TARGET {
                        break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                    }
                    cursor = target as usize;
                } else {
                    cursor += 1;
                }
            }
            FastOpcode::Ifle => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Int(v)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "int", ctx.gc);
                };
                sp = new_sp;
                if v <= 0 {
                    let target = op.imm as u32;
                    if target == FAST_INVALID_TARGET {
                        break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                    }
                    cursor = target as usize;
                } else {
                    cursor += 1;
                }
            }
            FastOpcode::IfIcmpeq => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&FrameValue::Int(a), &FrameValue::Int(b)) = (sa, sb) {
                    sp = base;
                    if a == b {
                        let target = op.imm as u32;
                        if target == FAST_INVALID_TARGET {
                            break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                        }
                        cursor = target as usize;
                    } else {
                        cursor += 1;
                    }
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "int", is_int, ctx.gc);
                }
            }
            FastOpcode::IfIcmpne => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&FrameValue::Int(a), &FrameValue::Int(b)) = (sa, sb) {
                    sp = base;
                    if a == b {
                        cursor += 1;
                    } else {
                        let target = op.imm as u32;
                        if target == FAST_INVALID_TARGET {
                            break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                        }
                        cursor = target as usize;
                    }
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "int", is_int, ctx.gc);
                }
            }
            FastOpcode::IfIcmplt => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&FrameValue::Int(a), &FrameValue::Int(b)) = (sa, sb) {
                    sp = base;
                    if a < b {
                        let target = op.imm as u32;
                        if target == FAST_INVALID_TARGET {
                            break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                        }
                        cursor = target as usize;
                    } else {
                        cursor += 1;
                    }
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "int", is_int, ctx.gc);
                }
            }
            FastOpcode::IfIcmpge => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&FrameValue::Int(a), &FrameValue::Int(b)) = (sa, sb) {
                    sp = base;
                    if a >= b {
                        let target = op.imm as u32;
                        if target == FAST_INVALID_TARGET {
                            break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                        }
                        cursor = target as usize;
                    } else {
                        cursor += 1;
                    }
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "int", is_int, ctx.gc);
                }
            }
            FastOpcode::IfIcmpgt => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&FrameValue::Int(a), &FrameValue::Int(b)) = (sa, sb) {
                    sp = base;
                    if a > b {
                        let target = op.imm as u32;
                        if target == FAST_INVALID_TARGET {
                            break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                        }
                        cursor = target as usize;
                    } else {
                        cursor += 1;
                    }
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "int", is_int, ctx.gc);
                }
            }
            FastOpcode::IfIcmple => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&FrameValue::Int(a), &FrameValue::Int(b)) = (sa, sb) {
                    sp = base;
                    if a <= b {
                        let target = op.imm as u32;
                        if target == FAST_INVALID_TARGET {
                            break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                        }
                        cursor = target as usize;
                    } else {
                        cursor += 1;
                    }
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "int", is_int, ctx.gc);
                }
            }
            FastOpcode::IfAcmpeq => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&FrameValue::Object(a), &FrameValue::Object(b)) = (sa, sb) {
                    sp = base;
                    if a == b {
                        let target = op.imm as u32;
                        if target == FAST_INVALID_TARGET {
                            break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                        }
                        cursor = target as usize;
                    } else {
                        cursor += 1;
                    }
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "object", is_object, ctx.gc);
                }
            }
            FastOpcode::IfAcmpne => {
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([sa, sb]) = stack_slots.get(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                if let (&FrameValue::Object(a), &FrameValue::Object(b)) = (sa, sb) {
                    sp = base;
                    if a == b {
                        cursor += 1;
                    } else {
                        let target = op.imm as u32;
                        if target == FAST_INVALID_TARGET {
                            break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                        }
                        cursor = target as usize;
                    }
                } else {
                    break fault_binary_type(&mut sp, base, sa, sb, "object", is_object, ctx.gc);
                }
            }
            FastOpcode::Ifnull => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Object(href)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "object", ctx.gc);
                };
                sp = new_sp;
                if href.is_null() {
                    let target = op.imm as u32;
                    if target == FAST_INVALID_TARGET {
                        break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                    }
                    cursor = target as usize;
                } else {
                    cursor += 1;
                }
            }
            FastOpcode::Ifnonnull => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Object(href)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "object", ctx.gc);
                };
                sp = new_sp;
                if href.is_null() {
                    cursor += 1;
                } else {
                    let target = op.imm as u32;
                    if target == FAST_INVALID_TARGET {
                        break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                    }
                    cursor = target as usize;
                }
            }
            FastOpcode::Goto => {
                let target = op.imm as u32;
                if target == FAST_INVALID_TARGET {
                    break OpsExit::Fault(invalid_branch_target(ctx.frame, cursor));
                }
                cursor = target as usize;
            }
            FastOpcode::Tableswitch => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Int(key)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "int", ctx.gc);
                };
                sp = new_sp;
                let target =
                    if let Some(ts) = ctx.fast_code.table_switches.get(usize::from(op.u16_arg)) {
                        if key < ts.low || key > ts.high {
                            ts.default
                        } else {
                            let idx = (key.wrapping_sub(ts.low)) as u32 as usize;
                            ts.targets.get(idx).copied().unwrap_or(FAST_INVALID_TARGET)
                        }
                    } else {
                        FAST_INVALID_TARGET
                    };
                if target == FAST_INVALID_TARGET {
                    match resolve_slow_tableswitch(ctx.frame, cursor, key) {
                        Ok(next) => cursor = next,
                        Err(err) => break OpsExit::Fault(err),
                    }
                } else {
                    cursor = target as usize;
                }
            }
            FastOpcode::Lookupswitch => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Int(key)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "int", ctx.gc);
                };
                sp = new_sp;
                let target = if let Some(ls) =
                    ctx.fast_code.lookup_switches.get(usize::from(op.u16_arg))
                {
                    let found = if ls.sorted {
                        ls.keys.binary_search(&key).ok()
                    } else {
                        ls.keys.iter().position(|&k| k == key)
                    };
                    match found {
                        Some(idx) => ls.targets.get(idx).copied().unwrap_or(FAST_INVALID_TARGET),
                        None => ls.default,
                    }
                } else {
                    FAST_INVALID_TARGET
                };
                if target == FAST_INVALID_TARGET {
                    match resolve_slow_lookupswitch(ctx.frame, cursor, key) {
                        Ok(next) => cursor = next,
                        Err(err) => break OpsExit::Fault(err),
                    }
                } else {
                    cursor = target as usize;
                }
            }
            FastOpcode::Ireturn => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Int(v)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "int", ctx.gc);
                };
                sp = new_sp;
                let ret = if ctx.fast_code.is_boolean_return {
                    v & 1
                } else {
                    v
                };
                break OpsExit::InlineReturn(Some(FrameValue::Int(ret)));
            }
            FastOpcode::Lreturn => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Long(v)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "long", ctx.gc);
                };
                sp = new_sp;
                break OpsExit::InlineReturn(Some(FrameValue::Long(v)));
            }
            FastOpcode::Freturn => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Float(v)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "float", ctx.gc);
                };
                sp = new_sp;
                break OpsExit::InlineReturn(Some(FrameValue::Float(v)));
            }
            FastOpcode::Dreturn => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Double(v)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "double", ctx.gc);
                };
                sp = new_sp;
                break OpsExit::InlineReturn(Some(FrameValue::Double(v)));
            }
            FastOpcode::Areturn => {
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Object(href)) = stack_slots.get(new_sp) else {
                    sp = new_sp;
                    break fault_pop_type(stack_slots, new_sp, "object", ctx.gc);
                };
                sp = new_sp;
                break OpsExit::InlineReturn(Some(FrameValue::Object(href)));
            }
            FastOpcode::Return => {
                if ctx.frame.freeze_final_fields() {
                    // JLS §17.5 freeze fence for normal `<init>` exit so `final` instance
                    // field stores are ordered before publication of `this` on weak memory
                    // models (AArch64, RISC-V).
                    std::sync::atomic::fence(std::sync::atomic::Ordering::Release);
                }
                break OpsExit::InlineReturn(None);
            }
            FastOpcode::Getstatic => {
                if crate::jvmti::any_field_watches_active() {
                    break OpsExit::Async(Instruction::Getstatic(op.u16_arg));
                }
                let Some(resolved) = ctx.refs.field_refs.get(op.u16_arg).and_then(OnceLock::get)
                else {
                    break OpsExit::Async(Instruction::Getstatic(op.u16_arg));
                };
                if let Err(err) = resolved.check_kind(true) {
                    break OpsExit::Fault(err);
                }
                match resolved.declaring_class.is_initialized() {
                    Ok(true) => {}
                    Ok(false) => break OpsExit::Async(Instruction::Getstatic(op.u16_arg)),
                    Err(err) => break OpsExit::Fault(err.into()),
                }
                let Some(fv) = resolved.try_get_static_frame(true) else {
                    break OpsExit::Async(Instruction::Getstatic(op.u16_arg));
                };
                let Some(slot) = stack_slots.get_mut(sp) else {
                    break OpsExit::Fault(OperandStackOverflow);
                };
                *slot = fv;
                sp += 1;
                cursor += 1;
            }
            FastOpcode::Putstatic => {
                if crate::jvmti::any_field_watches_active() {
                    break OpsExit::Async(Instruction::Putstatic(op.u16_arg));
                }
                let Some(resolved) = ctx.refs.field_refs.get(op.u16_arg).and_then(OnceLock::get)
                else {
                    break OpsExit::Async(Instruction::Putstatic(op.u16_arg));
                };
                if let Err(err) = resolved.check_kind(true) {
                    break OpsExit::Fault(err);
                }
                if let Err(err) = resolved.check_write(ctx.frame) {
                    break OpsExit::Fault(err);
                }
                match resolved.declaring_class.is_initialized() {
                    Ok(true) => {}
                    Ok(false) => break OpsExit::Async(Instruction::Putstatic(op.u16_arg)),
                    Err(err) => break OpsExit::Fault(err.into()),
                }
                let Some(new_sp) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&fv) = stack_slots.get(new_sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                sp = new_sp;
                if resolved.try_put_static_primitive(fv) {
                    cursor += 1;
                } else {
                    match execute_putstatic_slow(resolved, ctx.gc, fv) {
                        Ok(()) => cursor += 1,
                        Err(err) => break OpsExit::Fault(err),
                    }
                }
            }
            FastOpcode::Getfield => {
                if crate::jvmti::any_field_watches_active() {
                    break OpsExit::Async(Instruction::Getfield(op.u16_arg));
                }
                let Some(resolved) = ctx.refs.field_refs.get(op.u16_arg).and_then(OnceLock::get)
                else {
                    break OpsExit::Async(Instruction::Getfield(op.u16_arg));
                };
                if let Err(err) = resolved.check_kind(false) {
                    break OpsExit::Fault(err);
                }
                let Some(top) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(slot) = stack_slots.get_mut(top) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let &mut FrameValue::Object(href) = slot else {
                    sp = top;
                    break fault_pop_type(stack_slots, top, "object", ctx.gc);
                };
                if href.is_null() {
                    sp = top;
                    break fault_npe();
                }
                if let Some(fv) = resolved.try_get_raw(ctx.gc, href) {
                    *slot = fv;
                    cursor += 1;
                } else {
                    match execute_getfield_slow(resolved, ctx.gc, href) {
                        Ok(v) => {
                            *slot = FrameValue::from_value(&v);
                            drop(v);
                            cursor += 1;
                        }
                        Err(err) => {
                            sp = top;
                            break OpsExit::Fault(err);
                        }
                    }
                }
            }
            FastOpcode::Putfield => {
                if crate::jvmti::any_field_watches_active() {
                    break OpsExit::Async(Instruction::Putfield(op.u16_arg));
                }
                let Some(resolved) = ctx.refs.field_refs.get(op.u16_arg).and_then(OnceLock::get)
                else {
                    break OpsExit::Async(Instruction::Putfield(op.u16_arg));
                };
                if let Err(err) = resolved.check_kind(false) {
                    break OpsExit::Fault(err);
                }
                if let Err(err) = resolved.check_write(ctx.frame) {
                    break OpsExit::Fault(err);
                }
                let Some(base) = sp.checked_sub(2) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some([recv_slot, val_slot]) = stack_slots.get(base..sp) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let &FrameValue::Object(href) = recv_slot else {
                    sp = base;
                    break OpsExit::Fault(invalid_operand_error("object", *recv_slot, ctx.gc));
                };
                let val = *val_slot;
                sp = base;
                if href.is_null() {
                    break fault_npe();
                }
                match resolved.try_put_raw(ctx.gc, href, val) {
                    Ok(true) => cursor += 1,
                    Ok(false) => match execute_putfield_slow(resolved, ctx.gc, href, val) {
                        Ok(()) => cursor += 1,
                        Err(err) => break OpsExit::Fault(err),
                    },
                    Err(err) => break OpsExit::Fault(err),
                }
            }
            FastOpcode::Invokestatic => {
                if ctx.refs.method_refs.is_invalidated() {
                    break OpsExit::Async(Instruction::Invokestatic(op.u16_arg));
                }
                let Some(resolution) = ctx
                    .refs
                    .method_refs
                    .get(op.u16_arg)
                    .and_then(|e| e.get(InvokeKind::Static))
                else {
                    break OpsExit::Async(Instruction::Invokestatic(op.u16_arg));
                };
                if resolution.has_call_site_type() {
                    break OpsExit::Async(Instruction::Invokestatic(op.u16_arg));
                }
                match resolution.declaring_class.is_initialized() {
                    Ok(true) => {}
                    Ok(false) => break OpsExit::Async(Instruction::Invokestatic(op.u16_arg)),
                    Err(err) => break OpsExit::Fault(err.into()),
                }
                let arg_count = resolution.param_count;
                if resolution.can_inline_interpret && ctx.cfg.allow_inline_calls {
                    break OpsExit::InlineCall {
                        cp_idx: op.u16_arg,
                        invoke_kind: InvokeKind::Static,
                        target: InlineTargetKind::Static,
                        arg_count,
                        has_return_type: resolution.has_return_type,
                    };
                }
                break build_non_inline_resolved_call(
                    resolution,
                    arg_count,
                    ctx.cfg.allow_inline_intrinsics,
                );
            }
            FastOpcode::Invokespecial => {
                if ctx.refs.method_refs.is_invalidated() {
                    break OpsExit::Async(Instruction::Invokespecial(op.u16_arg));
                }
                let Some(resolution) = ctx
                    .refs
                    .method_refs
                    .get(op.u16_arg)
                    .and_then(|e| e.get(InvokeKind::Special))
                else {
                    break OpsExit::Async(Instruction::Invokespecial(op.u16_arg));
                };
                if resolution.has_call_site_type() {
                    break OpsExit::Async(Instruction::Invokespecial(op.u16_arg));
                }
                let arg_count = resolution.param_count + 1;
                let Some(recv_idx) = sp.checked_sub(arg_count) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(recv_slot) = stack_slots.get(recv_idx) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let href = match *recv_slot {
                    FrameValue::Object(h) if !h.is_null() => h,
                    FrameValue::Object(_) => break fault_npe(),
                    _ => {
                        break OpsExit::Fault(InternalError(
                            "Expected object reference".to_owned(),
                        ));
                    }
                };
                let target = if let Some(cached) = resolution.special_target_fast() {
                    cached
                } else {
                    match resolution.select_special_ref(ctx.frame.class(), ctx.vm.method_registry())
                    {
                        Ok(t) => t,
                        Err(err) => break OpsExit::Fault(err),
                    }
                };
                // Elide `java/lang/Object.<init>()V` for non-finalizable classes without
                // allocating an async future or leaving the synchronous dispatch loop.
                #[cfg(feature = "execution-profile")]
                let _ = href;
                #[cfg(not(feature = "execution-profile"))]
                if target.is_object_init
                    && ctx.cfg.allow_inline_intrinsics
                    && (!ctx.cfg.finalization_enabled
                        || flat_fast::header_class_ref(ctx.gc, href)
                            .and_then(Class::has_finalizer_fast)
                            == Some(false))
                {
                    sp -= 1;
                    cursor += 1;
                    continue;
                }
                if target.can_inline_interpret && ctx.cfg.allow_inline_calls {
                    break OpsExit::InlineCall {
                        cp_idx: op.u16_arg,
                        invoke_kind: InvokeKind::Special,
                        target: InlineTargetKind::Special,
                        arg_count,
                        has_return_type: resolution.has_return_type,
                    };
                }
                break build_non_inline_special_call(
                    target,
                    arg_count,
                    resolution.has_return_type,
                    ctx.cfg.allow_inline_intrinsics,
                );
            }
            FastOpcode::Invokevirtual => {
                if ctx.refs.method_refs.is_invalidated() {
                    break OpsExit::Async(Instruction::Invokevirtual(op.u16_arg));
                }
                let Some(resolution) = ctx
                    .refs
                    .method_refs
                    .get(op.u16_arg)
                    .and_then(|e| e.get(InvokeKind::Virtual))
                else {
                    break OpsExit::Async(Instruction::Invokevirtual(op.u16_arg));
                };
                if resolution.has_call_site_type() {
                    break OpsExit::Async(Instruction::Invokevirtual(op.u16_arg));
                }
                let arg_count = resolution.param_count + 1;
                let Some(recv_idx) = sp.checked_sub(arg_count) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(recv_slot) = stack_slots.get(recv_idx) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let href = match *recv_slot {
                    FrameValue::Object(h) if !h.is_null() => h,
                    FrameValue::Object(_) => break fault_npe(),
                    _ => {
                        break OpsExit::Fault(InternalError(
                            "Expected object reference".to_owned(),
                        ));
                    }
                };
                if resolution.method.is_private() {
                    if resolution.can_inline_interpret && ctx.cfg.allow_inline_calls {
                        break OpsExit::InlineCall {
                            cp_idx: op.u16_arg,
                            invoke_kind: InvokeKind::Virtual,
                            target: InlineTargetKind::VirtualPrivate,
                            arg_count,
                            has_return_type: resolution.has_return_type,
                        };
                    }
                    break build_non_inline_resolved_call(
                        resolution,
                        arg_count,
                        ctx.cfg.allow_inline_intrinsics,
                    );
                }
                let tid = flat_fast::header_type_id(href);
                let found = resolution.dispatch.get_slot_by_type_id(tid).or_else(|| {
                    let cls = flat_fast::header_class_ref(ctx.gc, href)?;
                    resolution.dispatch.get_slot_by_ref(cls)
                });
                let Some((slot_idx, target)) = found else {
                    break OpsExit::Async(Instruction::Invokevirtual(op.u16_arg));
                };
                if target.can_inline_interpret && ctx.cfg.allow_inline_calls {
                    break OpsExit::InlineCall {
                        cp_idx: op.u16_arg,
                        invoke_kind: InvokeKind::Virtual,
                        target: InlineTargetKind::ReceiverSlot(slot_idx),
                        arg_count,
                        has_return_type: resolution.has_return_type,
                    };
                }
                break build_non_inline_receiver_call(
                    target,
                    arg_count,
                    resolution.has_return_type,
                    ctx.cfg.allow_inline_intrinsics,
                );
            }
            FastOpcode::Invokeinterface => {
                if ctx.refs.method_refs.is_invalidated() {
                    break OpsExit::Async(Instruction::Invokeinterface(op.u16_arg, op.aux));
                }
                let Some(resolution) = ctx
                    .refs
                    .method_refs
                    .get(op.u16_arg)
                    .and_then(|e| e.get(InvokeKind::Interface))
                else {
                    break OpsExit::Async(Instruction::Invokeinterface(op.u16_arg, op.aux));
                };
                if resolution.has_call_site_type() {
                    break OpsExit::Async(Instruction::Invokeinterface(op.u16_arg, op.aux));
                }
                let arg_count = resolution.param_count + 1;
                let Some(recv_idx) = sp.checked_sub(arg_count) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(recv_slot) = stack_slots.get(recv_idx) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let href = match *recv_slot {
                    FrameValue::Object(h) if !h.is_null() => h,
                    FrameValue::Object(_) => break fault_npe(),
                    _ => {
                        break OpsExit::Fault(InternalError(
                            "Expected object reference".to_owned(),
                        ));
                    }
                };
                let tid = flat_fast::header_type_id(href);
                let found = resolution.dispatch.get_slot_by_type_id(tid).or_else(|| {
                    let cls = flat_fast::header_class_ref(ctx.gc, href)?;
                    resolution.dispatch.get_slot_by_ref(cls)
                });
                let Some((slot_idx, target)) = found else {
                    break OpsExit::Async(Instruction::Invokeinterface(op.u16_arg, op.aux));
                };
                if target.can_inline_interpret && ctx.cfg.allow_inline_calls {
                    break OpsExit::InlineCall {
                        cp_idx: op.u16_arg,
                        invoke_kind: InvokeKind::Interface,
                        target: InlineTargetKind::ReceiverSlot(slot_idx),
                        arg_count,
                        has_return_type: resolution.has_return_type,
                    };
                }
                break build_non_inline_receiver_call(
                    target,
                    arg_count,
                    resolution.has_return_type,
                    ctx.cfg.allow_inline_intrinsics,
                );
            }
            FastOpcode::Invokedynamic => {
                break OpsExit::Async(Instruction::Invokedynamic(op.u16_arg));
            }
            FastOpcode::New => {
                if let Some(entry) = ctx.refs.alloc_refs.get(op.u16_arg)
                    && let Some(&(type_id, size, extra_flags, _)) = entry.instance.get()
                    && extra_flags == 0
                    && let Some(href) = ctx.gc.try_alloc_flat_fast_unrooted(size, type_id, 0, 0)
                {
                    let Some(slot) = stack_slots.get_mut(sp) else {
                        break OpsExit::Fault(OperandStackOverflow);
                    };
                    *slot = FrameValue::Object(href);
                    sp += 1;
                    cursor += 1;
                } else {
                    break OpsExit::Async(Instruction::New(op.u16_arg));
                }
            }
            FastOpcode::Newarray => {
                if let Some(exit) = exec_newarray(ctx, stack_slots, &mut sp, op.aux) {
                    break exit;
                }
                cursor += 1;
            }
            FastOpcode::Anewarray => {
                if let Some(exit) = exec_anewarray(ctx, stack_slots, &mut sp, op.u16_arg) {
                    break exit;
                }
                cursor += 1;
            }
            FastOpcode::Arraylength => {
                let Some(top) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(slot) = stack_slots.get_mut(top) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let &mut FrameValue::Object(href) = slot else {
                    sp = top;
                    break fault_pop_type(stack_slots, top, "object", ctx.gc);
                };
                if href.is_null() {
                    sp = top;
                    break fault_npe();
                }
                let Some(length) = flat_fast::array_length(ctx.gc, href) else {
                    sp = top;
                    break OpsExit::Fault(invalid_array_type_error("array", href, ctx.gc));
                };
                *slot = FrameValue::Int(length as i32);
                cursor += 1;
            }
            FastOpcode::Checkcast => {
                if let Some(exit) = exec_checkcast(ctx, stack_slots, sp, op.u16_arg) {
                    break exit;
                }
                cursor += 1;
            }
            FastOpcode::Instanceof => {
                if let Some(exit) = exec_instanceof(ctx, stack_slots, sp, op.u16_arg) {
                    break exit;
                }
                cursor += 1;
            }
            FastOpcode::Monitorenter => {
                let Some(top) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Object(href)) = stack_slots.get(top) else {
                    sp = top;
                    break fault_pop_type(stack_slots, top, "object", ctx.gc);
                };
                if href.is_null() {
                    sp = top;
                    break fault_npe();
                }
                match ctx.thread.try_enter_monitor_raw(ctx.vm, ctx.gc, href) {
                    Ok(true) => {
                        sp = top;
                        cursor += 1;
                    }
                    Ok(false) => break OpsExit::Async(Instruction::Monitorenter),
                    Err(err) => {
                        sp = top;
                        break OpsExit::Fault(err);
                    }
                }
            }
            FastOpcode::Monitorexit => {
                let Some(top) = sp.checked_sub(1) else {
                    break OpsExit::Fault(OperandStackUnderflow);
                };
                let Some(&FrameValue::Object(href)) = stack_slots.get(top) else {
                    sp = top;
                    break fault_pop_type(stack_slots, top, "object", ctx.gc);
                };
                sp = top;
                if href.is_null() {
                    break fault_npe();
                }
                match ctx.thread.exit_monitor_raw(ctx.vm, ctx.gc, href) {
                    Ok(()) => cursor += 1,
                    Err(err) => break OpsExit::Fault(err),
                }
            }
            FastOpcode::Wide => {
                break OpsExit::Fault(InvalidOperand {
                    expected: "*_w instruction".to_owned(),
                    actual: "Wide".to_owned(),
                });
            }
            FastOpcode::Multianewarray => {
                break OpsExit::Async(Instruction::Multianewarray(op.u16_arg, op.aux));
            }
        }
    };

    OpsOutcome {
        exit,
        cursor,
        sp,
        steps,
    }
}

/// Execute ordinary interpreted bytecodes, inline calls, inline returns, lock-free statics,
/// fast monitors, and non-finalizable `Object.<init>()` inside a single lock acquisition.
#[expect(
    clippy::too_many_lines,
    reason = "Coordinates outer frame loop, inline call/return transitions, and batch exits"
)]
#[inline(never)]
pub(crate) fn run_fast_sync_loop(
    thread: &Thread,
    vm: &VM,
    gc: &Arc<GarbageCollector>,
    stack: &mut JavaStack,
    budget: &mut InstructionBudget<'_>,
    base_depth: usize,
    cfg: FastDispatchConfig,
) -> Result<FastSyncLoopExit> {
    // Sync per-thread ClassRefTable with VM redefinition epoch once per batch.
    let vm_epoch =
        vm.method_ref_cache().epoch() ^ vm.field_ref_cache().epoch() ^ vm.alloc_ref_cache().epoch();
    stack.sync_class_refs_epoch(vm_epoch);

    let batch_limit = INSTRUCTION_BATCH_SIZE;
    let mut slice_steps = batch_limit.min(budget.remaining().saturating_sub(1));
    let mut steps = slice_steps;

    loop {
        // Resolve the per-thread cached constant-pool reference bundle for the top frame.
        let Some(refs_slot) = stack.ensure_top_class_refs(vm)? else {
            let executed = slice_steps - steps;
            if executed != 0 {
                budget.consume(executed);
            }
            return Ok(FastSyncLoopExit::Continue);
        };

        // Split-borrow top entry state and cached class references cleanly.
        let (top_entry, refs) = stack.top_entry_and_refs_mut(refs_slot)?;
        let frame = &top_entry.frame;
        let state = top_entry
            .state
            .as_mut()
            .ok_or_else(|| InternalError("Interpreter frame state is already in use".to_owned()))?;
        let fast_code = frame.method().fast_code();
        let ops = &fast_code.ops;

        let mut cursor = frame.instruction_index_raw();
        let mut sp = state.stack.sp();

        let ctx = FastExecCtx {
            thread,
            vm,
            gc,
            frame,
            fast_code,
            refs,
            cfg,
        };

        let ops_exit = loop {
            let FrameState {
                locals,
                stack: op_stack,
            } = state;
            let outcome = execute_fast_ops(
                ops,
                locals.raw_slots_mut(),
                op_stack.raw_slots_mut(),
                cursor,
                sp,
                steps,
                &ctx,
            );
            cursor = outcome.cursor;
            sp = outcome.sp;
            steps = outcome.steps;
            if matches!(outcome.exit, OpsExit::SliceDone) {
                if slice_steps != 0 {
                    budget.consume(slice_steps);
                    slice_steps = 0;
                }
                if budget.remaining() > 1 && !thread.has_pending_safepoint_or_control() {
                    slice_steps = batch_limit.min(budget.remaining().saturating_sub(1));
                    steps = slice_steps;
                    continue;
                }
            }
            break outcome.exit;
        };

        // Publish exact `sp` and `cursor` back to the top frame before leaving this frame.
        state.stack.set_sp(sp);
        frame.set_instruction_index(cursor);

        match ops_exit {
            OpsExit::ColdOp(op) => match exec_cold_op(frame, state, cursor, op) {
                Ok(None) => {}
                Ok(Some(inst)) => {
                    let executed = slice_steps - steps;
                    if executed != 0 {
                        budget.consume(executed);
                    }
                    return Ok(FastSyncLoopExit::Boundary(BatchExit::Async(inst)));
                }
                Err(err) => {
                    let executed = slice_steps - steps;
                    if executed != 0 {
                        budget.consume(executed);
                    }
                    return Ok(FastSyncLoopExit::Boundary(BatchExit::Fault(err)));
                }
            },
            OpsExit::SliceDone => {
                if slice_steps != 0 {
                    budget.consume(slice_steps);
                }
                if budget.remaining() <= 1 {
                    if cursor >= ops.len() {
                        let pc = frame
                            .method()
                            .instruction_offset(cursor)
                            .unwrap_or_else(|| frame.invalid_program_counter_raw());
                        return Ok(FastSyncLoopExit::Fatal(InvalidProgramCounter(pc)));
                    }
                    budget.consume(1);
                    return Ok(FastSyncLoopExit::Boundary(BatchExit::Yield));
                }
                return Ok(FastSyncLoopExit::Continue);
            }
            OpsExit::InlineCall {
                cp_idx,
                invoke_kind,
                target,
                arg_count,
                has_return_type,
            } => {
                if let Err(err) = stack.push_inline_call(
                    thread,
                    vm,
                    gc,
                    refs_slot,
                    cp_idx,
                    invoke_kind,
                    target,
                    arg_count,
                    has_return_type,
                ) {
                    let executed = slice_steps - steps;
                    if executed != 0 {
                        budget.consume(executed);
                    }
                    return Ok(FastSyncLoopExit::Boundary(BatchExit::Fault(err)));
                }
            }
            OpsExit::InlineReturn(ret_val) => {
                if top_entry.has_held_monitor() {
                    let executed = slice_steps - steps;
                    if executed != 0 {
                        budget.consume(executed);
                    }
                    let rooted = ret_val.map(|fv| fv.into_value(Some(gc), None));
                    return Ok(FastSyncLoopExit::Boundary(BatchExit::Complete(
                        ExecutionResult::Return(rooted),
                    )));
                }
                match stack.complete_inline_return(gc, base_depth, ret_val) {
                    Ok(crate::thread::InlineReturnOutcome::CompletedRoot(final_val)) => {
                        let executed = slice_steps - steps;
                        if executed != 0 {
                            budget.consume(executed);
                        }
                        return Ok(FastSyncLoopExit::Completed(final_val));
                    }
                    Ok(crate::thread::InlineReturnOutcome::ResumedCaller) => {}
                    Err(err) => {
                        let executed = slice_steps - steps;
                        if executed != 0 {
                            budget.consume(executed);
                        }
                        return Ok(FastSyncLoopExit::Boundary(BatchExit::Fault(err)));
                    }
                }
            }
            OpsExit::InlineSyncIntrinsic {
                func,
                arg_count,
                has_return_type,
                class,
                method,
            } => {
                let executed = slice_steps - steps;
                if executed != 0 {
                    budget.consume(executed);
                }
                let params = if arg_count == 0 {
                    crate::Parameters::default()
                } else {
                    match state.stack.drain_values(arg_count) {
                        Ok(drained) => drained.collect(),
                        Err(err) => {
                            return Ok(FastSyncLoopExit::Boundary(BatchExit::Fault(err)));
                        }
                    }
                };
                return Ok(FastSyncLoopExit::InlineSyncIntrinsic {
                    func,
                    params,
                    has_return_type,
                    class,
                    method,
                });
            }
            OpsExit::SlowCall(call) => {
                let executed = slice_steps - steps;
                if executed != 0 {
                    budget.consume(executed);
                }
                return Ok(FastSyncLoopExit::Boundary(BatchExit::Complete(
                    ExecutionResult::Call(call),
                )));
            }
            OpsExit::Async(inst) => {
                let executed = slice_steps - steps;
                if executed != 0 {
                    budget.consume(executed);
                }
                return Ok(FastSyncLoopExit::Boundary(BatchExit::Async(inst)));
            }
            OpsExit::Fault(err) => {
                let executed = slice_steps - steps;
                if executed != 0 {
                    budget.consume(executed);
                }
                return Ok(FastSyncLoopExit::Boundary(BatchExit::Fault(err)));
            }
            OpsExit::Fatal(err) => {
                let executed = slice_steps - steps;
                if executed != 0 {
                    budget.consume(executed);
                }
                return Ok(FastSyncLoopExit::Fatal(err));
            }
        }
    }
}

/// Resolves the inline target `(class, method)` from `refs` without cloning any `Arc`!
#[inline]
pub(crate) fn resolve_inline_call_target(
    refs: &ClassRefBundle,
    cp_idx: u16,
    invoke_kind: InvokeKind,
    target: InlineTargetKind,
) -> Option<(&Arc<Class>, &Arc<Method>)> {
    let resolution = refs.method_refs.get(cp_idx)?.get(invoke_kind)?;
    match target {
        InlineTargetKind::Static | InlineTargetKind::VirtualPrivate => {
            Some((&resolution.declaring_class, &resolution.method))
        }
        InlineTargetKind::Special => {
            let sp = resolution.special_target_fast()?;
            Some((&sp.class, &sp.method))
        }
        InlineTargetKind::ReceiverSlot(slot) => {
            let rt = resolution.dispatch.get_slot(slot)?;
            Some((&rt.class, &rt.method))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::configuration::ConfigurationBuilder;
    use ristretto_classfile::attributes::{Attribute, LookupSwitch, TableSwitch};
    use ristretto_classfile::{ClassFile, ConstantPool};
    use ristretto_classloader::{Object, Reference};
    use ristretto_types::Thread as _;

    fn op_simple(op: FastOpcode) -> FastOp {
        FastOp {
            op,
            aux: 0,
            u16_arg: 0,
            imm: 0,
        }
    }

    fn op_u16(op: FastOpcode, u16_arg: u16) -> FastOp {
        FastOp {
            op,
            aux: 0,
            u16_arg,
            imm: 0,
        }
    }

    fn op_imm(op: FastOpcode, imm: i32) -> FastOp {
        FastOp {
            op,
            aux: 0,
            u16_arg: 0,
            imm,
        }
    }

    fn heap_ref_of(val: &Value) -> HeapRef {
        match FrameValue::from_value(val) {
            FrameValue::Object(href) => href,
            _ => HeapRef::NULL,
        }
    }

    fn make_synthetic_class(code: Vec<Instruction>) -> Result<(Arc<Class>, Arc<Method>)> {
        let mut cp = ConstantPool::default();
        let this_class = cp.add_class("FastDispatchTest")?;
        let super_class = cp.add_class("java/lang/Object")?;
        let name_index = cp.add_utf8("run")?;
        let descriptor_index = cp.add_utf8("()V")?;
        let code_index = cp.add_utf8("Code")?;
        // Add a few dummy class/field/method entries so alloc/field/method caches have slots 1..=6.
        let obj_cls = cp.add_class("java/lang/Object")?;
        let str_cls = cp.add_class("java/lang/String")?;
        let _int_cls = cp.add_class("java/lang/Integer")?;
        let _arr_cls = cp.add_class("[I")?;
        let _ = (obj_cls, str_cls);
        let class = Class::from(
            None,
            ClassFile {
                constant_pool: cp,
                this_class,
                super_class,
                methods: vec![ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                    name_index,
                    descriptor_index,
                    attributes: vec![Attribute::Code {
                        name_index: code_index,
                        max_stack: 8,
                        max_locals: 8,
                        code,
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    }],
                }],
                ..Default::default()
            },
        )?;
        let method = class.try_get_method("run", "()V")?;
        Ok((class, method))
    }

    fn empty_fast_code() -> FastCode {
        FastCode {
            ops: Box::from([]),
            consts64: Box::from([42u64]),
            table_switches: Box::from([]),
            lookup_switches: Box::from([]),
            max_stack: 8,
            max_locals: 8,
            is_boolean_return: false,
            has_wide_params: false,
        }
    }

    fn build_refs(
        vm: &VM,
        class: &Arc<Class>,
        method: &Arc<Method>,
        frame: &Frame,
    ) -> ClassRefBundle {
        let method_cf = method.class_file();
        ClassRefBundle {
            class_file_ptr: frame.class_file_ptr(),
            method_refs: vm.method_ref_cache().for_class_file(class, method_cf),
            field_refs: vm.field_ref_cache().for_class_file(class, method_cf),
            alloc_refs: vm.alloc_ref_cache().for_class_file(class, method_cf),
        }
    }

    fn default_cfg() -> FastDispatchConfig {
        FastDispatchConfig {
            allow_inline_calls: false,
            allow_inline_intrinsics: false,
            finalization_enabled: false,
        }
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "table-driven coverage across all stack opcodes"
    )]
    async fn test_fast_ops_overflow_and_underflow_guards() -> Result<()> {
        let vm = VM::new(ConfigurationBuilder::default().build()?).await?;
        let thread = vm.primordial_thread().await?;
        let (class, method) = make_synthetic_class(vec![Instruction::Nop, Instruction::Return])?;
        let frame = Frame::new(&Arc::downgrade(&thread), &class, &method);
        let refs = build_refs(&vm, &class, &method, &frame);
        let fast_code = empty_fast_code();
        let ctx = FastExecCtx {
            thread: &thread,
            vm: &vm,
            gc: vm.garbage_collector(),
            frame: &frame,
            fast_code: &fast_code,
            refs: &refs,
            cfg: default_cfg(),
        };

        let mut locals = [
            FrameValue::Int(1),
            FrameValue::Long(2),
            FrameValue::Float(3.0),
            FrameValue::Double(4.0),
            FrameValue::Object(HeapRef::NULL),
        ];

        // Invalid cursor and Wide opcode.
        let mut stack4 = [FrameValue::Int(0); 4];
        let out = execute_fast_ops(
            &[op_simple(FastOpcode::Nop)],
            &mut locals,
            &mut stack4,
            5,
            0,
            4,
            &ctx,
        );
        assert!(matches!(out.exit, OpsExit::Fatal(InvalidProgramCounter(_))));
        let out = execute_fast_ops(
            &[op_simple(FastOpcode::Wide)],
            &mut locals,
            &mut stack4,
            0,
            0,
            4,
            &ctx,
        );
        assert!(matches!(out.exit, OpsExit::Fault(InvalidOperand { .. })));

        // Invalid consts64 slots for PushLong/PushDouble.
        for op in [
            op_u16(FastOpcode::PushLong, 99),
            op_u16(FastOpcode::PushDouble, 99),
        ] {
            let out = execute_fast_ops(&[op], &mut locals, &mut stack4, 0, 0, 4, &ctx);
            assert!(matches!(out.exit, OpsExit::Fault(InternalError(_))));
        }

        // Stack overflow on push/load opcodes (empty stack_slots).
        let push_ops = [
            op_simple(FastOpcode::AconstNull),
            op_imm(FastOpcode::PushInt, 1),
            op_imm(FastOpcode::PushFloat, 0),
            op_u16(FastOpcode::PushLong, 0),
            op_u16(FastOpcode::PushDouble, 0),
            op_u16(FastOpcode::Iload, 0),
            op_u16(FastOpcode::Lload, 1),
            op_u16(FastOpcode::Fload, 2),
            op_u16(FastOpcode::Dload, 3),
            op_u16(FastOpcode::Aload, 4),
        ];
        for op in push_ops {
            let out = execute_fast_ops(&[op], &mut locals, &mut [], 0, 0, 4, &ctx);
            assert!(matches!(out.exit, OpsExit::Fault(OperandStackOverflow)));
        }

        // Pop2, Dup, DupX1, Swap edge cases (overflow & underflow).
        let mut stack2 = [FrameValue::Int(1), FrameValue::Int(2)];
        assert!(matches!(
            execute_fast_ops(
                &[op_simple(FastOpcode::Pop2)],
                &mut locals,
                &mut stack2,
                0,
                1,
                4,
                &ctx
            )
            .exit,
            OpsExit::Fault(OperandStackUnderflow)
        ));
        for op in [FastOpcode::Dup, FastOpcode::DupX1] {
            let out_over =
                execute_fast_ops(&[op_simple(op)], &mut locals, &mut stack2, 0, 2, 4, &ctx);
            assert!(matches!(
                out_over.exit,
                OpsExit::Fault(OperandStackOverflow)
            ));
            let out_oob =
                execute_fast_ops(&[op_simple(op)], &mut locals, &mut stack2, 0, 5, 4, &ctx);
            assert!(matches!(out_oob.exit, OpsExit::Fault(OperandStackOverflow)));
        }

        // Underflow pass 1 (sp = 0) and pass 2 (sp = 6 > stack2.len()) across all stack-consuming ops.
        let stack_ops: &[FastOpcode] = &[
            FastOpcode::Istore,
            FastOpcode::Lstore,
            FastOpcode::Fstore,
            FastOpcode::Dstore,
            FastOpcode::Astore,
            FastOpcode::Iaload,
            FastOpcode::Laload,
            FastOpcode::Faload,
            FastOpcode::Daload,
            FastOpcode::Aaload,
            FastOpcode::Baload,
            FastOpcode::Caload,
            FastOpcode::Saload,
            FastOpcode::Iastore,
            FastOpcode::Lastore,
            FastOpcode::Fastore,
            FastOpcode::Dastore,
            FastOpcode::Bastore,
            FastOpcode::Castore,
            FastOpcode::Sastore,
            FastOpcode::Pop,
            FastOpcode::Pop2,
            FastOpcode::Dup,
            FastOpcode::DupX1,
            FastOpcode::Swap,
            FastOpcode::Iadd,
            FastOpcode::Ladd,
            FastOpcode::Fadd,
            FastOpcode::Dadd,
            FastOpcode::Isub,
            FastOpcode::Lsub,
            FastOpcode::Fsub,
            FastOpcode::Dsub,
            FastOpcode::Imul,
            FastOpcode::Lmul,
            FastOpcode::Fmul,
            FastOpcode::Dmul,
            FastOpcode::Idiv,
            FastOpcode::Ldiv,
            FastOpcode::Fdiv,
            FastOpcode::Ddiv,
            FastOpcode::Irem,
            FastOpcode::Lrem,
            FastOpcode::Frem,
            FastOpcode::Drem,
            FastOpcode::Ineg,
            FastOpcode::Lneg,
            FastOpcode::Fneg,
            FastOpcode::Dneg,
            FastOpcode::Ishl,
            FastOpcode::Lshl,
            FastOpcode::Ishr,
            FastOpcode::Lshr,
            FastOpcode::Iushr,
            FastOpcode::Lushr,
            FastOpcode::Iand,
            FastOpcode::Land,
            FastOpcode::Ior,
            FastOpcode::Lor,
            FastOpcode::Ixor,
            FastOpcode::Lxor,
            FastOpcode::I2l,
            FastOpcode::I2f,
            FastOpcode::I2d,
            FastOpcode::L2i,
            FastOpcode::L2f,
            FastOpcode::L2d,
            FastOpcode::F2i,
            FastOpcode::F2l,
            FastOpcode::F2d,
            FastOpcode::D2i,
            FastOpcode::D2l,
            FastOpcode::D2f,
            FastOpcode::I2b,
            FastOpcode::I2c,
            FastOpcode::I2s,
            FastOpcode::Lcmp,
            FastOpcode::Fcmpl,
            FastOpcode::Fcmpg,
            FastOpcode::Dcmpl,
            FastOpcode::Dcmpg,
            FastOpcode::Ifeq,
            FastOpcode::Ifne,
            FastOpcode::Iflt,
            FastOpcode::Ifge,
            FastOpcode::Ifgt,
            FastOpcode::Ifle,
            FastOpcode::IfIcmpeq,
            FastOpcode::IfIcmpne,
            FastOpcode::IfIcmplt,
            FastOpcode::IfIcmpge,
            FastOpcode::IfIcmpgt,
            FastOpcode::IfIcmple,
            FastOpcode::IfAcmpeq,
            FastOpcode::IfAcmpne,
            FastOpcode::Ifnull,
            FastOpcode::Ifnonnull,
            FastOpcode::Tableswitch,
            FastOpcode::Lookupswitch,
            FastOpcode::Ireturn,
            FastOpcode::Lreturn,
            FastOpcode::Freturn,
            FastOpcode::Dreturn,
            FastOpcode::Areturn,
            FastOpcode::Arraylength,
            FastOpcode::Monitorenter,
            FastOpcode::Monitorexit,
        ];
        for &opcode in stack_ops {
            let op = op_simple(opcode);
            let out0 = execute_fast_ops(&[op], &mut locals, &mut stack4, 0, 0, 4, &ctx);
            assert!(matches!(out0.exit, OpsExit::Fault(OperandStackUnderflow)));
            let out_hi = execute_fast_ops(&[op], &mut locals, &mut stack2, 0, 6, 4, &ctx);
            if opcode != FastOpcode::Pop {
                assert!(matches!(out_hi.exit, OpsExit::Fault(_)));
            }
        }
        Ok(())
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "table-driven coverage across local and unary opcodes"
    )]
    async fn test_fast_ops_local_and_unary_type_mismatch_faults() -> Result<()> {
        let vm = VM::new(ConfigurationBuilder::default().build()?).await?;
        let thread = vm.primordial_thread().await?;
        let (class, method) = make_synthetic_class(vec![Instruction::Return])?;
        let frame = Frame::new(&Arc::downgrade(&thread), &class, &method);
        let refs = build_refs(&vm, &class, &method, &frame);
        let fast_code = empty_fast_code();
        let ctx = FastExecCtx {
            thread: &thread,
            vm: &vm,
            gc: vm.garbage_collector(),
            frame: &frame,
            fast_code: &fast_code,
            refs: &refs,
            cfg: default_cfg(),
        };

        let mut stack = [FrameValue::Int(0); 4];
        // Local load type mismatches + out-of-bounds local indices.
        let mut wrong_locals = [FrameValue::Float(1.0); 2];
        for opcode in [
            FastOpcode::Iload,
            FastOpcode::Lload,
            FastOpcode::Dload,
            FastOpcode::Aload,
            FastOpcode::Iinc,
        ] {
            let out_type = execute_fast_ops(
                &[op_u16(opcode, 0)],
                &mut wrong_locals,
                &mut stack,
                0,
                0,
                4,
                &ctx,
            );
            assert!(matches!(
                out_type.exit,
                OpsExit::Fault(InvalidLocalVariable { .. })
            ));
            let out_oob = execute_fast_ops(
                &[op_u16(opcode, 99)],
                &mut wrong_locals,
                &mut stack,
                0,
                0,
                4,
                &ctx,
            );
            assert!(matches!(
                out_oob.exit,
                OpsExit::Fault(InvalidLocalVariableIndex(99))
            ));
        }
        let mut int_locals = [FrameValue::Int(0); 2];
        assert!(matches!(
            execute_fast_ops(
                &[op_u16(FastOpcode::Fload, 0)],
                &mut int_locals,
                &mut stack,
                0,
                0,
                4,
                &ctx
            )
            .exit,
            OpsExit::Fault(InvalidLocalVariable { .. })
        ));

        // Stores with wrong operand type and with OOB local index.
        let store_cases = [
            (
                FastOpcode::Istore,
                FrameValue::Float(1.0),
                FrameValue::Int(1),
            ),
            (
                FastOpcode::Lstore,
                FrameValue::Float(1.0),
                FrameValue::Long(1),
            ),
            (
                FastOpcode::Fstore,
                FrameValue::Int(1),
                FrameValue::Float(1.0),
            ),
            (
                FastOpcode::Dstore,
                FrameValue::Float(1.0),
                FrameValue::Double(1.0),
            ),
            (
                FastOpcode::Astore,
                FrameValue::Float(1.0),
                FrameValue::Object(HeapRef::NULL),
            ),
        ];
        for (opcode, bad_val, good_val) in store_cases {
            stack[0] = bad_val;
            let out_bad = execute_fast_ops(
                &[op_u16(opcode, 0)],
                &mut int_locals,
                &mut stack,
                0,
                1,
                4,
                &ctx,
            );
            assert!(matches!(out_bad.exit, OpsExit::Fault(_)));
            stack[0] = good_val;
            let out_oob = execute_fast_ops(
                &[op_u16(opcode, 99)],
                &mut int_locals,
                &mut stack,
                0,
                1,
                4,
                &ctx,
            );
            assert!(matches!(
                out_oob.exit,
                OpsExit::Fault(InvalidLocalVariableIndex(99))
            ));
        }

        // Unary / conversion / return / single-operand branch / switch / monitor / arraylength wrong types.
        let expect_non_float: &[FastOpcode] = &[
            FastOpcode::Ineg,
            FastOpcode::Lneg,
            FastOpcode::Dneg,
            FastOpcode::I2l,
            FastOpcode::I2f,
            FastOpcode::I2d,
            FastOpcode::L2i,
            FastOpcode::L2f,
            FastOpcode::L2d,
            FastOpcode::D2i,
            FastOpcode::D2l,
            FastOpcode::D2f,
            FastOpcode::I2b,
            FastOpcode::I2c,
            FastOpcode::I2s,
            FastOpcode::Ifeq,
            FastOpcode::Ifne,
            FastOpcode::Iflt,
            FastOpcode::Ifge,
            FastOpcode::Ifgt,
            FastOpcode::Ifle,
            FastOpcode::Ifnull,
            FastOpcode::Ifnonnull,
            FastOpcode::Tableswitch,
            FastOpcode::Lookupswitch,
            FastOpcode::Ireturn,
            FastOpcode::Lreturn,
            FastOpcode::Dreturn,
            FastOpcode::Areturn,
            FastOpcode::Arraylength,
            FastOpcode::Monitorenter,
            FastOpcode::Monitorexit,
        ];
        for &opcode in expect_non_float {
            stack[0] = FrameValue::Float(1.0);
            let out = execute_fast_ops(
                &[op_simple(opcode)],
                &mut int_locals,
                &mut stack,
                0,
                1,
                4,
                &ctx,
            );
            assert!(matches!(out.exit, OpsExit::Fault(InvalidOperand { .. })));
        }
        for opcode in [
            FastOpcode::Fneg,
            FastOpcode::F2i,
            FastOpcode::F2l,
            FastOpcode::F2d,
            FastOpcode::Freturn,
        ] {
            stack[0] = FrameValue::Int(1);
            let out = execute_fast_ops(
                &[op_simple(opcode)],
                &mut int_locals,
                &mut stack,
                0,
                1,
                4,
                &ctx,
            );
            assert!(matches!(out.exit, OpsExit::Fault(InvalidOperand { .. })));
        }

        // Arraylength NPE + non-array object, and Monitorenter/Monitorexit NPE.
        let obj_cls = thread.class("java/lang/Object").await?;
        let plain_obj = Value::from_object(
            vm.garbage_collector(),
            Object::new_in(vm.garbage_collector(), obj_cls)?,
        );
        for opcode in [
            FastOpcode::Arraylength,
            FastOpcode::Monitorenter,
            FastOpcode::Monitorexit,
        ] {
            stack[0] = FrameValue::Object(HeapRef::NULL);
            let out = execute_fast_ops(
                &[op_simple(opcode)],
                &mut int_locals,
                &mut stack,
                0,
                1,
                4,
                &ctx,
            );
            assert!(matches!(out.exit, OpsExit::Fault(_)));
        }
        stack[0] = FrameValue::Object(heap_ref_of(&plain_obj));
        let out_non_arr = execute_fast_ops(
            &[op_simple(FastOpcode::Arraylength)],
            &mut int_locals,
            &mut stack,
            0,
            1,
            4,
            &ctx,
        );
        assert!(matches!(
            out_non_arr.exit,
            OpsExit::Fault(InvalidStackValue { .. })
        ));
        Ok(())
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "table-driven coverage across binary, shift, and array opcodes"
    )]
    async fn test_fast_ops_binary_shift_and_array_fault_paths() -> Result<()> {
        let vm = VM::new(ConfigurationBuilder::default().build()?).await?;
        let thread = vm.primordial_thread().await?;
        let (class, method) = make_synthetic_class(vec![Instruction::Return])?;
        let frame = Frame::new(&Arc::downgrade(&thread), &class, &method);
        let refs = build_refs(&vm, &class, &method, &frame);
        let fast_code = empty_fast_code();
        let ctx = FastExecCtx {
            thread: &thread,
            vm: &vm,
            gc: vm.garbage_collector(),
            frame: &frame,
            fast_code: &fast_code,
            refs: &refs,
            cfg: default_cfg(),
        };

        let mut locals = [FrameValue::Int(0); 2];
        let mut stack = [FrameValue::Int(0); 4];

        // Binary ops: test both [bad, good] and [good, bad] to hit both branches of `fault_binary_type`.
        let binary_groups: &[(&[FastOpcode], FrameValue, FrameValue)] = &[
            (
                &[
                    FastOpcode::Iadd,
                    FastOpcode::Isub,
                    FastOpcode::Imul,
                    FastOpcode::Idiv,
                    FastOpcode::Irem,
                    FastOpcode::Ishl,
                    FastOpcode::Ishr,
                    FastOpcode::Iushr,
                    FastOpcode::Iand,
                    FastOpcode::Ior,
                    FastOpcode::Ixor,
                    FastOpcode::IfIcmpeq,
                    FastOpcode::IfIcmpne,
                    FastOpcode::IfIcmplt,
                    FastOpcode::IfIcmpge,
                    FastOpcode::IfIcmpgt,
                    FastOpcode::IfIcmple,
                ],
                FrameValue::Int(1),
                FrameValue::Float(1.0),
            ),
            (
                &[
                    FastOpcode::Ladd,
                    FastOpcode::Lsub,
                    FastOpcode::Lmul,
                    FastOpcode::Ldiv,
                    FastOpcode::Lrem,
                    FastOpcode::Land,
                    FastOpcode::Lor,
                    FastOpcode::Lxor,
                    FastOpcode::Lcmp,
                ],
                FrameValue::Long(1),
                FrameValue::Int(1),
            ),
            (
                &[
                    FastOpcode::Fadd,
                    FastOpcode::Fsub,
                    FastOpcode::Fmul,
                    FastOpcode::Fdiv,
                    FastOpcode::Frem,
                    FastOpcode::Fcmpl,
                    FastOpcode::Fcmpg,
                ],
                FrameValue::Float(1.0),
                FrameValue::Int(1),
            ),
            (
                &[
                    FastOpcode::Dadd,
                    FastOpcode::Dsub,
                    FastOpcode::Dmul,
                    FastOpcode::Ddiv,
                    FastOpcode::Drem,
                    FastOpcode::Dcmpl,
                    FastOpcode::Dcmpg,
                ],
                FrameValue::Double(1.0),
                FrameValue::Int(1),
            ),
            (
                &[FastOpcode::IfAcmpeq, FastOpcode::IfAcmpne],
                FrameValue::Object(HeapRef::NULL),
                FrameValue::Int(1),
            ),
        ];
        for &(ops, good, bad) in binary_groups {
            for &opcode in ops {
                stack[0] = bad;
                stack[1] = good;
                assert!(matches!(
                    execute_fast_ops(&[op_simple(opcode)], &mut locals, &mut stack, 0, 2, 4, &ctx)
                        .exit,
                    OpsExit::Fault(InvalidOperand { .. })
                ));
                stack[0] = good;
                stack[1] = bad;
                assert!(matches!(
                    execute_fast_ops(&[op_simple(opcode)], &mut locals, &mut stack, 0, 2, 4, &ctx)
                        .exit,
                    OpsExit::Fault(InvalidOperand { .. })
                ));
            }
        }

        // Long shifts: both branches of `fault_long_shift_type`.
        for opcode in [FastOpcode::Lshl, FastOpcode::Lshr, FastOpcode::Lushr] {
            stack[0] = FrameValue::Int(1);
            stack[1] = FrameValue::Int(1);
            assert!(matches!(
                execute_fast_ops(&[op_simple(opcode)], &mut locals, &mut stack, 0, 2, 4, &ctx).exit,
                OpsExit::Fault(InvalidOperand { .. })
            ));
            stack[0] = FrameValue::Long(1);
            stack[1] = FrameValue::Long(1);
            assert!(matches!(
                execute_fast_ops(&[op_simple(opcode)], &mut locals, &mut stack, 0, 2, 4, &ctx).exit,
                OpsExit::Fault(InvalidOperand { .. })
            ));
        }

        // Array load/store fault helpers: wrong val, wrong index, wrong array, null array, OOB, wrong array kind.
        let gc = vm.garbage_collector();
        let obj_cls = thread.class("java/lang/Object").await?;
        let plain_obj = Value::from_object(gc, Object::new_in(gc, obj_cls.clone())?);
        let int_arr = Value::new_object(gc, Reference::from(vec![1i32]));
        let byte_arr = Value::new_object(gc, Reference::from(vec![1i8]));
        let ref_arr_cls = thread.array_class(&obj_cls, 1).await?;
        let ref_arr = Value::try_new_reference_array_async(gc, &ref_arr_cls, 1).await?;
        let plain_href = heap_ref_of(&plain_obj);

        let load_cases = [
            (FastOpcode::Iaload, heap_ref_of(&int_arr)),
            (FastOpcode::Baload, heap_ref_of(&byte_arr)),
            (FastOpcode::Aaload, heap_ref_of(&ref_arr)),
        ];
        for (opcode, real_arr) in load_cases {
            for (arr_v, idx_v) in [
                (FrameValue::Object(real_arr), FrameValue::Float(1.0)),
                (FrameValue::Int(1), FrameValue::Int(0)),
                (FrameValue::Object(HeapRef::NULL), FrameValue::Int(0)),
                (FrameValue::Object(real_arr), FrameValue::Int(-1)),
                (FrameValue::Object(plain_href), FrameValue::Int(0)),
            ] {
                stack[0] = arr_v;
                stack[1] = idx_v;
                assert!(matches!(
                    execute_fast_ops(&[op_simple(opcode)], &mut locals, &mut stack, 0, 2, 4, &ctx)
                        .exit,
                    OpsExit::Fault(_)
                ));
            }
        }

        let store_cases = [
            (
                FastOpcode::Iastore,
                heap_ref_of(&int_arr),
                FrameValue::Int(7),
                FrameValue::Float(1.0),
            ),
            (
                FastOpcode::Bastore,
                heap_ref_of(&byte_arr),
                FrameValue::Int(7),
                FrameValue::Float(1.0),
            ),
        ];
        for (opcode, real_arr, good_v, bad_v) in store_cases {
            for (arr_v, idx_v, val_v) in [
                (FrameValue::Object(real_arr), FrameValue::Int(0), bad_v),
                (FrameValue::Object(real_arr), FrameValue::Float(1.0), good_v),
                (FrameValue::Int(1), FrameValue::Int(0), good_v),
                (
                    FrameValue::Object(HeapRef::NULL),
                    FrameValue::Int(0),
                    good_v,
                ),
                (FrameValue::Object(real_arr), FrameValue::Int(-1), good_v),
                (FrameValue::Object(plain_href), FrameValue::Int(0), good_v),
            ] {
                stack[0] = arr_v;
                stack[1] = idx_v;
                stack[2] = val_v;
                assert!(matches!(
                    execute_fast_ops(&[op_simple(opcode)], &mut locals, &mut stack, 0, 3, 4, &ctx)
                        .exit,
                    OpsExit::Fault(_)
                ));
            }
        }
        Ok(())
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "exercises branch, switch, alloc, typecheck, and cold opcodes"
    )]
    async fn test_fast_ops_branches_switches_alloc_typecheck_and_cold_ops() -> Result<()> {
        let vm = VM::new(ConfigurationBuilder::default().build()?).await?;
        let thread = vm.primordial_thread().await?;
        let switch_code = vec![
            Instruction::Goto(50),
            Instruction::Goto_w(500),
            Instruction::Tableswitch(Box::new(TableSwitch {
                default: 99,
                low: 0,
                high: 1,
                offsets: vec![0, 99],
            })),
            Instruction::Lookupswitch(Box::new(LookupSwitch {
                default: 99,
                pairs: [(1, 0), (2, 99)].into_iter().collect(),
            })),
            Instruction::Return,
        ];
        let (class, method) = make_synthetic_class(switch_code)?;
        let frame = Frame::new(&Arc::downgrade(&thread), &class, &method);
        let refs = build_refs(&vm, &class, &method, &frame);
        let fast_code = empty_fast_code();
        let ctx = FastExecCtx {
            thread: &thread,
            vm: &vm,
            gc: vm.garbage_collector(),
            frame: &frame,
            fast_code: &fast_code,
            refs: &refs,
            cfg: default_cfg(),
        };

        let mut locals = [FrameValue::Int(0); 2];
        let mut stack = [FrameValue::Int(0); 4];
        #[expect(
            clippy::cast_possible_wrap,
            reason = "FAST_INVALID_TARGET sentinel fits in imm"
        )]
        let invalid_target = FAST_INVALID_TARGET as i32;

        // Invalid branch targets across all branch opcodes + Goto_w + non-branch cursor fallback.
        let branch_cases: &[(FastOpcode, &[FrameValue])] = &[
            (FastOpcode::Goto, &[]),
            (FastOpcode::Ifeq, &[FrameValue::Int(0)]),
            (FastOpcode::Ifne, &[FrameValue::Int(1)]),
            (FastOpcode::Iflt, &[FrameValue::Int(-1)]),
            (FastOpcode::Ifge, &[FrameValue::Int(0)]),
            (FastOpcode::Ifgt, &[FrameValue::Int(1)]),
            (FastOpcode::Ifle, &[FrameValue::Int(0)]),
            (
                FastOpcode::IfIcmpeq,
                &[FrameValue::Int(1), FrameValue::Int(1)],
            ),
            (
                FastOpcode::IfIcmpne,
                &[FrameValue::Int(1), FrameValue::Int(2)],
            ),
            (
                FastOpcode::IfIcmplt,
                &[FrameValue::Int(1), FrameValue::Int(2)],
            ),
            (
                FastOpcode::IfIcmpge,
                &[FrameValue::Int(2), FrameValue::Int(2)],
            ),
            (
                FastOpcode::IfIcmpgt,
                &[FrameValue::Int(3), FrameValue::Int(2)],
            ),
            (
                FastOpcode::IfIcmple,
                &[FrameValue::Int(2), FrameValue::Int(2)],
            ),
            (
                FastOpcode::IfAcmpeq,
                &[
                    FrameValue::Object(HeapRef::NULL),
                    FrameValue::Object(HeapRef::NULL),
                ],
            ),
            (FastOpcode::Ifnull, &[FrameValue::Object(HeapRef::NULL)]),
        ];
        for &(opcode, args) in branch_cases {
            for (i, &v) in args.iter().enumerate() {
                if let Some(slot) = stack.get_mut(i) {
                    *slot = v;
                }
            }
            let out = execute_fast_ops(
                &[op_imm(opcode, invalid_target)],
                &mut locals,
                &mut stack,
                0,
                args.len(),
                4,
                &ctx,
            );
            assert!(matches!(out.exit, OpsExit::Fault(InvalidProgramCounter(_))));
        }
        assert!(matches!(
            invalid_branch_target(&frame, 1),
            InvalidProgramCounter(_)
        ));
        assert!(matches!(
            invalid_branch_target(&frame, 4),
            InvalidProgramCounter(_)
        ));

        // IfAcmpne & Ifnonnull invalid target with a live non-null object.
        let obj_cls = thread.class("java/lang/Object").await?;
        let obj_val = Value::from_object(
            vm.garbage_collector(),
            Object::new_in(vm.garbage_collector(), obj_cls.clone())?,
        );
        let obj_href = heap_ref_of(&obj_val);
        stack[0] = FrameValue::Object(obj_href);
        stack[1] = FrameValue::Object(HeapRef::NULL);
        assert!(matches!(
            execute_fast_ops(
                &[op_imm(FastOpcode::IfAcmpne, invalid_target)],
                &mut locals,
                &mut stack,
                0,
                2,
                4,
                &ctx
            )
            .exit,
            OpsExit::Fault(InvalidProgramCounter(_))
        ));
        stack[0] = FrameValue::Object(obj_href);
        assert!(matches!(
            execute_fast_ops(
                &[op_imm(FastOpcode::Ifnonnull, invalid_target)],
                &mut locals,
                &mut stack,
                0,
                1,
                4,
                &ctx
            )
            .exit,
            OpsExit::Fault(InvalidProgramCounter(_))
        ));

        // Slow tableswitch & lookupswitch fallback paths (missing instruction, valid hit, invalid offset).
        assert!(resolve_slow_tableswitch(&frame, 0, 0).is_err());
        assert!(resolve_slow_tableswitch(&frame, 2, 0).is_ok());
        assert!(resolve_slow_tableswitch(&frame, 2, 1).is_err());
        assert!(resolve_slow_tableswitch(&frame, 2, 99).is_err());
        assert!(resolve_slow_lookupswitch(&frame, 0, 0).is_err());
        assert!(resolve_slow_lookupswitch(&frame, 3, 1).is_ok());
        assert!(resolve_slow_lookupswitch(&frame, 3, 2).is_err());
        assert!(resolve_slow_lookupswitch(&frame, 3, 99).is_err());
        // Via execute_fast_ops (empty switch table falls back to slow switch resolver).
        stack[0] = FrameValue::Int(0);
        assert!(matches!(
            execute_fast_ops(
                &[op_u16(FastOpcode::Tableswitch, 0)],
                &mut locals,
                &mut stack,
                0,
                1,
                4,
                &ctx
            )
            .exit,
            OpsExit::Fault(InternalError(_))
        ));
        stack[0] = FrameValue::Int(0);
        assert!(matches!(
            execute_fast_ops(
                &[op_u16(FastOpcode::Lookupswitch, 0)],
                &mut locals,
                &mut stack,
                0,
                1,
                4,
                &ctx
            )
            .exit,
            OpsExit::Fault(InternalError(_))
        ));

        // exec_newarray, exec_anewarray, exec_checkcast, exec_instanceof, and exec_cold_op edge cases.
        let mut sp = 0usize;
        assert!(matches!(
            exec_newarray(&ctx, &mut stack, &mut sp, 6),
            Some(OpsExit::Async(_))
        ));
        sp = 1;
        stack[0] = FrameValue::Float(1.0);
        assert!(matches!(
            exec_newarray(&ctx, &mut stack, &mut sp, 6),
            Some(OpsExit::Async(_))
        ));
        stack[0] = FrameValue::Int(-1);
        assert!(matches!(
            exec_newarray(&ctx, &mut stack, &mut sp, 6),
            Some(OpsExit::Fault(_))
        ));

        // Populate alloc_refs entry 1 (ref_array + AnyObject) and entry 2 (PrimitiveArray / ExactClass).
        let ref_arr_cls = thread.array_class(&obj_cls, 1).await?;
        let ref_arr =
            Value::try_new_reference_array_async(vm.garbage_collector(), &ref_arr_cls, 1).await?;
        let arr_tid = flat_fast::header_type_id(heap_ref_of(&ref_arr));
        let cp_idx_1 = class.class_file().this_class;
        let entry = refs
            .alloc_refs
            .get(cp_idx_1)
            .expect("this_class must have an alloc_refs slot");
        let _ = entry.ref_array.set((arr_tid, ref_arr_cls));
        let _ = entry.type_check.set(flat_fast::CachedTypeCheck::AnyObject);
        let mut sp_a = 0usize;
        assert!(matches!(
            exec_anewarray(&ctx, &mut stack, &mut sp_a, cp_idx_1),
            Some(OpsExit::Async(_))
        ));
        sp_a = 1;
        stack[0] = FrameValue::Float(1.0);
        assert!(matches!(
            exec_anewarray(&ctx, &mut stack, &mut sp_a, cp_idx_1),
            Some(OpsExit::Async(_))
        ));
        stack[0] = FrameValue::Int(-1);
        assert!(matches!(
            exec_anewarray(&ctx, &mut stack, &mut sp_a, cp_idx_1),
            Some(OpsExit::Fault(_))
        ));

        // Checkcast & Instanceof edge paths (empty stack, non-object, AnyObject, ExactClass final/non-final).
        assert!(matches!(
            exec_checkcast(&ctx, &stack, 0, cp_idx_1),
            Some(OpsExit::Async(_))
        ));
        stack[0] = FrameValue::Int(1);
        assert!(matches!(
            exec_checkcast(&ctx, &stack, 1, cp_idx_1),
            Some(OpsExit::Async(_))
        ));
        assert!(matches!(
            exec_instanceof(&ctx, &mut stack, 0, cp_idx_1),
            Some(OpsExit::Async(_))
        ));
        assert!(matches!(
            exec_instanceof(&ctx, &mut stack, 1, cp_idx_1),
            Some(OpsExit::Async(_))
        ));
        stack[0] = FrameValue::Object(obj_href);
        assert!(exec_checkcast(&ctx, &stack, 1, cp_idx_1).is_none());
        assert!(exec_instanceof(&ctx, &mut stack, 1, cp_idx_1).is_none());
        assert!(matches!(stack[0], FrameValue::Int(1)));

        // Uncached field/invoke/multianewarray/aastore async exits + `New` stack overflow.
        if let Some(entry) = refs.alloc_refs.get(cp_idx_1) {
            let obj_tid = flat_fast::header_type_id(obj_href);
            let _ = entry.instance.set((obj_tid, 32, 0, obj_cls));
        }
        assert!(matches!(
            execute_fast_ops(
                &[op_u16(FastOpcode::New, cp_idx_1)],
                &mut locals,
                &mut [],
                0,
                0,
                4,
                &ctx
            )
            .exit,
            OpsExit::Fault(OperandStackOverflow) | OpsExit::Async(_)
        ));
        for opcode in [
            FastOpcode::Getstatic,
            FastOpcode::Putstatic,
            FastOpcode::Getfield,
            FastOpcode::Putfield,
            FastOpcode::Invokestatic,
            FastOpcode::Invokespecial,
            FastOpcode::Invokevirtual,
            FastOpcode::Invokeinterface,
            FastOpcode::Invokedynamic,
            FastOpcode::Multianewarray,
            FastOpcode::Aastore,
        ] {
            assert!(matches!(
                execute_fast_ops(&[op_u16(opcode, 0)], &mut locals, &mut stack, 0, 0, 4, &ctx).exit,
                OpsExit::Async(_)
            ));
        }

        // Unexpected cold opcode error.
        let mut state = FrameState::default();
        assert!(exec_cold_op(&frame, &mut state, 0, op_simple(FastOpcode::Nop)).is_err());
        Ok(())
    }
}
