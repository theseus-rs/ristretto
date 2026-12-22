//! Inlined opcode-family handlers extracted from [`super::execute_fast_ops`] with
//! `#[inline(always)]` so interpreter throughput and register allocation stay identical.

use super::cold::{
    build_non_inline_receiver_call, build_non_inline_resolved_call, build_non_inline_special_call,
    fault_aioob, fault_array_load_byte, fault_array_load_prim, fault_array_load_ref,
    fault_array_store_byte, fault_array_store_prim, fault_binary_type, fault_div_by_zero,
    fault_long_shift_type, fault_npe, fault_pop_type, is_double, is_float, is_int, is_long,
    try_exec_inline_fast_intrinsic,
};
use super::{FastExecCtx, InlineTargetKind, OpsExit};
use crate::Error::{InternalError, OperandStackUnderflow};
use crate::flat_fast;
use crate::local_variables::FrameValue;
use crate::method_ref_cache::InvokeKind;
use ristretto_classfile::attributes::Instruction;
use ristretto_classloader::{FastArrayAccess, FastOp, FastOpcode, FastRefStore};
use ristretto_gc::{
    TYPE_ID_CHAR_ARRAY, TYPE_ID_DOUBLE_ARRAY, TYPE_ID_FLOAT_ARRAY, TYPE_ID_INT_ARRAY,
    TYPE_ID_LONG_ARRAY, TYPE_ID_SHORT_ARRAY,
};
use std::cmp::Ordering as CmpOrdering;

pub(super) enum InvokeStep {
    #[cfg(not(feature = "execution-profile"))]
    ElidedObjectInit,
    FastIntrinsicOk,
    Exit(OpsExit),
}

