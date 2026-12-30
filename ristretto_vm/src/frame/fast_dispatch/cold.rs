//! Cold, slow-path, and fault-construction helpers for the synchronous fast-dispatch interpreter.

use super::{FastExecCtx, OpsExit};
use crate::Error::{
    InternalError, InvalidLocalVariable, InvalidLocalVariableIndex, InvalidOperand,
    InvalidProgramCounter, InvalidStackValue, OperandStackOverflow, OperandStackUnderflow,
};
use crate::JavaError::{
    ArithmeticException, ArrayIndexOutOfBoundsException, NegativeArraySizeException,
    NullPointerException,
};
use crate::field_ref_cache::ResolvedFieldRef;
use crate::flat_fast;
use crate::frame::{
    CallParameters, ExecutionResult, Frame, FrameState, InstructionResult, IntrinsicBinding,
    MethodCall,
};
use crate::instruction::{athrow, goto_w, jsr, jsr_w, ldc, ldc_w, ldc2_w, ret_w};
use crate::intrinsic_methods::{BoundIntrinsic, IntrinsicMethod};
use crate::local_variables::FrameValue;
use crate::method_ref_cache::{InvokeKind, ReceiverTarget, ResolvedMethodRef, SpecialTarget};
use crate::thread::ClassRefBundle;
use crate::{Result, VM};
use ristretto_classfile::attributes::{ArrayType, Instruction};
use ristretto_classfile::{BaseType, MethodAccessFlags};
use ristretto_classloader::gc_object::{flat_array_alloc_size, primitive_array_type_info};
use ristretto_classloader::{
    AtomicPrimitiveElement, Class, FastArrayAccess, FastOp, FastOpcode, GcObject, Method, Value,
};
use ristretto_gc::{GarbageCollector, HeapRef};
use std::sync::{Arc, OnceLock};

#[inline]
pub(super) const fn is_int(v: &FrameValue) -> bool {
    matches!(v, FrameValue::Int(_))
}

#[inline]
pub(super) const fn is_long(v: &FrameValue) -> bool {
    matches!(v, FrameValue::Long(_))
}

#[inline]
pub(super) const fn is_float(v: &FrameValue) -> bool {
    matches!(v, FrameValue::Float(_))
}

#[inline]
pub(super) const fn is_double(v: &FrameValue) -> bool {
    matches!(v, FrameValue::Double(_))
}

#[inline]
pub(super) const fn is_object(v: &FrameValue) -> bool {
    matches!(v, FrameValue::Object(_))
}

