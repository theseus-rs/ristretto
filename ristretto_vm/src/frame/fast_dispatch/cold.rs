//! Cold, slow-path, and fault-construction helpers for the synchronous fast-dispatch interpreter.

use super::{FastExecCtx, OpsExit};
use crate::Error::{
    InternalError, InvalidLocalVariable, InvalidLocalVariableIndex, InvalidOperand,
    InvalidProgramCounter, InvalidStackValue, OperandStackUnderflow,
};
use crate::JavaError::{
    ArithmeticException, ArrayIndexOutOfBoundsException, NegativeArraySizeException,
    NullPointerException,
};
use crate::Result;
use crate::field_ref_cache::ResolvedFieldRef;
use crate::flat_fast;
use crate::frame::{
    CallParameters, ExecutionResult, Frame, FrameState, InstructionResult, IntrinsicBinding,
    MethodCall,
};
use crate::instruction::{athrow, goto_w, jsr, jsr_w, ldc, ldc_w, ldc2_w, ret_w};
use crate::intrinsic_methods::{BoundIntrinsic, IntrinsicMethod};
use crate::local_variables::FrameValue;
use crate::method_ref_cache::{ReceiverTarget, ResolvedMethodRef, SpecialTarget};
use ristretto_classfile::attributes::{ArrayType, Instruction};
use ristretto_classfile::{BaseType, MethodAccessFlags};
use ristretto_classloader::gc_object::{flat_array_alloc_size, primitive_array_type_info};
use ristretto_classloader::{
    AtomicPrimitiveElement, FastArrayAccess, FastOp, FastOpcode, GcObject, Value,
};
use ristretto_gc::{GarbageCollector, HeapRef};
use std::sync::Arc;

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

#[cold]
#[inline(never)]
pub(super) fn build_non_inline_resolved_call(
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
pub(super) fn build_non_inline_special_call(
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
pub(super) fn build_non_inline_receiver_call(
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
    if let Some(entry) = ctx.refs.alloc_refs.get(cp_idx)
        && let Some(check) = entry.type_check.get()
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
    if let Some(entry) = ctx.refs.alloc_refs.get(cp_idx)
        && let Some(check) = entry.type_check.get()
        && let Some(matched) = flat_fast::matches_type_check_sync(ctx.gc, check, href)
    {
        *slot = FrameValue::Int(i32::from(matched));
        return None;
    }
    Some(OpsExit::Async(Instruction::Instanceof(cp_idx)))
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