#[expect(
    clippy::inline_always,
    clippy::too_many_lines,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "Inline array load/store dispatch directly into execute_fast_ops hot loop"
)]
#[inline(always)]
pub(super) fn exec_array_op(
    op: FastOpcode,
    stack_slots: &mut [FrameValue],
    sp: &mut usize,
    ctx: &FastExecCtx<'_>,
) -> Option<OpsExit> {
    match op {
        FastOpcode::Iaload => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([arr_slot, idx_slot]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Object(href), &mut FrameValue::Int(index)) =
                (&mut *arr_slot, &mut *idx_slot)
                && !href.is_null()
                && let FastArrayAccess::Ok(value) =
                    flat_fast::read_prim_elem::<i32>(href, TYPE_ID_INT_ARRAY, index)
            {
                *arr_slot = FrameValue::Int(value);
                *sp = base + 1;
            } else {
                return Some(fault_array_load_prim::<i32>(
                    sp,
                    base,
                    arr_slot,
                    idx_slot,
                    TYPE_ID_INT_ARRAY,
                    "int array",
                    ctx.gc,
                ));
            }
        }
        FastOpcode::Laload => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([arr_slot, idx_slot]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Object(href), &mut FrameValue::Int(index)) =
                (&mut *arr_slot, &mut *idx_slot)
                && !href.is_null()
                && let FastArrayAccess::Ok(value) =
                    flat_fast::read_prim_elem::<i64>(href, TYPE_ID_LONG_ARRAY, index)
            {
                *arr_slot = FrameValue::Long(value);
                *sp = base + 1;
            } else {
                return Some(fault_array_load_prim::<i64>(
                    sp,
                    base,
                    arr_slot,
                    idx_slot,
                    TYPE_ID_LONG_ARRAY,
                    "long array",
                    ctx.gc,
                ));
            }
        }
        FastOpcode::Faload => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([arr_slot, idx_slot]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Object(href), &mut FrameValue::Int(index)) =
                (&mut *arr_slot, &mut *idx_slot)
                && !href.is_null()
                && let FastArrayAccess::Ok(bits) =
                    flat_fast::read_prim_elem::<u32>(href, TYPE_ID_FLOAT_ARRAY, index)
            {
                *arr_slot = FrameValue::Float(f32::from_bits(bits));
                *sp = base + 1;
            } else {
                return Some(fault_array_load_prim::<u32>(
                    sp,
                    base,
                    arr_slot,
                    idx_slot,
                    TYPE_ID_FLOAT_ARRAY,
                    "float array",
                    ctx.gc,
                ));
            }
        }
        FastOpcode::Daload => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([arr_slot, idx_slot]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Object(href), &mut FrameValue::Int(index)) =
                (&mut *arr_slot, &mut *idx_slot)
                && !href.is_null()
                && let FastArrayAccess::Ok(bits) =
                    flat_fast::read_prim_elem::<u64>(href, TYPE_ID_DOUBLE_ARRAY, index)
            {
                *arr_slot = FrameValue::Double(f64::from_bits(bits));
                *sp = base + 1;
            } else {
                return Some(fault_array_load_prim::<u64>(
                    sp,
                    base,
                    arr_slot,
                    idx_slot,
                    TYPE_ID_DOUBLE_ARRAY,
                    "double array",
                    ctx.gc,
                ));
            }
        }
        FastOpcode::Aaload => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([arr_slot, idx_slot]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Object(href), &mut FrameValue::Int(index)) =
                (&mut *arr_slot, &mut *idx_slot)
                && !href.is_null()
                && let FastArrayAccess::Ok(elem) = flat_fast::read_ref_elem(ctx.gc, href, index)
            {
                *arr_slot = FrameValue::Object(elem);
                *sp = base + 1;
            } else {
                return Some(fault_array_load_ref(sp, base, arr_slot, idx_slot, ctx.gc));
            }
        }
        FastOpcode::Baload => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([arr_slot, idx_slot]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Object(href), &mut FrameValue::Int(index)) =
                (&mut *arr_slot, &mut *idx_slot)
                && !href.is_null()
                && let FastArrayAccess::Ok(value) = flat_fast::read_byte_elem(href, index)
            {
                *arr_slot = FrameValue::Int(i32::from(value));
                *sp = base + 1;
            } else {
                return Some(fault_array_load_byte(sp, base, arr_slot, idx_slot, ctx.gc));
            }
        }
        FastOpcode::Caload => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([arr_slot, idx_slot]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Object(href), &mut FrameValue::Int(index)) =
                (&mut *arr_slot, &mut *idx_slot)
                && !href.is_null()
                && let FastArrayAccess::Ok(value) =
                    flat_fast::read_prim_elem::<u16>(href, TYPE_ID_CHAR_ARRAY, index)
            {
                *arr_slot = FrameValue::Int(i32::from(value));
                *sp = base + 1;
            } else {
                return Some(fault_array_load_prim::<u16>(
                    sp,
                    base,
                    arr_slot,
                    idx_slot,
                    TYPE_ID_CHAR_ARRAY,
                    "char array",
                    ctx.gc,
                ));
            }
        }
        FastOpcode::Saload => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([arr_slot, idx_slot]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Object(href), &mut FrameValue::Int(index)) =
                (&mut *arr_slot, &mut *idx_slot)
                && !href.is_null()
                && let FastArrayAccess::Ok(value) =
                    flat_fast::read_prim_elem::<i16>(href, TYPE_ID_SHORT_ARRAY, index)
            {
                *arr_slot = FrameValue::Int(i32::from(value));
                *sp = base + 1;
            } else {
                return Some(fault_array_load_prim::<i16>(
                    sp,
                    base,
                    arr_slot,
                    idx_slot,
                    TYPE_ID_SHORT_ARRAY,
                    "short array",
                    ctx.gc,
                ));
            }
        }
        FastOpcode::Iastore => {
            let Some(base) = sp.checked_sub(3) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([arr_slot, idx_slot, val_slot]) = stack_slots.get(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&FrameValue::Object(href), &FrameValue::Int(index), &FrameValue::Int(value)) =
                (arr_slot, idx_slot, val_slot)
                && !href.is_null()
                && matches!(
                    flat_fast::write_prim_elem::<i32>(href, TYPE_ID_INT_ARRAY, index, value),
                    FastArrayAccess::Ok(())
                )
            {
                *sp = base;
            } else {
                return Some(fault_array_store_prim::<i32>(
                    sp,
                    base,
                    arr_slot,
                    idx_slot,
                    val_slot,
                    "int",
                    is_int,
                    TYPE_ID_INT_ARRAY,
                    "int array",
                    ctx.gc,
                ));
            }
        }
        FastOpcode::Lastore => {
            let Some(base) = sp.checked_sub(3) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([arr_slot, idx_slot, val_slot]) = stack_slots.get(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&FrameValue::Object(href), &FrameValue::Int(index), &FrameValue::Long(value)) =
                (arr_slot, idx_slot, val_slot)
                && !href.is_null()
                && matches!(
                    flat_fast::write_prim_elem::<i64>(href, TYPE_ID_LONG_ARRAY, index, value),
                    FastArrayAccess::Ok(())
                )
            {
                *sp = base;
            } else {
                return Some(fault_array_store_prim::<i64>(
                    sp,
                    base,
                    arr_slot,
                    idx_slot,
                    val_slot,
                    "long",
                    is_long,
                    TYPE_ID_LONG_ARRAY,
                    "long array",
                    ctx.gc,
                ));
            }
        }
        FastOpcode::Fastore => {
            let Some(base) = sp.checked_sub(3) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([arr_slot, idx_slot, val_slot]) = stack_slots.get(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&FrameValue::Object(href), &FrameValue::Int(index), &FrameValue::Float(value)) =
                (arr_slot, idx_slot, val_slot)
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
                *sp = base;
            } else {
                return Some(fault_array_store_prim::<u32>(
                    sp,
                    base,
                    arr_slot,
                    idx_slot,
                    val_slot,
                    "float",
                    is_float,
                    TYPE_ID_FLOAT_ARRAY,
                    "float array",
                    ctx.gc,
                ));
            }
        }
        FastOpcode::Dastore => {
            let Some(base) = sp.checked_sub(3) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([arr_slot, idx_slot, val_slot]) = stack_slots.get(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&FrameValue::Object(href), &FrameValue::Int(index), &FrameValue::Double(value)) =
                (arr_slot, idx_slot, val_slot)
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
                *sp = base;
            } else {
                return Some(fault_array_store_prim::<u64>(
                    sp,
                    base,
                    arr_slot,
                    idx_slot,
                    val_slot,
                    "double",
                    is_double,
                    TYPE_ID_DOUBLE_ARRAY,
                    "double array",
                    ctx.gc,
                ));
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
                ) = stack_slots.get(base..*sp)
            {
                let arr_href = *arr_href;
                let index = *index;
                let val_href = *val_href;
                if arr_href.is_null() {
                    *sp = base;
                    return Some(fault_npe());
                }
                match flat_fast::try_write_ref_elem(ctx.gc, arr_href, index, val_href) {
                    FastRefStore::Stored => *sp = base,
                    FastRefStore::OutOfBounds { index, length } => {
                        *sp = base;
                        return Some(fault_aioob(index, length));
                    }
                    FastRefStore::SlowPath => {
                        return Some(OpsExit::Async(Instruction::Aastore));
                    }
                }
            } else {
                return Some(OpsExit::Async(Instruction::Aastore));
            }
        }
        FastOpcode::Bastore => {
            let Some(base) = sp.checked_sub(3) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([arr_slot, idx_slot, val_slot]) = stack_slots.get(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&FrameValue::Object(href), &FrameValue::Int(index), &FrameValue::Int(value)) =
                (arr_slot, idx_slot, val_slot)
                && !href.is_null()
                && matches!(
                    flat_fast::write_byte_elem(href, index, value),
                    FastArrayAccess::Ok(())
                )
            {
                *sp = base;
            } else {
                return Some(fault_array_store_byte(
                    sp, base, arr_slot, idx_slot, val_slot, ctx.gc,
                ));
            }
        }
        FastOpcode::Castore => {
            let Some(base) = sp.checked_sub(3) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([arr_slot, idx_slot, val_slot]) = stack_slots.get(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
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
                *sp = base;
            } else {
                return Some(fault_array_store_prim::<u16>(
                    sp,
                    base,
                    arr_slot,
                    idx_slot,
                    val_slot,
                    "int",
                    is_int,
                    TYPE_ID_CHAR_ARRAY,
                    "char array",
                    ctx.gc,
                ));
            }
        }
        FastOpcode::Sastore => {
            let Some(base) = sp.checked_sub(3) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([arr_slot, idx_slot, val_slot]) = stack_slots.get(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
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
                *sp = base;
            } else {
                return Some(fault_array_store_prim::<i16>(
                    sp,
                    base,
                    arr_slot,
                    idx_slot,
                    val_slot,
                    "int",
                    is_int,
                    TYPE_ID_SHORT_ARRAY,
                    "short array",
                    ctx.gc,
                ));
            }
        }
        _ => {
            return Some(OpsExit::Fault(InternalError(format!(
                "Unexpected array opcode: {op:?}"
            ))));
        }
    }
    None
}