#[cold]
#[inline(never)]
pub(super) fn invalid_operand_error(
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
pub(super) fn invalid_array_type_error(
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
pub(super) fn fault_local_load(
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
pub(super) fn fault_pop_type(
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
pub(super) fn fault_binary_type(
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
pub(super) fn fault_long_shift_type(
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
pub(super) fn fault_div_by_zero() -> OpsExit {
    OpsExit::Fault(ArithmeticException("/ by zero".to_owned()).into())
}

#[cold]
#[inline(never)]
pub(super) fn fault_npe() -> OpsExit {
    OpsExit::Fault(NullPointerException(None).into())
}

#[cold]
#[inline(never)]
pub(super) fn fault_aioob(index: i32, length: usize) -> OpsExit {
    OpsExit::Fault(ArrayIndexOutOfBoundsException { index, length }.into())
}

#[cold]
#[inline(never)]
pub(super) fn fault_invalid_pc(frame: &Frame, cursor: usize) -> OpsExit {
    let pc = frame
        .method()
        .instruction_offset(cursor)
        .unwrap_or_else(|| frame.invalid_program_counter_raw());
    OpsExit::Fatal(InvalidProgramCounter(pc))
}

#[cold]
#[inline(never)]
pub(super) fn fault_array_load_prim<T: AtomicPrimitiveElement>(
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
pub(super) fn fault_array_load_byte(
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
pub(super) fn fault_array_load_ref(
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
pub(super) fn fault_array_store_prim<T: AtomicPrimitiveElement>(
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
pub(super) fn fault_array_store_byte(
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
pub(super) fn invalid_branch_target(frame: &Frame, cursor: usize) -> crate::Error {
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
pub(super) fn resolve_slow_tableswitch(frame: &Frame, cursor: usize, key: i32) -> Result<usize> {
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
pub(super) fn resolve_slow_lookupswitch(frame: &Frame, cursor: usize, key: i32) -> Result<usize> {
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
pub(super) fn execute_getfield_slow(
    resolved: &ResolvedFieldRef,
    gc: &Arc<GarbageCollector>,
    href: HeapRef,
) -> Result<Value> {
    let obj = GcObject::from_heap_ref_rooted(gc, href).ok_or(NullPointerException(None))?;
    let object = obj.as_object_view()?;
    resolved.get(&object)
}

#[cold]
#[inline(never)]
pub(super) fn execute_putfield_slow(
    resolved: &ResolvedFieldRef,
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
pub(super) fn execute_putstatic_slow(
    resolved: &ResolvedFieldRef,
    gc: &Arc<GarbageCollector>,
    fv: FrameValue,
) -> Result<()> {
    let rooted = fv.into_value(Some(gc), None);
    resolved.put_static(rooted)
}

/// Executes a zero-refcount borrowed `SyncFast` / `AsyncFast` intrinsic directly inside
/// `execute_fast_ops` without releasing `Thread.stack`, boxing futures, or rooting `Value`s.
///
/// Kept `#[inline(never)]` so the `[BorrowedValue; 8]` scratch buffer never enlarges
/// `execute_fast_ops`'s hot register-resident stack frame.
#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    reason = "inline fast intrinsic dispatch borrows stack slots and metadata directly"
)]
pub(super) fn try_exec_inline_fast_intrinsic(
    ctx: &FastExecCtx<'_>,
    intrinsic: Option<BoundIntrinsic>,
    class: &Arc<Class>,
    method: &Arc<Method>,
    stack_slots: &mut [FrameValue],
    sp: &mut usize,
    arg_count: usize,
    has_return_type: bool,
) -> Option<std::result::Result<(), crate::Error>> {
    if !ctx.cfg.allow_inline_intrinsics || arg_count > 8 {
        return None;
    }
    let Some(BoundIntrinsic::Builtin(
        IntrinsicMethod::SyncFast { try_fast, .. } | IntrinsicMethod::AsyncFast { try_fast, .. },
    )) = intrinsic
    else {
        return None;
    };
    if method.is_scoped_memory_access()
        || method
            .access_flags()
            .contains(MethodAccessFlags::SYNCHRONIZED)
        || (class.name() == "java/lang/Throwable" && method.name() == "fillInStackTrace")
    {
        return None;
    }
    let thread_arc = ctx.thread_arc?;
    let start = sp.checked_sub(arg_count)?;
    let args = stack_slots.get(start..*sp)?;
    match flat_fast::try_call_fast_intrinsic_raw(ctx.gc, thread_arc, try_fast, args) {
        Ok(Some(ret_fv)) => {
            #[cfg(feature = "execution-profile")]
            ctx.vm.execution_recorder.intrinsic(class, method);
            #[cfg(not(feature = "execution-profile"))]
            let _ = (class, method);
            *sp = start;
            if has_return_type {
                let Some(slot) = stack_slots.get_mut(*sp) else {
                    return Some(Err(OperandStackOverflow));
                };
                *slot = ret_fv;
                *sp += 1;
            }
            Some(Ok(()))
        }
        Ok(None) => None,
        Err(err) => {
            *sp = start;
            Some(Err(err))
        }
    }
}

#[cold]
#[inline(never)]
pub(super) fn build_non_inline_resolved_call(
    resolution: &ResolvedMethodRef,
    arg_count: usize,
    allow_inline_intrinsics: bool,
) -> OpsExit {
    if allow_inline_intrinsics
        && let Some(BoundIntrinsic::Builtin(
            IntrinsicMethod::Sync(func) | IntrinsicMethod::SyncFast { fallback: func, .. },
        )) = resolution.intrinsic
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
pub(super) fn build_non_inline_special_call(
    target: &SpecialTarget,
    arg_count: usize,
    has_return_type: bool,
    allow_inline_intrinsics: bool,
) -> OpsExit {
    if allow_inline_intrinsics
        && let Some(BoundIntrinsic::Builtin(
            IntrinsicMethod::Sync(func) | IntrinsicMethod::SyncFast { fallback: func, .. },
        )) = target.intrinsic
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
pub(super) fn build_non_inline_receiver_call(
    target: &ReceiverTarget,
    arg_count: usize,
    has_return_type: bool,
    allow_inline_intrinsics: bool,
) -> OpsExit {
    if allow_inline_intrinsics
        && let Some(BoundIntrinsic::Builtin(
            IntrinsicMethod::Sync(func) | IntrinsicMethod::SyncFast { fallback: func, .. },
        )) = target.intrinsic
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
pub(super) fn exec_newarray(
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
pub(super) fn exec_anewarray(
    ctx: &FastExecCtx<'_>,
    stack_slots: &mut [FrameValue],
    sp: &mut usize,
    cp_idx: u16,
) -> Option<OpsExit> {
    if ctx.refs.alloc_refs.is_invalidated() {
        return Some(OpsExit::Async(Instruction::Anewarray(cp_idx)));
    }
    let Some(entry) = ctx.refs.alloc_refs.get(cp_idx) else {
        return Some(OpsExit::Async(Instruction::Anewarray(cp_idx)));
    };
    let Some(&(type_id, _)) = entry.ref_array() else {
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
pub(super) fn exec_checkcast(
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
    if !ctx.refs.alloc_refs.is_invalidated()
        && let Some(entry) = ctx.refs.alloc_refs.get(cp_idx)
        && let Some(check) = entry.type_check()
        && flat_fast::matches_type_check_sync(ctx.gc, check, href) == Some(true)
    {
        return None;
    }
    Some(OpsExit::Async(Instruction::Checkcast(cp_idx)))
}

#[inline(never)]
pub(super) fn exec_instanceof(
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
    if !ctx.refs.alloc_refs.is_invalidated()
        && let Some(entry) = ctx.refs.alloc_refs.get(cp_idx)
        && let Some(check) = entry.type_check()
        && let Some(matched) = flat_fast::matches_type_check_sync(ctx.gc, check, href)
    {
        *slot = FrameValue::Int(i32::from(matched));
        return None;
    }
    Some(OpsExit::Async(Instruction::Instanceof(cp_idx)))
}

pub(super) enum ColdResolveOutcome {
    Fallback,
    Retry,
    Completed,
}

#[inline]
#[expect(
    clippy::too_many_lines,
    reason = "handles cached ldc hits plus synchronous cold String/Class mirror lookups"
)]
pub(super) fn try_sync_ldc_cached(
    vm: &VM,
    frame: &Frame,
    refs: &ClassRefBundle,
    state: &mut FrameState,
    cursor: usize,
    cp_idx: u16,
) -> Result<bool> {
    let table = if let Some(table) = refs.resolved_constants.get() {
        if table.is_invalidated() {
            return Ok(false);
        }
        Some(table)
    } else if let Some(table) = vm
        .resolved_constants
        .try_for_class_file(frame.class(), frame.method().class_file())
    {
        if table.is_invalidated() {
            return Ok(false);
        }
        let cached = refs.resolved_constants.get_or_init(|| table);
        if cached.is_invalidated() {
            return Ok(false);
        }
        Some(cached)
    } else {
        None
    };
    if let Some(table) = table
        && let Some(entry) = table.get(cp_idx).and_then(OnceLock::get)
        && let Ok(chv) = entry.as_ref()
    {
        if let ristretto_classloader::ClassHeapValue::Strong(Value::Object(Some(obj))) = chv {
            let sp = state.stack.sp();
            let Some(slot) = state.stack.raw_slots_mut().get_mut(sp) else {
                return Err(OperandStackOverflow);
            };
            *slot = FrameValue::Object(obj.heap_ref());
            state.stack.set_sp(sp + 1);
            frame.set_instruction_index(cursor + 1);
            return Ok(true);
        }
        if let Some(value) = chv.to_value() {
            state.stack.push(value)?;
            frame.set_instruction_index(cursor + 1);
            return Ok(true);
        }
        return Ok(false);
    }

    // Cold constant-pool miss: resolve already-interned `String` or already-canonical `Class`
    // mirrors synchronously without leaving `run_fast_sync_loop` or pinning `ActiveFrame`.
    let caller = frame.class();
    if caller.has_constant_pool_patches() {
        return Ok(false);
    }
    let cp = frame.constant_pool();
    match cp.get(cp_idx) {
        Some(ristretto_classfile::Constant::String(utf8_idx)) => {
            let Ok(utf8) = cp.try_get_utf8(*utf8_idx) else {
                return Ok(false);
            };
            let Some(value) = vm.string_pool().try_intern_java_str_sync(vm, utf8) else {
                return Ok(false);
            };
            let Value::Object(Some(obj)) = &value else {
                return Ok(false);
            };
            let table = refs.resolved_constants.get_or_init(|| {
                vm.resolved_constants
                    .for_class_file(caller, frame.method().class_file())
            });
            if table.is_invalidated() {
                return Ok(false);
            }
            let href = obj.heap_ref();
            let sp = state.stack.sp();
            let Some(slot) = state.stack.raw_slots_mut().get_mut(sp) else {
                return Err(OperandStackOverflow);
            };
            *slot = FrameValue::Object(href);
            state.stack.set_sp(sp + 1);
            if let Some(entry) = table.get(cp_idx) {
                let _ = entry.get_or_init(|| {
                    Box::new(Ok(ristretto_classloader::ClassHeapValue::from_value(
                        caller.is_unloadable(),
                        value,
                    )))
                });
            }
            frame.set_instruction_index(cursor + 1);
            Ok(true)
        }
        Some(ristretto_classfile::Constant::Class(cls_idx)) => {
            let Ok(class_name) = cp.try_get_utf8(*cls_idx) else {
                return Ok(false);
            };
            let Some(target) = crate::instruction::method_resolver::try_resolve_symbolic_class_sync(
                vm, caller, class_name,
            ) else {
                return Ok(false);
            };
            if !target.is_mirror_registered() {
                return Ok(false);
            }
            let Ok(Some(value)) = target.object() else {
                return Ok(false);
            };
            let Value::Object(Some(mirror)) = &value else {
                return Ok(false);
            };
            if *vm.java_class_file_version() > ristretto_classfile::JAVA_8 {
                let expected = target.canonical_module_header();
                if expected.is_null() {
                    return Ok(false);
                }
                let Ok(view) = value.as_object_ref() else {
                    return Ok(false);
                };
                let Some(mod_slot) = vm.class_module_slot(view.class()) else {
                    return Ok(false);
                };
                let Ok(Value::Object(Some(current_mod))) = view.value_at_slot(mod_slot) else {
                    return Ok(false);
                };
                if current_mod.header_ptr() != expected {
                    return Ok(false);
                }
            }
            let table = if vm.is_initializing() {
                None
            } else {
                let table = refs.resolved_constants.get_or_init(|| {
                    vm.resolved_constants
                        .for_class_file(caller, frame.method().class_file())
                });
                if table.is_invalidated() {
                    return Ok(false);
                }
                Some(table)
            };
            let href = mirror.heap_ref();
            let sp = state.stack.sp();
            let Some(slot) = state.stack.raw_slots_mut().get_mut(sp) else {
                return Err(OperandStackOverflow);
            };
            *slot = FrameValue::Object(href);
            state.stack.set_sp(sp + 1);
            if let Some(table) = table
                && let Some(entry) = table.get(cp_idx)
            {
                let _ = entry.get_or_init(|| {
                    Box::new(Ok(ristretto_classloader::ClassHeapValue::from_value(
                        caller.is_unloadable(),
                        value,
                    )))
                });
            }
            frame.set_instruction_index(cursor + 1);
            Ok(true)
        }
        _ => Ok(false),
    }
}

#[cold]
#[inline(never)]
#[expect(
    clippy::too_many_lines,
    reason = "synchronously resolves cold invoke sites and populates receiver caches"
)]
fn try_resolve_cold_invoke_sync(
    vm: &VM,
    gc: &Arc<GarbageCollector>,
    frame: &Frame,
    refs: &ClassRefBundle,
    state: &FrameState,
    cp_idx: u16,
    kind: InvokeKind,
) -> ColdResolveOutcome {
    if refs.method_refs.is_invalidated() {
        return ColdResolveOutcome::Fallback;
    }
    let Some(entry) = refs.method_refs.get(cp_idx) else {
        return ColdResolveOutcome::Fallback;
    };
    let was_resolved = entry.get(kind).is_some();
    let resolution = if let Some(res) = entry.get(kind) {
        res.clone()
    } else if let Some(res) = crate::instruction::method_resolver::try_resolve_method_ref_sync(
        vm,
        frame.class(),
        frame.class_file(),
        entry,
        cp_idx,
        kind,
    ) {
        res
    } else {
        return ColdResolveOutcome::Fallback;
    };
    if resolution.has_call_site_type() {
        return ColdResolveOutcome::Fallback;
    }
    match kind {
        InvokeKind::Static => {
            if !was_resolved && matches!(resolution.declaring_class.is_initialized(), Ok(true)) {
                ColdResolveOutcome::Retry
            } else {
                ColdResolveOutcome::Fallback
            }
        }
        InvokeKind::Special => {
            if was_resolved {
                ColdResolveOutcome::Fallback
            } else {
                ColdResolveOutcome::Retry
            }
        }
        InvokeKind::Virtual | InvokeKind::Interface => {
            if kind == InvokeKind::Virtual && resolution.method.is_private() {
                return if was_resolved {
                    ColdResolveOutcome::Fallback
                } else {
                    ColdResolveOutcome::Retry
                };
            }
            let arg_count = resolution.param_count + 1;
            let sp = state.stack.sp();
            let Some(recv_idx) = sp.checked_sub(arg_count) else {
                return ColdResolveOutcome::Fallback;
            };
            let Some(&FrameValue::Object(href)) = state.stack.raw_live_slice().get(recv_idx) else {
                return ColdResolveOutcome::Fallback;
            };
            if href.is_null() {
                return ColdResolveOutcome::Fallback;
            }
            let tid = flat_fast::header_type_id(href);
            if resolution.dispatch.get_slot_by_type_id(tid).is_some() {
                return ColdResolveOutcome::Fallback;
            }
            let Some(receiver_class) = flat_fast::header_class(gc, href) else {
                return ColdResolveOutcome::Fallback;
            };
            if receiver_class.is_interface()
                || resolution
                    .dispatch
                    .get_slot_by_ref(&receiver_class)
                    .is_some()
            {
                return ColdResolveOutcome::Fallback;
            }
            if kind == InvokeKind::Interface
                && !matches!(
                    ristretto_types::is_assignable_from_sync(
                        &resolution.referenced_class,
                        &receiver_class,
                    ),
                    Ok(Some(true))
                )
            {
                return ColdResolveOutcome::Fallback;
            }
            let resolved = ristretto_classloader::ResolvedMethod {
                declaring_class: resolution.declaring_class.clone(),
                method: resolution.method.clone(),
            };
            let Ok(selected) = receiver_class.select_method(&resolved) else {
                return ColdResolveOutcome::Fallback;
            };
            if selected.method.is_static() || selected.method.is_abstract() {
                return ColdResolveOutcome::Fallback;
            }
            if kind == InvokeKind::Interface
                && !selected.method.is_public()
                && !selected.method.is_private()
            {
                return ColdResolveOutcome::Fallback;
            }
            let Ok(intrinsic) = vm
                .method_registry()
                .bind(selected.declaring_class.name(), &selected.method)
            else {
                return ColdResolveOutcome::Fallback;
            };
            let can_inline_interpret =
                crate::method_ref_cache::method_can_inline_interpret(&selected.method, intrinsic);
            resolution.dispatch.store(ReceiverTarget {
                receiver_type_id: tid,
                receiver_class: receiver_class.clone(),
                class: selected.declaring_class,
                method: selected.method,
                intrinsic,
                can_inline_interpret,
            });
            // Only retry when guaranteed to hit in the 4-slot receiver cache (never loop on
            // megamorphic sites or unloadable receiver classes).
            if resolution.dispatch.get_slot_by_type_id(tid).is_some()
                || resolution
                    .dispatch
                    .get_slot_by_ref(&receiver_class)
                    .is_some()
            {
                ColdResolveOutcome::Retry
            } else {
                ColdResolveOutcome::Fallback
            }
        }
    }
}

#[cold]
#[inline(never)]
#[expect(
    clippy::too_many_lines,
    reason = "synchronously resolves cold new/anewarray/checkcast/instanceof/aastore sites"
)]
fn try_resolve_cold_type_or_alloc_sync(
    vm: &VM,
    gc: &Arc<GarbageCollector>,
    frame: &Frame,
    refs: &ClassRefBundle,
    state: &mut FrameState,
    cursor: usize,
    inst: &Instruction,
) -> ColdResolveOutcome {
    match *inst {
        Instruction::New(cp_idx) => {
            if refs.alloc_refs.is_invalidated() {
                return ColdResolveOutcome::Fallback;
            }
            let Some(entry) = refs.alloc_refs.get(cp_idx) else {
                return ColdResolveOutcome::Fallback;
            };
            // Only resolve once (`None -> Some`); if already cached, exit was due to TLAB full
            // or Reference subclass flags and must fall back to async allocation.
            if entry.instance().is_some() {
                return ColdResolveOutcome::Fallback;
            }
            let Ok(name) = frame.constant_pool().try_get_class(cp_idx) else {
                return ColdResolveOutcome::Fallback;
            };
            let Some(class) = crate::instruction::method_resolver::try_resolve_symbolic_class_sync(
                vm,
                frame.class(),
                name,
            ) else {
                return ColdResolveOutcome::Fallback;
            };
            if crate::instruction::check_new_target(&class).is_err()
                || !matches!(class.is_initialized(), Ok(true))
            {
                return ColdResolveOutcome::Fallback;
            }
            let (Ok(type_id), Ok(layout)) = (class.gc_type_id(gc), class.instance_layout()) else {
                return ColdResolveOutcome::Fallback;
            };
            let size = layout.instance_size as usize;
            let extra_flags = if layout.reference_kind.is_some() {
                ristretto_gc::IS_REFERENCE_BIT
            } else {
                0
            };
            entry.set_instance((type_id, size, extra_flags, class));
            if extra_flags == 0 && size <= ristretto_gc::arena::MAX_IMMIX_OBJECT_SIZE {
                ColdResolveOutcome::Retry
            } else {
                ColdResolveOutcome::Fallback
            }
        }
        Instruction::Anewarray(cp_idx) => {
            if refs.alloc_refs.is_invalidated() {
                return ColdResolveOutcome::Fallback;
            }
            let Some(entry) = refs.alloc_refs.get(cp_idx) else {
                return ColdResolveOutcome::Fallback;
            };
            if entry.ref_array().is_some() {
                return ColdResolveOutcome::Fallback;
            }
            let Ok(name) = frame.constant_pool().try_get_class(cp_idx) else {
                return ColdResolveOutcome::Fallback;
            };
            let Some(component) =
                crate::instruction::method_resolver::try_resolve_symbolic_class_sync(
                    vm,
                    frame.class(),
                    name,
                )
            else {
                return ColdResolveOutcome::Fallback;
            };
            let array_name_str = if component.is_array() {
                ["[", component.name()].concat()
            } else {
                ["[L", component.name(), ";"].concat()
            };
            let Ok(array_name) = ristretto_classfile::JavaStr::try_from_str(&array_name_str) else {
                return ColdResolveOutcome::Fallback;
            };
            let array_class = match component.class_loader() {
                Ok(Some(loader)) => loader.find_loaded_local_sync(array_name),
                Ok(None) => vm.root_class_loader().find_loaded_local_sync(array_name),
                Err(_) => return ColdResolveOutcome::Fallback,
            };
            let Some(array_class) = array_class else {
                return ColdResolveOutcome::Fallback;
            };
            if !array_class.is_linked() {
                return ColdResolveOutcome::Fallback;
            }
            let Ok(type_id) = array_class.gc_type_id(gc) else {
                return ColdResolveOutcome::Fallback;
            };
            entry.set_ref_array((type_id, array_class));
            ColdResolveOutcome::Retry
        }
        Instruction::Checkcast(cp_idx) => {
            let Some(top) = state.stack.sp().checked_sub(1) else {
                return ColdResolveOutcome::Fallback;
            };
            let Some(&FrameValue::Object(href)) = state.stack.raw_live_slice().get(top) else {
                return ColdResolveOutcome::Fallback;
            };
            if href.is_null() {
                return ColdResolveOutcome::Fallback;
            }
            let Ok(name) = frame.constant_pool().try_get_class(cp_idx) else {
                return ColdResolveOutcome::Fallback;
            };
            let Some(target) = crate::instruction::method_resolver::try_resolve_symbolic_class_sync(
                vm,
                frame.class(),
                name,
            ) else {
                return ColdResolveOutcome::Fallback;
            };
            if !refs.alloc_refs.is_invalidated()
                && let Some(entry) = refs.alloc_refs.get(cp_idx)
            {
                crate::instruction::cache_type_check_entry(entry, &target, gc);
            }
            let Some(obj_class) = flat_fast::header_class(gc, href) else {
                return ColdResolveOutcome::Fallback;
            };
            if matches!(
                ristretto_types::is_assignable_from_sync(&target, &obj_class),
                Ok(Some(true))
            ) {
                frame.set_instruction_index(cursor + 1);
                ColdResolveOutcome::Completed
            } else {
                ColdResolveOutcome::Fallback
            }
        }
        Instruction::Instanceof(cp_idx) => {
            let Some(top) = state.stack.sp().checked_sub(1) else {
                return ColdResolveOutcome::Fallback;
            };
            let Some(&FrameValue::Object(href)) = state.stack.raw_live_slice().get(top) else {
                return ColdResolveOutcome::Fallback;
            };
            if href.is_null() {
                return ColdResolveOutcome::Fallback;
            }
            let Ok(name) = frame.constant_pool().try_get_class(cp_idx) else {
                return ColdResolveOutcome::Fallback;
            };
            let Some(target) = crate::instruction::method_resolver::try_resolve_symbolic_class_sync(
                vm,
                frame.class(),
                name,
            ) else {
                return ColdResolveOutcome::Fallback;
            };
            if !refs.alloc_refs.is_invalidated()
                && let Some(entry) = refs.alloc_refs.get(cp_idx)
            {
                crate::instruction::cache_type_check_entry(entry, &target, gc);
            }
            let Some(obj_class) = flat_fast::header_class(gc, href) else {
                return ColdResolveOutcome::Fallback;
            };
            let Ok(Some(matched)) = ristretto_types::is_assignable_from_sync(&target, &obj_class)
            else {
                return ColdResolveOutcome::Fallback;
            };
            if let Some(slot) = state.stack.raw_slots_mut().get_mut(top) {
                *slot = FrameValue::Int(i32::from(matched));
                frame.set_instruction_index(cursor + 1);
                ColdResolveOutcome::Completed
            } else {
                ColdResolveOutcome::Fallback
            }
        }
        Instruction::Aastore => {
            let sp = state.stack.sp();
            let Some(base) = sp.checked_sub(3) else {
                return ColdResolveOutcome::Fallback;
            };
            let Some(
                [
                    FrameValue::Object(arr_href),
                    FrameValue::Int(index),
                    FrameValue::Object(val_href),
                ],
            ) = state.stack.raw_live_slice().get(base..sp)
            else {
                return ColdResolveOutcome::Fallback;
            };
            if flat_fast::try_write_ref_elem_subtype(gc, *arr_href, *index, *val_href) {
                state.stack.set_sp(base);
                frame.set_instruction_index(cursor + 1);
                ColdResolveOutcome::Completed
            } else {
                ColdResolveOutcome::Fallback
            }
        }
        _ => ColdResolveOutcome::Fallback,
    }
}

/// Resolves cold field, method, receiver-dispatch, allocation, type-check, and subtype `aastore`
/// sites synchronously inside `run_fast_sync_loop` whenever all target classes are already loaded
/// and linked, avoiding `ActiveFrame` pinning, stack unlock/relock, and async future boxing.
#[cold]
#[inline(never)]
pub(super) fn try_resolve_cold_site_sync(
    vm: &VM,
    gc: &Arc<GarbageCollector>,
    frame: &Frame,
    refs: &ClassRefBundle,
    state: &mut FrameState,
    cursor: usize,
    inst: &Instruction,
) -> ColdResolveOutcome {
    match *inst {
        Instruction::Getfield(cp_idx) | Instruction::Putfield(cp_idx) => {
            if crate::jvmti::any_field_watches_active() || refs.field_refs.is_invalidated() {
                return ColdResolveOutcome::Fallback;
            }
            let Some(entry) = refs.field_refs.get(cp_idx) else {
                return ColdResolveOutcome::Fallback;
            };
            if entry.get().is_some() {
                return ColdResolveOutcome::Fallback;
            }
            if crate::field_ref_cache::try_resolve_field_ref_sync(
                vm,
                frame.class(),
                frame.class_file(),
                entry,
                cp_idx,
            )
            .is_some()
            {
                ColdResolveOutcome::Retry
            } else {
                ColdResolveOutcome::Fallback
            }
        }
        Instruction::Getstatic(cp_idx) | Instruction::Putstatic(cp_idx) => {
            if crate::jvmti::any_field_watches_active() || refs.field_refs.is_invalidated() {
                return ColdResolveOutcome::Fallback;
            }
            let Some(entry) = refs.field_refs.get(cp_idx) else {
                return ColdResolveOutcome::Fallback;
            };
            if entry.get().is_some() {
                return ColdResolveOutcome::Fallback;
            }
            let Some(resolved) = crate::field_ref_cache::try_resolve_field_ref_sync(
                vm,
                frame.class(),
                frame.class_file(),
                entry,
                cp_idx,
            ) else {
                return ColdResolveOutcome::Fallback;
            };
            if matches!(resolved.declaring_class.is_initialized(), Ok(true)) {
                ColdResolveOutcome::Retry
            } else {
                ColdResolveOutcome::Fallback
            }
        }
        Instruction::Invokestatic(cp_idx) => {
            try_resolve_cold_invoke_sync(vm, gc, frame, refs, state, cp_idx, InvokeKind::Static)
        }
        Instruction::Invokespecial(cp_idx) => {
            try_resolve_cold_invoke_sync(vm, gc, frame, refs, state, cp_idx, InvokeKind::Special)
        }
        Instruction::Invokevirtual(cp_idx) => {
            try_resolve_cold_invoke_sync(vm, gc, frame, refs, state, cp_idx, InvokeKind::Virtual)
        }
        Instruction::Invokeinterface(cp_idx, _) => {
            try_resolve_cold_invoke_sync(vm, gc, frame, refs, state, cp_idx, InvokeKind::Interface)
        }
        Instruction::New(_)
        | Instruction::Anewarray(_)
        | Instruction::Checkcast(_)
        | Instruction::Instanceof(_)
        | Instruction::Aastore => {
            try_resolve_cold_type_or_alloc_sync(vm, gc, frame, refs, state, cursor, inst)
        }
        _ => ColdResolveOutcome::Fallback,
    }
}

#[cold]
#[inline(never)]
#[expect(
    clippy::cast_possible_truncation,
    reason = "jsr operand is a 16-bit displacement when op.aux == 3"
)]
pub(super) fn exec_cold_op(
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
                Ok(InstructionResult::Sync(ExecutionResult::Continue)) => {
                    frame.set_instruction_index(cursor + 1);
                    Ok(None)
                }
                Ok(InstructionResult::Sync(ExecutionResult::ContinueAtInstruction(next))) => {
                    frame.set_instruction_index(next);
                    Ok(None)
                }
                Ok(InstructionResult::Async(inst)) => Ok(Some(inst)),
                Ok(InstructionResult::Sync(other)) => {
                    Err(InternalError(format!("Unexpected ldc result: {other:?}")))
                }
                Err(err) => Err(err),
            }
        }
        FastOpcode::Ldc2Slow => match ldc2_w(frame, &mut state.stack, op.u16_arg) {
            Ok(InstructionResult::Sync(_)) => {
                frame.set_instruction_index(cursor + 1);
                Ok(None)
            }
            Ok(InstructionResult::Async(inst)) => Ok(Some(inst)),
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