#[expect(
    clippy::inline_always,
    clippy::too_many_lines,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    reason = "Inline arithmetic, shift, and bitwise dispatch directly into execute_fast_ops hot loop"
)]
#[inline(always)]
pub(super) fn exec_arith_op(
    op: FastOpcode,
    stack_slots: &mut [FrameValue],
    sp: &mut usize,
    ctx: &FastExecCtx<'_>,
) -> Option<OpsExit> {
    match op {
        FastOpcode::Iadd => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Int(a), &mut FrameValue::Int(b)) = (&mut *sa, &mut *sb) {
                *sa = FrameValue::Int(a.wrapping_add(b));
                *sp = base + 1;
            } else {
                return Some(fault_binary_type(sp, base, sa, sb, "int", is_int, ctx.gc));
            }
        }
        FastOpcode::Ladd => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Long(a), &mut FrameValue::Long(b)) = (&mut *sa, &mut *sb) {
                *sa = FrameValue::Long(a.wrapping_add(b));
                *sp = base + 1;
            } else {
                return Some(fault_binary_type(sp, base, sa, sb, "long", is_long, ctx.gc));
            }
        }
        FastOpcode::Fadd => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Float(a), &mut FrameValue::Float(b)) = (&mut *sa, &mut *sb) {
                *sa = FrameValue::Float(a + b);
                *sp = base + 1;
            } else {
                return Some(fault_binary_type(
                    sp, base, sa, sb, "float", is_float, ctx.gc,
                ));
            }
        }
        FastOpcode::Dadd => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Double(a), &mut FrameValue::Double(b)) = (&mut *sa, &mut *sb) {
                *sa = FrameValue::Double(a + b);
                *sp = base + 1;
            } else {
                return Some(fault_binary_type(
                    sp, base, sa, sb, "double", is_double, ctx.gc,
                ));
            }
        }
        FastOpcode::Isub => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Int(a), &mut FrameValue::Int(b)) = (&mut *sa, &mut *sb) {
                *sa = FrameValue::Int(a.wrapping_sub(b));
                *sp = base + 1;
            } else {
                return Some(fault_binary_type(sp, base, sa, sb, "int", is_int, ctx.gc));
            }
        }
        FastOpcode::Lsub => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Long(a), &mut FrameValue::Long(b)) = (&mut *sa, &mut *sb) {
                *sa = FrameValue::Long(a.wrapping_sub(b));
                *sp = base + 1;
            } else {
                return Some(fault_binary_type(sp, base, sa, sb, "long", is_long, ctx.gc));
            }
        }
        FastOpcode::Fsub => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Float(a), &mut FrameValue::Float(b)) = (&mut *sa, &mut *sb) {
                *sa = FrameValue::Float(a - b);
                *sp = base + 1;
            } else {
                return Some(fault_binary_type(
                    sp, base, sa, sb, "float", is_float, ctx.gc,
                ));
            }
        }
        FastOpcode::Dsub => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Double(a), &mut FrameValue::Double(b)) = (&mut *sa, &mut *sb) {
                *sa = FrameValue::Double(a - b);
                *sp = base + 1;
            } else {
                return Some(fault_binary_type(
                    sp, base, sa, sb, "double", is_double, ctx.gc,
                ));
            }
        }
        FastOpcode::Imul => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Int(a), &mut FrameValue::Int(b)) = (&mut *sa, &mut *sb) {
                *sa = FrameValue::Int(a.wrapping_mul(b));
                *sp = base + 1;
            } else {
                return Some(fault_binary_type(sp, base, sa, sb, "int", is_int, ctx.gc));
            }
        }
        FastOpcode::Lmul => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Long(a), &mut FrameValue::Long(b)) = (&mut *sa, &mut *sb) {
                *sa = FrameValue::Long(a.wrapping_mul(b));
                *sp = base + 1;
            } else {
                return Some(fault_binary_type(sp, base, sa, sb, "long", is_long, ctx.gc));
            }
        }
        FastOpcode::Fmul => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Float(a), &mut FrameValue::Float(b)) = (&mut *sa, &mut *sb) {
                *sa = FrameValue::Float(a * b);
                *sp = base + 1;
            } else {
                return Some(fault_binary_type(
                    sp, base, sa, sb, "float", is_float, ctx.gc,
                ));
            }
        }
        FastOpcode::Dmul => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Double(a), &mut FrameValue::Double(b)) = (&mut *sa, &mut *sb) {
                *sa = FrameValue::Double(a * b);
                *sp = base + 1;
            } else {
                return Some(fault_binary_type(
                    sp, base, sa, sb, "double", is_double, ctx.gc,
                ));
            }
        }
        FastOpcode::Idiv => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Int(a), &mut FrameValue::Int(b)) = (&mut *sa, &mut *sb) {
                if b == 0 {
                    *sp = base;
                    return Some(fault_div_by_zero());
                }
                *sa = FrameValue::Int(a.wrapping_div(b));
                *sp = base + 1;
            } else {
                return Some(fault_binary_type(sp, base, sa, sb, "int", is_int, ctx.gc));
            }
        }
        FastOpcode::Ldiv => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Long(a), &mut FrameValue::Long(b)) = (&mut *sa, &mut *sb) {
                if b == 0 {
                    *sp = base;
                    return Some(fault_div_by_zero());
                }
                *sa = FrameValue::Long(a.wrapping_div(b));
                *sp = base + 1;
            } else {
                return Some(fault_binary_type(sp, base, sa, sb, "long", is_long, ctx.gc));
            }
        }
        FastOpcode::Fdiv => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Float(a), &mut FrameValue::Float(b)) = (&mut *sa, &mut *sb) {
                *sa = FrameValue::Float(a / b);
                *sp = base + 1;
            } else {
                return Some(fault_binary_type(
                    sp, base, sa, sb, "float", is_float, ctx.gc,
                ));
            }
        }
        FastOpcode::Ddiv => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Double(a), &mut FrameValue::Double(b)) = (&mut *sa, &mut *sb) {
                *sa = FrameValue::Double(a / b);
                *sp = base + 1;
            } else {
                return Some(fault_binary_type(
                    sp, base, sa, sb, "double", is_double, ctx.gc,
                ));
            }
        }
        FastOpcode::Irem => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Int(a), &mut FrameValue::Int(b)) = (&mut *sa, &mut *sb) {
                if b == 0 {
                    *sp = base;
                    return Some(fault_div_by_zero());
                }
                *sa = FrameValue::Int(a.wrapping_rem(b));
                *sp = base + 1;
            } else {
                return Some(fault_binary_type(sp, base, sa, sb, "int", is_int, ctx.gc));
            }
        }
        FastOpcode::Lrem => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Long(a), &mut FrameValue::Long(b)) = (&mut *sa, &mut *sb) {
                if b == 0 {
                    *sp = base;
                    return Some(fault_div_by_zero());
                }
                *sa = FrameValue::Long(a.wrapping_rem(b));
                *sp = base + 1;
            } else {
                return Some(fault_binary_type(sp, base, sa, sb, "long", is_long, ctx.gc));
            }
        }
        FastOpcode::Frem => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Float(a), &mut FrameValue::Float(b)) = (&mut *sa, &mut *sb) {
                *sa = FrameValue::Float(a % b);
                *sp = base + 1;
            } else {
                return Some(fault_binary_type(
                    sp, base, sa, sb, "float", is_float, ctx.gc,
                ));
            }
        }
        FastOpcode::Drem => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Double(a), &mut FrameValue::Double(b)) = (&mut *sa, &mut *sb) {
                *sa = FrameValue::Double(a % b);
                *sp = base + 1;
            } else {
                return Some(fault_binary_type(
                    sp, base, sa, sb, "double", is_double, ctx.gc,
                ));
            }
        }
        FastOpcode::Ineg => {
            let Some(top) = sp.checked_sub(1) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let Some(FrameValue::Int(v)) = stack_slots.get_mut(top) {
                *v = v.wrapping_neg();
            } else {
                *sp = top;
                return Some(fault_pop_type(stack_slots, top, "int", ctx.gc));
            }
        }
        FastOpcode::Lneg => {
            let Some(top) = sp.checked_sub(1) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let Some(FrameValue::Long(v)) = stack_slots.get_mut(top) {
                *v = v.wrapping_neg();
            } else {
                *sp = top;
                return Some(fault_pop_type(stack_slots, top, "long", ctx.gc));
            }
        }
        FastOpcode::Fneg => {
            let Some(top) = sp.checked_sub(1) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let Some(FrameValue::Float(v)) = stack_slots.get_mut(top) {
                *v = -*v;
            } else {
                *sp = top;
                return Some(fault_pop_type(stack_slots, top, "float", ctx.gc));
            }
        }
        FastOpcode::Dneg => {
            let Some(top) = sp.checked_sub(1) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let Some(FrameValue::Double(v)) = stack_slots.get_mut(top) {
                *v = -*v;
            } else {
                *sp = top;
                return Some(fault_pop_type(stack_slots, top, "double", ctx.gc));
            }
        }
        FastOpcode::Ishl => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Int(a), &mut FrameValue::Int(b)) = (&mut *sa, &mut *sb) {
                *sa = FrameValue::Int(a.wrapping_shl(b as u32));
                *sp = base + 1;
            } else {
                return Some(fault_binary_type(sp, base, sa, sb, "int", is_int, ctx.gc));
            }
        }
        FastOpcode::Lshl => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Long(a), &mut FrameValue::Int(b)) = (&mut *sa, &mut *sb) {
                *sa = FrameValue::Long(a.wrapping_shl(b as u32));
                *sp = base + 1;
            } else {
                return Some(fault_long_shift_type(sp, base, sa, sb, ctx.gc));
            }
        }
        FastOpcode::Ishr => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Int(a), &mut FrameValue::Int(b)) = (&mut *sa, &mut *sb) {
                *sa = FrameValue::Int(a.wrapping_shr(b as u32));
                *sp = base + 1;
            } else {
                return Some(fault_binary_type(sp, base, sa, sb, "int", is_int, ctx.gc));
            }
        }
        FastOpcode::Lshr => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Long(a), &mut FrameValue::Int(b)) = (&mut *sa, &mut *sb) {
                *sa = FrameValue::Long(a.wrapping_shr(b as u32));
                *sp = base + 1;
            } else {
                return Some(fault_long_shift_type(sp, base, sa, sb, ctx.gc));
            }
        }
        FastOpcode::Iushr => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Int(a), &mut FrameValue::Int(b)) = (&mut *sa, &mut *sb) {
                *sa = FrameValue::Int(((a as u32).wrapping_shr(b as u32)) as i32);
                *sp = base + 1;
            } else {
                return Some(fault_binary_type(sp, base, sa, sb, "int", is_int, ctx.gc));
            }
        }
        FastOpcode::Lushr => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Long(a), &mut FrameValue::Int(b)) = (&mut *sa, &mut *sb) {
                *sa = FrameValue::Long(((a as u64).wrapping_shr(b as u32)) as i64);
                *sp = base + 1;
            } else {
                return Some(fault_long_shift_type(sp, base, sa, sb, ctx.gc));
            }
        }
        FastOpcode::Iand => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Int(a), &mut FrameValue::Int(b)) = (&mut *sa, &mut *sb) {
                *sa = FrameValue::Int(a & b);
                *sp = base + 1;
            } else {
                return Some(fault_binary_type(sp, base, sa, sb, "int", is_int, ctx.gc));
            }
        }
        FastOpcode::Land => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Long(a), &mut FrameValue::Long(b)) = (&mut *sa, &mut *sb) {
                *sa = FrameValue::Long(a & b);
                *sp = base + 1;
            } else {
                return Some(fault_binary_type(sp, base, sa, sb, "long", is_long, ctx.gc));
            }
        }
        FastOpcode::Ior => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Int(a), &mut FrameValue::Int(b)) = (&mut *sa, &mut *sb) {
                *sa = FrameValue::Int(a | b);
                *sp = base + 1;
            } else {
                return Some(fault_binary_type(sp, base, sa, sb, "int", is_int, ctx.gc));
            }
        }
        FastOpcode::Lor => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Long(a), &mut FrameValue::Long(b)) = (&mut *sa, &mut *sb) {
                *sa = FrameValue::Long(a | b);
                *sp = base + 1;
            } else {
                return Some(fault_binary_type(sp, base, sa, sb, "long", is_long, ctx.gc));
            }
        }
        FastOpcode::Ixor => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Int(a), &mut FrameValue::Int(b)) = (&mut *sa, &mut *sb) {
                *sa = FrameValue::Int(a ^ b);
                *sp = base + 1;
            } else {
                return Some(fault_binary_type(sp, base, sa, sb, "int", is_int, ctx.gc));
            }
        }
        FastOpcode::Lxor => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Long(a), &mut FrameValue::Long(b)) = (&mut *sa, &mut *sb) {
                *sa = FrameValue::Long(a ^ b);
                *sp = base + 1;
            } else {
                return Some(fault_binary_type(sp, base, sa, sb, "long", is_long, ctx.gc));
            }
        }
        _ => {
            return Some(OpsExit::Fault(InternalError(format!(
                "Unexpected arithmetic opcode: {op:?}"
            ))));
        }
    }
    None
}

#[expect(
    clippy::inline_always,
    clippy::too_many_lines,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::float_cmp,
    reason = "Inline conversion and comparison dispatch directly into execute_fast_ops hot loop"
)]
#[inline(always)]
pub(super) fn exec_conv_cmp_op(
    op: FastOpcode,
    stack_slots: &mut [FrameValue],
    sp: &mut usize,
    ctx: &FastExecCtx<'_>,
) -> Option<OpsExit> {
    match op {
        FastOpcode::I2l => {
            let Some(top) = sp.checked_sub(1) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let Some(slot) = stack_slots.get_mut(top)
                && let FrameValue::Int(v) = *slot
            {
                *slot = FrameValue::Long(i64::from(v));
            } else {
                *sp = top;
                return Some(fault_pop_type(stack_slots, top, "int", ctx.gc));
            }
        }
        FastOpcode::I2f => {
            let Some(top) = sp.checked_sub(1) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let Some(slot) = stack_slots.get_mut(top)
                && let FrameValue::Int(v) = *slot
            {
                *slot = FrameValue::Float(v as f32);
            } else {
                *sp = top;
                return Some(fault_pop_type(stack_slots, top, "int", ctx.gc));
            }
        }
        FastOpcode::I2d => {
            let Some(top) = sp.checked_sub(1) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let Some(slot) = stack_slots.get_mut(top)
                && let FrameValue::Int(v) = *slot
            {
                *slot = FrameValue::Double(f64::from(v));
            } else {
                *sp = top;
                return Some(fault_pop_type(stack_slots, top, "int", ctx.gc));
            }
        }
        FastOpcode::L2i => {
            let Some(top) = sp.checked_sub(1) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let Some(slot) = stack_slots.get_mut(top)
                && let FrameValue::Long(v) = *slot
            {
                *slot = FrameValue::Int(v as i32);
            } else {
                *sp = top;
                return Some(fault_pop_type(stack_slots, top, "long", ctx.gc));
            }
        }
        FastOpcode::L2f => {
            let Some(top) = sp.checked_sub(1) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let Some(slot) = stack_slots.get_mut(top)
                && let FrameValue::Long(v) = *slot
            {
                *slot = FrameValue::Float(v as f32);
            } else {
                *sp = top;
                return Some(fault_pop_type(stack_slots, top, "long", ctx.gc));
            }
        }
        FastOpcode::L2d => {
            let Some(top) = sp.checked_sub(1) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let Some(slot) = stack_slots.get_mut(top)
                && let FrameValue::Long(v) = *slot
            {
                *slot = FrameValue::Double(v as f64);
            } else {
                *sp = top;
                return Some(fault_pop_type(stack_slots, top, "long", ctx.gc));
            }
        }
        FastOpcode::F2i => {
            let Some(top) = sp.checked_sub(1) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let Some(slot) = stack_slots.get_mut(top)
                && let FrameValue::Float(v) = *slot
            {
                *slot = FrameValue::Int(v as i32);
            } else {
                *sp = top;
                return Some(fault_pop_type(stack_slots, top, "float", ctx.gc));
            }
        }
        FastOpcode::F2l => {
            let Some(top) = sp.checked_sub(1) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let Some(slot) = stack_slots.get_mut(top)
                && let FrameValue::Float(v) = *slot
            {
                *slot = FrameValue::Long(v as i64);
            } else {
                *sp = top;
                return Some(fault_pop_type(stack_slots, top, "float", ctx.gc));
            }
        }
        FastOpcode::F2d => {
            let Some(top) = sp.checked_sub(1) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let Some(slot) = stack_slots.get_mut(top)
                && let FrameValue::Float(v) = *slot
            {
                *slot = FrameValue::Double(f64::from(v));
            } else {
                *sp = top;
                return Some(fault_pop_type(stack_slots, top, "float", ctx.gc));
            }
        }
        FastOpcode::D2i => {
            let Some(top) = sp.checked_sub(1) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let Some(slot) = stack_slots.get_mut(top)
                && let FrameValue::Double(v) = *slot
            {
                *slot = FrameValue::Int(v as i32);
            } else {
                *sp = top;
                return Some(fault_pop_type(stack_slots, top, "double", ctx.gc));
            }
        }
        FastOpcode::D2l => {
            let Some(top) = sp.checked_sub(1) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let Some(slot) = stack_slots.get_mut(top)
                && let FrameValue::Double(v) = *slot
            {
                *slot = FrameValue::Long(v as i64);
            } else {
                *sp = top;
                return Some(fault_pop_type(stack_slots, top, "double", ctx.gc));
            }
        }
        FastOpcode::D2f => {
            let Some(top) = sp.checked_sub(1) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let Some(slot) = stack_slots.get_mut(top)
                && let FrameValue::Double(v) = *slot
            {
                *slot = FrameValue::Float(v as f32);
            } else {
                *sp = top;
                return Some(fault_pop_type(stack_slots, top, "double", ctx.gc));
            }
        }
        FastOpcode::I2b => {
            let Some(top) = sp.checked_sub(1) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let Some(FrameValue::Int(v)) = stack_slots.get_mut(top) {
                *v = i32::from(*v as i8);
            } else {
                *sp = top;
                return Some(fault_pop_type(stack_slots, top, "int", ctx.gc));
            }
        }
        FastOpcode::I2c => {
            let Some(top) = sp.checked_sub(1) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let Some(FrameValue::Int(v)) = stack_slots.get_mut(top) {
                *v = i32::from(*v as u16);
            } else {
                *sp = top;
                return Some(fault_pop_type(stack_slots, top, "int", ctx.gc));
            }
        }
        FastOpcode::I2s => {
            let Some(top) = sp.checked_sub(1) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let Some(FrameValue::Int(v)) = stack_slots.get_mut(top) {
                *v = i32::from(*v as i16);
            } else {
                *sp = top;
                return Some(fault_pop_type(stack_slots, top, "int", ctx.gc));
            }
        }
        FastOpcode::Lcmp => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Long(a), &mut FrameValue::Long(b)) = (&mut *sa, &mut *sb) {
                *sa = FrameValue::Int(match a.cmp(&b) {
                    CmpOrdering::Greater => 1,
                    CmpOrdering::Equal => 0,
                    CmpOrdering::Less => -1,
                });
                *sp = base + 1;
            } else {
                return Some(fault_binary_type(sp, base, sa, sb, "long", is_long, ctx.gc));
            }
        }
        FastOpcode::Fcmpl | FastOpcode::Fcmpg => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Float(a), &mut FrameValue::Float(b)) = (&mut *sa, &mut *sb) {
                let res = if a > b {
                    1
                } else if a == b {
                    0
                } else if a < b {
                    -1
                } else if matches!(op, FastOpcode::Fcmpg) {
                    1
                } else {
                    -1
                };
                *sa = FrameValue::Int(res);
                *sp = base + 1;
            } else {
                return Some(fault_binary_type(
                    sp, base, sa, sb, "float", is_float, ctx.gc,
                ));
            }
        }
        FastOpcode::Dcmpl | FastOpcode::Dcmpg => {
            let Some(base) = sp.checked_sub(2) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some([sa, sb]) = stack_slots.get_mut(base..*sp) else {
                return Some(OpsExit::Fault(OperandStackUnderflow));
            };
            if let (&mut FrameValue::Double(a), &mut FrameValue::Double(b)) = (&mut *sa, &mut *sb) {
                let res = if a > b {
                    1
                } else if a == b {
                    0
                } else if a < b {
                    -1
                } else if matches!(op, FastOpcode::Dcmpg) {
                    1
                } else {
                    -1
                };
                *sa = FrameValue::Int(res);
                *sp = base + 1;
            } else {
                return Some(fault_binary_type(
                    sp, base, sa, sb, "double", is_double, ctx.gc,
                ));
            }
        }
        _ => {
            return Some(OpsExit::Fault(InternalError(format!(
                "Unexpected conversion/compare opcode: {op:?}"
            ))));
        }
    }
    None
}

#[expect(
    clippy::inline_always,
    clippy::too_many_lines,
    reason = "Inline invoke dispatch directly into execute_fast_ops hot loop"
)]
#[inline(always)]
pub(super) fn exec_invoke_op(
    op: FastOp,
    stack_slots: &mut [FrameValue],
    sp: &mut usize,
    ctx: &FastExecCtx<'_>,
) -> InvokeStep {
    match op.op {
        FastOpcode::Invokestatic => {
            if ctx.refs.method_refs.is_invalidated() {
                return InvokeStep::Exit(OpsExit::Async(Instruction::Invokestatic(op.u16_arg)));
            }
            let Some(resolution) = ctx
                .refs
                .method_refs
                .get(op.u16_arg)
                .and_then(|e| e.get(InvokeKind::Static))
            else {
                return InvokeStep::Exit(OpsExit::Async(Instruction::Invokestatic(op.u16_arg)));
            };
            if resolution.has_call_site_type() {
                return InvokeStep::Exit(OpsExit::Async(Instruction::Invokestatic(op.u16_arg)));
            }
            match resolution.declaring_class.is_initialized() {
                Ok(true) => {}
                Ok(false) => {
                    return InvokeStep::Exit(OpsExit::Async(Instruction::Invokestatic(op.u16_arg)));
                }
                Err(err) => return InvokeStep::Exit(OpsExit::Fault(err.into())),
            }
            let arg_count = resolution.param_count;
            if resolution.can_inline_interpret && ctx.cfg.allow_inline_calls {
                return InvokeStep::Exit(OpsExit::InlineCall {
                    cp_idx: op.u16_arg,
                    invoke_kind: InvokeKind::Static,
                    target: InlineTargetKind::Static,
                    arg_count,
                    has_return_type: resolution.has_return_type,
                });
            }
            if let Some(outcome) = try_exec_inline_fast_intrinsic(
                ctx,
                resolution.intrinsic,
                &resolution.declaring_class,
                &resolution.method,
                stack_slots,
                sp,
                arg_count,
                resolution.has_return_type,
            ) {
                return match outcome {
                    Ok(()) => InvokeStep::FastIntrinsicOk,
                    Err(err) => InvokeStep::Exit(OpsExit::Fault(err)),
                };
            }
            InvokeStep::Exit(build_non_inline_resolved_call(
                resolution,
                arg_count,
                ctx.cfg.allow_inline_intrinsics,
            ))
        }
        FastOpcode::Invokespecial => {
            if ctx.refs.method_refs.is_invalidated() {
                return InvokeStep::Exit(OpsExit::Async(Instruction::Invokespecial(op.u16_arg)));
            }
            let Some(resolution) = ctx
                .refs
                .method_refs
                .get(op.u16_arg)
                .and_then(|e| e.get(InvokeKind::Special))
            else {
                return InvokeStep::Exit(OpsExit::Async(Instruction::Invokespecial(op.u16_arg)));
            };
            if resolution.has_call_site_type() {
                return InvokeStep::Exit(OpsExit::Async(Instruction::Invokespecial(op.u16_arg)));
            }
            let arg_count = resolution.param_count + 1;
            let Some(recv_idx) = sp.checked_sub(arg_count) else {
                return InvokeStep::Exit(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some(recv_slot) = stack_slots.get(recv_idx) else {
                return InvokeStep::Exit(OpsExit::Fault(OperandStackUnderflow));
            };
            let href = match *recv_slot {
                FrameValue::Object(h) if !h.is_null() => h,
                FrameValue::Object(_) => return InvokeStep::Exit(fault_npe()),
                _ => {
                    return InvokeStep::Exit(OpsExit::Fault(InternalError(
                        "Expected object reference".to_owned(),
                    )));
                }
            };
            let target = if let Some(cached) = resolution.special_target_fast() {
                cached
            } else {
                match resolution.select_special_ref(ctx.frame.class(), ctx.vm.method_registry()) {
                    Ok(t) => t,
                    Err(err) => return InvokeStep::Exit(OpsExit::Fault(err)),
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
                        .and_then(ristretto_classloader::Class::has_finalizer_fast)
                        == Some(false))
            {
                return InvokeStep::ElidedObjectInit;
            }
            if target.can_inline_interpret && ctx.cfg.allow_inline_calls {
                return InvokeStep::Exit(OpsExit::InlineCall {
                    cp_idx: op.u16_arg,
                    invoke_kind: InvokeKind::Special,
                    target: InlineTargetKind::Special,
                    arg_count,
                    has_return_type: resolution.has_return_type,
                });
            }
            if let Some(outcome) = try_exec_inline_fast_intrinsic(
                ctx,
                target.intrinsic,
                &target.class,
                &target.method,
                stack_slots,
                sp,
                arg_count,
                resolution.has_return_type,
            ) {
                return match outcome {
                    Ok(()) => InvokeStep::FastIntrinsicOk,
                    Err(err) => InvokeStep::Exit(OpsExit::Fault(err)),
                };
            }
            InvokeStep::Exit(build_non_inline_special_call(
                target,
                arg_count,
                resolution.has_return_type,
                ctx.cfg.allow_inline_intrinsics,
            ))
        }
        FastOpcode::Invokevirtual => {
            if ctx.refs.method_refs.is_invalidated() {
                return InvokeStep::Exit(OpsExit::Async(Instruction::Invokevirtual(op.u16_arg)));
            }
            let Some(resolution) = ctx
                .refs
                .method_refs
                .get(op.u16_arg)
                .and_then(|e| e.get(InvokeKind::Virtual))
            else {
                return InvokeStep::Exit(OpsExit::Async(Instruction::Invokevirtual(op.u16_arg)));
            };
            if resolution.has_call_site_type() {
                return InvokeStep::Exit(OpsExit::Async(Instruction::Invokevirtual(op.u16_arg)));
            }
            let arg_count = resolution.param_count + 1;
            let Some(recv_idx) = sp.checked_sub(arg_count) else {
                return InvokeStep::Exit(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some(recv_slot) = stack_slots.get(recv_idx) else {
                return InvokeStep::Exit(OpsExit::Fault(OperandStackUnderflow));
            };
            let href = match *recv_slot {
                FrameValue::Object(h) if !h.is_null() => h,
                FrameValue::Object(_) => return InvokeStep::Exit(fault_npe()),
                _ => {
                    return InvokeStep::Exit(OpsExit::Fault(InternalError(
                        "Expected object reference".to_owned(),
                    )));
                }
            };
            if resolution.method.is_private() {
                if resolution.can_inline_interpret && ctx.cfg.allow_inline_calls {
                    return InvokeStep::Exit(OpsExit::InlineCall {
                        cp_idx: op.u16_arg,
                        invoke_kind: InvokeKind::Virtual,
                        target: InlineTargetKind::VirtualPrivate,
                        arg_count,
                        has_return_type: resolution.has_return_type,
                    });
                }
                if let Some(outcome) = try_exec_inline_fast_intrinsic(
                    ctx,
                    resolution.intrinsic,
                    &resolution.declaring_class,
                    &resolution.method,
                    stack_slots,
                    sp,
                    arg_count,
                    resolution.has_return_type,
                ) {
                    return match outcome {
                        Ok(()) => InvokeStep::FastIntrinsicOk,
                        Err(err) => InvokeStep::Exit(OpsExit::Fault(err)),
                    };
                }
                return InvokeStep::Exit(build_non_inline_resolved_call(
                    resolution,
                    arg_count,
                    ctx.cfg.allow_inline_intrinsics,
                ));
            }
            let tid = flat_fast::header_type_id(href);
            let found = resolution.dispatch.get_slot_by_type_id(tid).or_else(|| {
                let cls = flat_fast::header_class_ref(ctx.gc, href)?;
                resolution.dispatch.get_slot_by_ref(cls)
            });
            let Some((slot_idx, target)) = found else {
                return InvokeStep::Exit(OpsExit::Async(Instruction::Invokevirtual(op.u16_arg)));
            };
            if target.can_inline_interpret && ctx.cfg.allow_inline_calls {
                return InvokeStep::Exit(OpsExit::InlineCall {
                    cp_idx: op.u16_arg,
                    invoke_kind: InvokeKind::Virtual,
                    target: InlineTargetKind::ReceiverSlot(slot_idx),
                    arg_count,
                    has_return_type: resolution.has_return_type,
                });
            }
            if let Some(outcome) = try_exec_inline_fast_intrinsic(
                ctx,
                target.intrinsic,
                &target.class,
                &target.method,
                stack_slots,
                sp,
                arg_count,
                resolution.has_return_type,
            ) {
                return match outcome {
                    Ok(()) => InvokeStep::FastIntrinsicOk,
                    Err(err) => InvokeStep::Exit(OpsExit::Fault(err)),
                };
            }
            InvokeStep::Exit(build_non_inline_receiver_call(
                target,
                arg_count,
                resolution.has_return_type,
                ctx.cfg.allow_inline_intrinsics,
            ))
        }
        FastOpcode::Invokeinterface => {
            if ctx.refs.method_refs.is_invalidated() {
                return InvokeStep::Exit(OpsExit::Async(Instruction::Invokeinterface(
                    op.u16_arg, op.aux,
                )));
            }
            let Some(resolution) = ctx
                .refs
                .method_refs
                .get(op.u16_arg)
                .and_then(|e| e.get(InvokeKind::Interface))
            else {
                return InvokeStep::Exit(OpsExit::Async(Instruction::Invokeinterface(
                    op.u16_arg, op.aux,
                )));
            };
            if resolution.has_call_site_type() {
                return InvokeStep::Exit(OpsExit::Async(Instruction::Invokeinterface(
                    op.u16_arg, op.aux,
                )));
            }
            let arg_count = resolution.param_count + 1;
            let Some(recv_idx) = sp.checked_sub(arg_count) else {
                return InvokeStep::Exit(OpsExit::Fault(OperandStackUnderflow));
            };
            let Some(recv_slot) = stack_slots.get(recv_idx) else {
                return InvokeStep::Exit(OpsExit::Fault(OperandStackUnderflow));
            };
            let href = match *recv_slot {
                FrameValue::Object(h) if !h.is_null() => h,
                FrameValue::Object(_) => return InvokeStep::Exit(fault_npe()),
                _ => {
                    return InvokeStep::Exit(OpsExit::Fault(InternalError(
                        "Expected object reference".to_owned(),
                    )));
                }
            };
            let tid = flat_fast::header_type_id(href);
            let found = resolution.dispatch.get_slot_by_type_id(tid).or_else(|| {
                let cls = flat_fast::header_class_ref(ctx.gc, href)?;
                resolution.dispatch.get_slot_by_ref(cls)
            });
            let Some((slot_idx, target)) = found else {
                return InvokeStep::Exit(OpsExit::Async(Instruction::Invokeinterface(
                    op.u16_arg, op.aux,
                )));
            };
            if target.can_inline_interpret && ctx.cfg.allow_inline_calls {
                return InvokeStep::Exit(OpsExit::InlineCall {
                    cp_idx: op.u16_arg,
                    invoke_kind: InvokeKind::Interface,
                    target: InlineTargetKind::ReceiverSlot(slot_idx),
                    arg_count,
                    has_return_type: resolution.has_return_type,
                });
            }
            if let Some(outcome) = try_exec_inline_fast_intrinsic(
                ctx,
                target.intrinsic,
                &target.class,
                &target.method,
                stack_slots,
                sp,
                arg_count,
                resolution.has_return_type,
            ) {
                return match outcome {
                    Ok(()) => InvokeStep::FastIntrinsicOk,
                    Err(err) => InvokeStep::Exit(OpsExit::Fault(err)),
                };
            }
            InvokeStep::Exit(build_non_inline_receiver_call(
                target,
                arg_count,
                resolution.has_return_type,
                ctx.cfg.allow_inline_intrinsics,
            ))
        }
        FastOpcode::Invokedynamic => {
            InvokeStep::Exit(OpsExit::Async(Instruction::Invokedynamic(op.u16_arg)))
        }
        _ => InvokeStep::Exit(OpsExit::Fault(InternalError(format!(
            "Unexpected invoke opcode: {:?}",
            op.op
        )))),
    }
}
