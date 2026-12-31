//! Flat-heap array access and object/array allocation IR emitters.

use super::dispatch::{const_i64_value, stack_live_refs};
use super::{EmitCtx, i32_to_ptr_unsigned, i64_to_ptr, ptr_to_i64};
use crate::Error::InternalError;
use crate::Result;
use crate::fast::abi::{AastoreIc, AbiLayout, AllocIc, FastFieldKind};
use crate::local_variables::LocalVariables;
use crate::operand_stack::OperandStack;
use cranelift::codegen::ir::{BlockArg, MemFlagsData};
use cranelift::prelude::*;
use ristretto_classfile::attributes::ArrayType;

#[derive(Clone, Copy)]
pub(super) enum ArrayElemKind {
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
    const fn shift_for(self, abi: AbiLayout) -> i64 {
        match self {
            Self::Byte => 0,
            Self::Char | Self::Short => 1,
            Self::Int | Self::Float => 2,
            Self::Long | Self::Double => 3,
            Self::Object => abi.ref_shift as i64,
        }
    }
}

pub(super) fn emit_arraylength(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
) -> Result<()> {
    let arr = stack.pop_object(builder)?;
    let refs = stack_live_refs(stack);
    emit.emit_null_check(builder, locals, &refs, arr, bci)?;
    emit.barrier_elision.record_non_null(arr);
    let len = if let Some(clen) = emit.barrier_elision.known_const_array_length(arr) {
        builder.ins().iconst(types::I32, i64::from(clen))
    } else if let Some(cached) = emit.barrier_elision.known_array_length(arr) {
        cached
    } else {
        let loaded = builder.ins().load(
            types::I32,
            MemFlagsData::trusted().with_readonly(true),
            arr,
            emit.heap.aux_offset as i32,
        );
        emit.barrier_elision.record_array_length(arr, loaded);
        loaded
    };
    stack.push_int(builder, len)
}

pub(super) fn emit_array_load(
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
    let rce_elided = emit.rce_elided_bcis.contains(&bci);
    let idx_upper = const_i64_value(builder.func, index)
        .and_then(|c| u32::try_from(c).ok())
        .or_else(|| emit.barrier_elision.known_uint_upper_bound(index));
    let bounds_proven = emit.barrier_elision.is_known_in_bounds(arr, index)
        || emit
            .barrier_elision
            .known_const_array_length(arr)
            .zip(idx_upper)
            .is_some_and(|(len, max_idx)| max_idx < len);
    if rce_elided {
        emit.barrier_elision.record_non_null(arr);
    } else if bounds_proven {
        emit.emit_null_check(builder, locals, &refs, arr, bci)?;
        emit.barrier_elision.record_non_null(arr);
    } else {
        emit.emit_null_check(builder, locals, &refs, arr, bci)?;
        emit.barrier_elision.record_non_null(arr);

        let len = if let Some(clen) = emit.barrier_elision.known_const_array_length(arr) {
            builder.ins().iconst(types::I32, i64::from(clen))
        } else if let Some(cached) = emit.barrier_elision.known_array_length(arr) {
            cached
        } else {
            let loaded = builder.ins().load(
                types::I32,
                MemFlagsData::trusted().with_readonly(true),
                arr,
                emit.heap.aux_offset as i32,
            );
            emit.barrier_elision.record_array_length(arr, loaded);
            loaded
        };
        let in_bounds = builder.ins().icmp(IntCC::UnsignedLessThan, index, len);
        let ok_block = builder.create_block();
        if emit.in_cold_bytecode {
            builder.set_cold_block(ok_block);
        }
        if let Some(handler_blk) = emit.direct_aioobe_handler(bci) {
            let null_exc = builder.ins().iconst(emit.ptr_type, 0);
            builder.ins().brif(
                in_bounds,
                ok_block,
                &[],
                handler_blk,
                &[BlockArg::Value(null_exc)],
            );
            builder.seal_block(ok_block);
        } else if let Some(shared) = emit.shared_aioobe_block(builder, bci) {
            builder.ins().brif(
                in_bounds,
                ok_block,
                &[],
                shared,
                &[BlockArg::Value(index), BlockArg::Value(len)],
            );
            builder.seal_block(ok_block);
        } else {
            let oob_block = builder.create_block();
            builder.set_cold_block(oob_block);
            builder.ins().brif(in_bounds, ok_block, &[], oob_block, &[]);
            builder.seal_block(ok_block);
            builder.seal_block(oob_block);

            builder.switch_to_block(oob_block);
            let leaf_prev = emit
                .shadow
                .spill_and_link(builder, locals, &refs, &[arr], bci)?;
            let bci_v = builder
                .ins()
                .iconst(types::I32, if emit.abi.is_wasm32 { 0 } else { bci as i64 });
            builder.ins().call(
                emit.helpers.throw_aioobe,
                &[emit.ctx_ptr, bci_v, index, len],
            );
            emit.shadow.unlink_if_leaf(builder, leaf_prev);
            emit.jump_to_throw(builder, bci);
        }
        builder.switch_to_block(ok_block);
    }
    emit.barrier_elision.record_in_bounds(arr, index);
    let idx_ptr = i32_to_ptr_unsigned(builder, emit.ptr_type, index);
    let shift = kind.shift_for(emit.abi);
    let byte_off = if shift == 0 {
        idx_ptr
    } else {
        builder.ins().ishl_imm_s(idx_ptr, shift)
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
                .load(emit.ptr_type, MemFlagsData::trusted(), elem_addr, hdr_off);
            if emit.barrier_elision.is_cha_epoch_verified() {
                emit.barrier_elision.record_cha_verified(v);
            }
            if let Some(arr_tid) = emit.barrier_elision.known_type_id(arr)
                && let Some(elem_tid) = emit.inliner.resolve_final_array_component_type_id(arr_tid)
            {
                emit.barrier_elision.record_type_id(v, elem_tid);
            }
            stack.push_object(builder, v)
        }
    }
}

pub(super) fn emit_prim_array_store(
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
    let rce_elided = emit.rce_elided_bcis.contains(&bci);
    let idx_upper = const_i64_value(builder.func, index)
        .and_then(|c| u32::try_from(c).ok())
        .or_else(|| emit.barrier_elision.known_uint_upper_bound(index));
    let bounds_proven = emit.barrier_elision.is_known_in_bounds(arr, index)
        || emit
            .barrier_elision
            .known_const_array_length(arr)
            .zip(idx_upper)
            .is_some_and(|(len, max_idx)| max_idx < len);
    if rce_elided {
        emit.barrier_elision.record_non_null(arr);
    } else if bounds_proven {
        emit.emit_null_check(builder, locals, &refs, arr, bci)?;
        emit.barrier_elision.record_non_null(arr);
    } else {
        emit.emit_null_check(builder, locals, &refs, arr, bci)?;
        emit.barrier_elision.record_non_null(arr);

        let len = if let Some(clen) = emit.barrier_elision.known_const_array_length(arr) {
            builder.ins().iconst(types::I32, i64::from(clen))
        } else if let Some(cached) = emit.barrier_elision.known_array_length(arr) {
            cached
        } else {
            let loaded = builder.ins().load(
                types::I32,
                MemFlagsData::trusted().with_readonly(true),
                arr,
                emit.heap.aux_offset as i32,
            );
            emit.barrier_elision.record_array_length(arr, loaded);
            loaded
        };
        let in_bounds = builder.ins().icmp(IntCC::UnsignedLessThan, index, len);
        let ok_block = builder.create_block();
        if emit.in_cold_bytecode {
            builder.set_cold_block(ok_block);
        }
        if let Some(handler_blk) = emit.direct_aioobe_handler(bci) {
            let null_exc = builder.ins().iconst(emit.ptr_type, 0);
            builder.ins().brif(
                in_bounds,
                ok_block,
                &[],
                handler_blk,
                &[BlockArg::Value(null_exc)],
            );
            builder.seal_block(ok_block);
        } else if let Some(shared) = emit.shared_aioobe_block(builder, bci) {
            builder.ins().brif(
                in_bounds,
                ok_block,
                &[],
                shared,
                &[BlockArg::Value(index), BlockArg::Value(len)],
            );
            builder.seal_block(ok_block);
        } else {
            let oob_block = builder.create_block();
            builder.set_cold_block(oob_block);
            builder.ins().brif(in_bounds, ok_block, &[], oob_block, &[]);
            builder.seal_block(ok_block);
            builder.seal_block(oob_block);

            builder.switch_to_block(oob_block);
            let leaf_prev = emit
                .shadow
                .spill_and_link(builder, locals, &refs, &[arr], bci)?;
            let bci_v = builder
                .ins()
                .iconst(types::I32, if emit.abi.is_wasm32 { 0 } else { bci as i64 });
            builder.ins().call(
                emit.helpers.throw_aioobe,
                &[emit.ctx_ptr, bci_v, index, len],
            );
            emit.shadow.unlink_if_leaf(builder, leaf_prev);
            emit.jump_to_throw(builder, bci);
        }
        builder.switch_to_block(ok_block);
    }
    emit.barrier_elision.record_in_bounds(arr, index);
    let idx_ptr = i32_to_ptr_unsigned(builder, emit.ptr_type, index);
    let shift = kind.shift_for(emit.abi);
    let byte_off = if shift == 0 {
        idx_ptr
    } else {
        builder.ins().ishl_imm_s(idx_ptr, shift)
    };
    let elem_addr = builder.ins().iadd(arr, byte_off);
    let hdr_off = emit.heap.header_size as i32;
    match kind {
        ArrayElemKind::Byte => {
            // JVMS §6.5.bastore: mask value & 1 for boolean[], low 8 bits for byte[].
            let stored = match emit.barrier_elision.known_type_id(arr) {
                Some(tid) if tid == emit.heap.type_id_byte_array => val,
                Some(tid) if tid == emit.heap.type_id_boolean_array => {
                    builder.ins().band_imm_s(val, 1)
                }
                _ => {
                    let tid = builder.ins().load(
                        types::I32,
                        MemFlagsData::trusted().with_readonly(true),
                        arr,
                        emit.heap.type_id_offset as i32,
                    );
                    let is_bool = builder.ins().icmp_imm_s(
                        IntCC::Equal,
                        tid,
                        i64::from(emit.heap.type_id_boolean_array),
                    );
                    let masked = builder.ins().band_imm_s(val, 1);
                    builder.ins().select(is_bool, masked, val)
                }
            };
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

pub(super) fn emit_aastore(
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
    let rce_elided = emit.rce_elided_bcis.contains(&bci);
    let idx_upper = const_i64_value(builder.func, index)
        .and_then(|c| u32::try_from(c).ok())
        .or_else(|| emit.barrier_elision.known_uint_upper_bound(index));
    let bounds_proven = emit.barrier_elision.is_known_in_bounds(arr, index)
        || emit
            .barrier_elision
            .known_const_array_length(arr)
            .zip(idx_upper)
            .is_some_and(|(len, max_idx)| max_idx < len);
    if rce_elided {
        emit.barrier_elision.record_non_null(arr);
    } else if bounds_proven {
        emit.emit_null_check(builder, locals, &refs, arr, bci)?;
        emit.barrier_elision.record_non_null(arr);
    } else {
        emit.emit_null_check(builder, locals, &refs, arr, bci)?;
        emit.barrier_elision.record_non_null(arr);

        let len = if let Some(clen) = emit.barrier_elision.known_const_array_length(arr) {
            builder.ins().iconst(types::I32, i64::from(clen))
        } else if let Some(cached) = emit.barrier_elision.known_array_length(arr) {
            cached
        } else {
            let loaded = builder.ins().load(
                types::I32,
                MemFlagsData::trusted().with_readonly(true),
                arr,
                emit.heap.aux_offset as i32,
            );
            emit.barrier_elision.record_array_length(arr, loaded);
            loaded
        };
        let in_bounds = builder.ins().icmp(IntCC::UnsignedLessThan, index, len);
        let bounds_ok = builder.create_block();
        if emit.in_cold_bytecode {
            builder.set_cold_block(bounds_ok);
        }
        if let Some(handler_blk) = emit.direct_aioobe_handler(bci) {
            let null_exc = builder.ins().iconst(emit.ptr_type, 0);
            builder.ins().brif(
                in_bounds,
                bounds_ok,
                &[],
                handler_blk,
                &[BlockArg::Value(null_exc)],
            );
            builder.seal_block(bounds_ok);
        } else if let Some(shared) = emit.shared_aioobe_block(builder, bci) {
            builder.ins().brif(
                in_bounds,
                bounds_ok,
                &[],
                shared,
                &[BlockArg::Value(index), BlockArg::Value(len)],
            );
            builder.seal_block(bounds_ok);
        } else {
            let oob_block = builder.create_block();
            builder.set_cold_block(oob_block);
            builder
                .ins()
                .brif(in_bounds, bounds_ok, &[], oob_block, &[]);
            builder.seal_block(bounds_ok);
            builder.seal_block(oob_block);

            builder.switch_to_block(oob_block);
            let leaf_prev = emit
                .shadow
                .spill_and_link(builder, locals, &refs, &[arr, val], bci)?;
            let bci_v = builder
                .ins()
                .iconst(types::I32, if emit.abi.is_wasm32 { 0 } else { bci as i64 });
            builder.ins().call(
                emit.helpers.throw_aioobe,
                &[emit.ctx_ptr, bci_v, index, len],
            );
            emit.shadow.unlink_if_leaf(builder, leaf_prev);
            emit.jump_to_throw(builder, bci);
        }
        builder.switch_to_block(bounds_ok);
    }
    emit.barrier_elision.record_in_bounds(arr, index);
    let known_null_val = emit.barrier_elision.is_known_null(val);
    let arr_known_tid = emit.barrier_elision.known_type_id(arr);
    let val_known_tid = emit.barrier_elision.known_type_id(val);
    let compile_time_safe = known_null_val
        || arr_known_tid.is_some_and(|atid| {
            emit.inliner.is_object_array_type_id(atid)
                || val_known_tid
                    .is_some_and(|vtid| emit.inliner.is_array_store_compatible(atid, vtid))
        });
    if compile_time_safe {
        let const_slot_offset = const_i64_value(builder.func, index)
            .and_then(|c| u32::try_from(c).ok())
            .and_then(|idx| {
                idx.checked_shl(emit.abi.ref_shift)?
                    .checked_add(emit.heap.header_size)
            });
        let slot_addr = if let Some(off) = const_slot_offset {
            builder.ins().iadd_imm_s(arr, i64::from(off))
        } else {
            let idx_ptr = i32_to_ptr_unsigned(builder, emit.ptr_type, index);
            let byte_off = builder
                .ins()
                .ishl_imm_s(idx_ptr, i64::from(emit.abi.ref_shift));
            let base = builder
                .ins()
                .iadd_imm_s(arr, i64::from(emit.heap.header_size));
            builder.ins().iadd(base, byte_off)
        };
        emit.emit_ref_store_with_barrier(
            builder,
            locals,
            &refs,
            &[arr, val],
            arr,
            slot_addr,
            const_slot_offset,
            val,
            bci,
            false,
            false,
        );
        return Ok(());
    }
    let ic_ptr = emit.next_aastore_ic(builder)?;
    if emit.in_throw_only_bytecode {
        let leaf_prev = emit
            .shadow
            .spill_and_link(builder, locals, &refs, &[arr, val], bci)?;
        let bci_v = builder.ins().iconst(types::I32, bci as i64);
        let arr64 = ptr_to_i64(builder, emit.ptr_type, arr);
        let val64 = ptr_to_i64(builder, emit.ptr_type, val);
        builder.ins().call(
            emit.helpers.aastore_slow,
            &[emit.ctx_ptr, bci_v, arr64, index, val64, ic_ptr],
        );
        emit.shadow.unlink_if_leaf(builder, leaf_prev);
        emit.emit_pending_exception_check_coop(builder, locals, stack, bci);
        emit.barrier_elision.on_safepoint_or_call();
        return Ok(());
    }
    // Fast store check: `val == null`, `arr.type_id == Object[]`, or cached `(arr_tid, val_tid)`.
    let store_fast = builder.create_block();
    let type_check = builder.create_block();
    let ic_check = builder.create_block();
    let ic_check_1 = builder.create_block();
    let slow_block = builder.create_block();
    let done_block = builder.create_block();
    builder.set_cold_block(slow_block);
    builder.ins().brif(val, type_check, &[], store_fast, &[]);

    builder.switch_to_block(type_check);
    let arr_tid = builder.ins().load(
        types::I32,
        MemFlagsData::trusted().with_readonly(true),
        arr,
        emit.heap.type_id_offset as i32,
    );
    let obj_arr_tid = builder.ins().load(
        types::I32,
        MemFlagsData::trusted(),
        emit.ctx_ptr,
        emit.abi.ctx_object_array_type_id,
    );
    let is_obj_arr = builder.ins().icmp(IntCC::Equal, arr_tid, obj_arr_tid);
    builder
        .ins()
        .brif(is_obj_arr, store_fast, &[], ic_check, &[]);

    builder.switch_to_block(ic_check);
    let val_tid = builder.ins().load(
        types::I32,
        MemFlagsData::trusted().with_readonly(true),
        val,
        emit.heap.type_id_offset as i32,
    );
    let arr_tid64 = builder.ins().uextend(types::I64, arr_tid);
    let arr_hi = builder.ins().ishl_imm_s(arr_tid64, 32);
    let val_tid64 = builder.ins().uextend(types::I64, val_tid);
    let packed = builder.ins().bor(arr_hi, val_tid64);
    let pair0 = if emit.abi.is_32bit() && !emit.abi.is_wasm32 {
        // On 32-bit native targets without hardware 64-bit atomics (e.g. MIPS32/R5900),
        // `AastoreIc::pair0` is backed by `portable_atomic::AtomicU64`; a plain `I64` load
        // would lower to two unlocked 32-bit `lw` instructions and could tear a packed
        // `(arr_type_id << 32) | val_type_id` entry across concurrent IC updates.
        builder.ins().atomic_load(
            types::I64,
            MemFlagsData::trusted().with_volatile(true),
            ic_ptr,
        )
    } else {
        builder.ins().load(
            types::I64,
            MemFlagsData::trusted().with_volatile(true),
            ic_ptr,
            0,
        )
    };
    let hit0 = builder.ins().icmp(IntCC::Equal, packed, pair0);
    builder.ins().brif(hit0, store_fast, &[], ic_check_1, &[]);

    builder.switch_to_block(ic_check_1);
    let pair1_addr = builder
        .ins()
        .iadd_imm_s(ic_ptr, i64::from(AastoreIc::PAIR1_OFFSET));
    let pair1 = if emit.abi.is_32bit() && !emit.abi.is_wasm32 {
        builder.ins().atomic_load(
            types::I64,
            MemFlagsData::trusted().with_volatile(true),
            pair1_addr,
        )
    } else {
        builder.ins().load(
            types::I64,
            MemFlagsData::trusted().with_volatile(true),
            pair1_addr,
            0,
        )
    };
    let hit1 = builder.ins().icmp(IntCC::Equal, packed, pair1);
    builder.ins().brif(hit1, store_fast, &[], slow_block, &[]);

    builder.switch_to_block(store_fast);
    let idx_ptr = i32_to_ptr_unsigned(builder, emit.ptr_type, index);
    let byte_off = builder
        .ins()
        .ishl_imm_s(idx_ptr, i64::from(emit.abi.ref_shift));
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
        None,
        val,
        bci,
        false,
        false,
    );
    builder.ins().jump(done_block, &[]);

    builder.switch_to_block(slow_block);
    let leaf_prev = emit
        .shadow
        .spill_and_link(builder, locals, &refs, &[arr, val], bci)?;
    let bci_v = builder.ins().iconst(types::I32, bci as i64);
    let arr64 = ptr_to_i64(builder, emit.ptr_type, arr);
    let val64 = ptr_to_i64(builder, emit.ptr_type, val);
    builder.ins().call(
        emit.helpers.aastore_slow,
        &[emit.ctx_ptr, bci_v, arr64, index, val64, ic_ptr],
    );
    emit.shadow.unlink_if_leaf(builder, leaf_prev);
    emit.emit_pending_exception_check_coop(builder, locals, stack, bci);
    builder.ins().jump(done_block, &[]);

    builder.seal_block(done_block);
    builder.switch_to_block(done_block);
    emit.barrier_elision.on_safepoint_or_call();
    Ok(())
}

pub(super) fn emit_new(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    cp_idx: u16,
) -> Result<()> {
    // Escape Analysis Scalar Replacement: eliminate heap allocation completely and zero-init
    // the virtual object's Cranelift SSA field variables!
    if let Some(vobj) = emit.virtual_objs.get(&(emit.scope_id, bci)) {
        for &(var, fkind) in vobj.fields.values() {
            let zero = match fkind {
                FastFieldKind::Boolean
                | FastFieldKind::Byte
                | FastFieldKind::Char
                | FastFieldKind::Short
                | FastFieldKind::Int => builder.ins().iconst(types::I32, 0),
                FastFieldKind::Long => builder.ins().iconst(types::I64, 0),
                FastFieldKind::Reference => builder.ins().iconst(emit.ptr_type, 0),
                FastFieldKind::Float => builder.ins().f32const(0.0),
                FastFieldKind::Double => builder.ins().f64const(0.0),
            };
            builder.def_var(var, zero);
        }
        // Push a GC-safe dummy `0` handle (never dereferenced; all field accesses and null checks
        // on this allocation are intercepted via `ea_plan`, and its reference fields are rooted
        // directly in `ShadowState::virtual_ref_vars`).
        let dummy = builder.ins().iconst(emit.ptr_type, 0);
        emit.barrier_elision
            .clear_vobj_facts_for(emit.ea_plan.canonical_alloc((emit.scope_id, bci)));
        emit.barrier_elision.record_non_null(dummy);
        return stack.push_object(builder, dummy);
    }

    let refs = stack_live_refs(stack);
    let ic_ptr = emit.next_alloc_ic(builder)?;
    if emit.in_throw_only_bytecode {
        let leaf_prev = emit
            .shadow
            .spill_and_link(builder, locals, &refs, &[], bci)?;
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
        let raw_obj = builder.inst_results(call)[0];
        let obj = i64_to_ptr(builder, emit.ptr_type, raw_obj);
        emit.shadow.unlink_if_leaf(builder, leaf_prev);
        emit.emit_pending_exception_check_coop(builder, locals, stack, bci);
        emit.barrier_elision.on_safepoint_or_call();
        emit.barrier_elision.record_fresh_young(obj);
        return stack.push_object(builder, obj);
    }
    let alloc_info = emit
        .inliner
        .resolve_alloc_info(emit.declaring_class_ptr, cp_idx);

    // Compile-time fast TLAB allocation for already-initialized concrete non-finalizable classes
    // (skips `AllocIc::state` atomic load and branch completely!).
    let known_tid = if let Some(info) = &alloc_info
        && info.is_initialized
        && !info.is_finalizable
        && !info.is_reference_subclass
        && info.type_id != 0
        && info.alloc_size <= emit.heap.max_immix_object_size
    {
        if let Some(owner) = &info.owner {
            emit.ic_table.retain_owner(std::sync::Arc::clone(owner));
        }
        let slow_block = builder.create_block();
        let done_block = builder.create_block();
        builder.set_cold_block(slow_block);
        builder.append_block_param(done_block, emit.ptr_type);

        let tid_val = builder.ins().iconst(types::I32, i64::from(info.type_id));
        let size_ptr = builder
            .ins()
            .iconst(emit.ptr_type, i64::from(info.alloc_size));
        let aux_zero = builder.ins().iconst(types::I32, 0);
        emit.emit_inline_tlab_alloc(
            builder,
            size_ptr,
            Some(info.alloc_size as usize),
            tid_val,
            aux_zero,
            slow_block,
            done_block,
        );

        builder.switch_to_block(slow_block);
        let leaf_prev = emit
            .shadow
            .spill_and_link(builder, locals, &refs, &[], bci)?;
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
        let raw_obj = builder.inst_results(call)[0];
        let obj = i64_to_ptr(builder, emit.ptr_type, raw_obj);
        emit.shadow.unlink_if_leaf(builder, leaf_prev);
        emit.emit_pending_exception_check_coop(builder, locals, stack, bci);
        builder.ins().jump(done_block, &[BlockArg::Value(obj)]);

        builder.seal_block(done_block);
        builder.switch_to_block(done_block);
        let result = builder.block_params(done_block)[0];
        emit.barrier_elision.on_safepoint_or_call();
        emit.barrier_elision.record_fresh_young(result);
        emit.barrier_elision.record_type_id(result, info.type_id);
        return stack.push_object(builder, result);
    } else {
        alloc_info
            .as_ref()
            .and_then(|info| (info.type_id != 0).then_some(info.type_id))
    };

    let state = builder.ins().atomic_load(
        types::I32,
        MemFlagsData::trusted().with_volatile(true),
        ic_ptr,
    );
    let ready = builder
        .ins()
        .icmp_imm_s(IntCC::Equal, state, i64::from(AllocIc::READY));
    let fast_block = builder.create_block();
    let slow_block = builder.create_block();
    let done_block = builder.create_block();
    builder.set_cold_block(slow_block);
    builder.append_block_param(done_block, emit.ptr_type);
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
    let size_ptr = if let Some(sz) = const_size {
        builder.ins().iconst(emit.ptr_type, sz as i64)
    } else {
        let size32 = builder.ins().load(
            types::I32,
            MemFlagsData::trusted(),
            ic_ptr,
            AllocIc::ALLOC_SIZE_OFFSET,
        );
        i32_to_ptr_unsigned(builder, emit.ptr_type, size32)
    };
    let aux_zero = builder.ins().iconst(types::I32, 0);
    emit.emit_inline_tlab_alloc(
        builder, size_ptr, const_size, type_id, aux_zero, slow_block, done_block,
    );

    builder.switch_to_block(slow_block);
    let leaf_prev = emit
        .shadow
        .spill_and_link(builder, locals, &refs, &[], bci)?;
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
    let raw_obj = builder.inst_results(call)[0];
    let obj = i64_to_ptr(builder, emit.ptr_type, raw_obj);
    emit.shadow.unlink_if_leaf(builder, leaf_prev);
    emit.emit_pending_exception_check_coop(builder, locals, stack, bci);
    builder.ins().jump(done_block, &[BlockArg::Value(obj)]);

    builder.seal_block(done_block);
    builder.switch_to_block(done_block);
    let result = builder.block_params(done_block)[0];
    emit.barrier_elision.on_safepoint_or_call();
    emit.barrier_elision.record_fresh_young(result);
    if let Some(tid) = known_tid {
        emit.barrier_elision.record_type_id(result, tid);
    }
    stack.push_object(builder, result)
}

pub(super) fn emit_newarray(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    atype: &ArrayType,
) -> Result<()> {
    let count = stack.pop_int(builder)?;
    let const_len = const_i64_value(builder.func, count).and_then(|c| u32::try_from(c).ok());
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
    if emit.in_throw_only_bytecode {
        let leaf_prev = emit
            .shadow
            .spill_and_link(builder, locals, &refs, &[], bci)?;
        let bci_v = builder.ins().iconst(types::I32, bci as i64);
        let code_v = builder.ins().iconst(types::I32, i64::from(atype.code()));
        let call = builder.ins().call(
            emit.helpers.newarray_slow,
            &[emit.ctx_ptr, bci_v, code_v, count],
        );
        let raw_obj = builder.inst_results(call)[0];
        let obj = i64_to_ptr(builder, emit.ptr_type, raw_obj);
        emit.shadow.unlink_if_leaf(builder, leaf_prev);
        emit.emit_pending_exception_check_coop(builder, locals, stack, bci);
        emit.barrier_elision.on_safepoint_or_call();
        emit.barrier_elision.record_non_null(obj);
        emit.barrier_elision.record_array_length(obj, count);
        if let Some(clen) = const_len {
            emit.barrier_elision.record_const_array_length(obj, clen);
        }
        emit.barrier_elision.record_type_id(obj, type_id_const);
        return stack.push_object(builder, obj);
    }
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
    builder.append_block_param(done_block, emit.ptr_type);
    builder
        .ins()
        .brif(fast_ok, fast_block, &[], slow_block, &[]);

    builder.switch_to_block(fast_block);
    let cnt_ptr = i32_to_ptr_unsigned(builder, emit.ptr_type, count);
    let payload_bytes = if shift == 0 {
        cnt_ptr
    } else {
        builder.ins().ishl_imm_s(cnt_ptr, shift)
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
    let leaf_prev = emit
        .shadow
        .spill_and_link(builder, locals, &refs, &[], bci)?;
    let bci_v = builder.ins().iconst(types::I32, bci as i64);
    let code_v = builder.ins().iconst(types::I32, i64::from(atype.code()));
    let call = builder.ins().call(
        emit.helpers.newarray_slow,
        &[emit.ctx_ptr, bci_v, code_v, count],
    );
    let raw_obj = builder.inst_results(call)[0];
    let obj = i64_to_ptr(builder, emit.ptr_type, raw_obj);
    emit.shadow.unlink_if_leaf(builder, leaf_prev);
    emit.emit_pending_exception_check_coop(builder, locals, stack, bci);
    builder.ins().jump(done_block, &[BlockArg::Value(obj)]);

    builder.seal_block(done_block);
    builder.switch_to_block(done_block);
    let result = builder.block_params(done_block)[0];
    emit.barrier_elision.on_safepoint_or_call();
    emit.barrier_elision.record_non_null(result);
    emit.barrier_elision.record_array_length(result, count);
    if let Some(clen) = const_len {
        emit.barrier_elision.record_const_array_length(result, clen);
    }
    emit.barrier_elision.record_type_id(result, type_id_const);
    stack.push_object(builder, result)
}

pub(super) fn emit_anewarray(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    cp_idx: u16,
) -> Result<()> {
    let count = stack.pop_int(builder)?;
    let const_len = const_i64_value(builder.func, count).and_then(|c| u32::try_from(c).ok());
    let refs = stack_live_refs(stack);
    let resolved_arr = emit
        .inliner
        .resolve_anewarray_type_id(emit.declaring_class_ptr, cp_idx);
    let resolved_tid = resolved_arr.as_ref().and_then(|(tid, owner)| {
        if *tid == 0 {
            return None;
        }
        if let Some(o) = owner {
            emit.ic_table.retain_owner(std::sync::Arc::clone(o));
        }
        Some(*tid)
    });
    let ic_ptr = emit.next_alloc_ic(builder)?;
    if emit.in_throw_only_bytecode {
        let leaf_prev = emit
            .shadow
            .spill_and_link(builder, locals, &refs, &[], bci)?;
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
        let raw_obj = builder.inst_results(call)[0];
        let obj = i64_to_ptr(builder, emit.ptr_type, raw_obj);
        emit.shadow.unlink_if_leaf(builder, leaf_prev);
        emit.emit_pending_exception_check_coop(builder, locals, stack, bci);
        emit.barrier_elision.on_safepoint_or_call();
        emit.barrier_elision.record_non_null(obj);
        emit.barrier_elision.record_array_length(obj, count);
        if let Some(clen) = const_len {
            emit.barrier_elision.record_const_array_length(obj, clen);
        }
        if let Some(tid) = resolved_tid {
            emit.barrier_elision.record_type_id(obj, tid);
        }
        return stack.push_object(builder, obj);
    }
    let max_inline_elems =
        (emit.heap.max_immix_object_size - emit.heap.header_size) >> emit.abi.ref_shift;
    // Only specialize constant-size straight-line scalar zeroing for small arrays (`<= 64B`
    // payload); larger constant-length arrays share the compact dynamic loop path.
    let const_total_size = const_len.and_then(|clen| {
        if clen > max_inline_elems {
            return None;
        }
        let payload = (clen as usize) << emit.abi.ref_shift;
        let sz = (payload + emit.heap.header_size as usize + 15) & !15;
        (sz <= emit.heap.header_size as usize + 64).then_some(sz)
    });

    let slow_block = builder.create_block();
    let done_block = builder.create_block();
    builder.set_cold_block(slow_block);
    builder.append_block_param(done_block, emit.ptr_type);
    if let Some(arr_tid) = resolved_tid {
        if let Some(const_sz) = const_total_size {
            let total_size = builder.ins().iconst(emit.ptr_type, const_sz as i64);
            let tid = builder.ins().iconst(types::I32, i64::from(arr_tid));
            emit.emit_inline_tlab_alloc(
                builder,
                total_size,
                Some(const_sz),
                tid,
                count,
                slow_block,
                done_block,
            );
        } else {
            let size_ok = builder.ins().icmp_imm_s(
                IntCC::UnsignedLessThanOrEqual,
                count,
                i64::from(max_inline_elems),
            );
            let fast_block = builder.create_block();
            builder
                .ins()
                .brif(size_ok, fast_block, &[], slow_block, &[]);

            builder.switch_to_block(fast_block);
            let cnt_ptr = i32_to_ptr_unsigned(builder, emit.ptr_type, count);
            let payload_bytes = builder
                .ins()
                .ishl_imm_s(cnt_ptr, i64::from(emit.abi.ref_shift));
            let unaligned = builder
                .ins()
                .iadd_imm_s(payload_bytes, i64::from(emit.heap.header_size) + 15);
            let total_size = builder.ins().band_imm_s(unaligned, !15i64);
            let tid = builder.ins().iconst(types::I32, i64::from(arr_tid));
            emit.emit_inline_tlab_alloc(
                builder, total_size, None, tid, count, slow_block, done_block,
            );
        }
    } else {
        let state = builder.ins().atomic_load(
            types::I32,
            MemFlagsData::trusted().with_volatile(true),
            ic_ptr,
        );
        let ready = builder
            .ins()
            .icmp_imm_s(IntCC::Equal, state, i64::from(AllocIc::READY));
        let fast_ok = if const_total_size.is_some() {
            ready
        } else {
            let size_ok = builder.ins().icmp_imm_s(
                IntCC::UnsignedLessThanOrEqual,
                count,
                i64::from(max_inline_elems),
            );
            builder.ins().band(ready, size_ok)
        };
        let fast_block = builder.create_block();
        builder
            .ins()
            .brif(fast_ok, fast_block, &[], slow_block, &[]);

        builder.switch_to_block(fast_block);
        let total_size = if let Some(const_sz) = const_total_size {
            builder.ins().iconst(emit.ptr_type, const_sz as i64)
        } else {
            let cnt_ptr = i32_to_ptr_unsigned(builder, emit.ptr_type, count);
            let payload_bytes = builder
                .ins()
                .ishl_imm_s(cnt_ptr, i64::from(emit.abi.ref_shift));
            let unaligned = builder
                .ins()
                .iadd_imm_s(payload_bytes, i64::from(emit.heap.header_size) + 15);
            builder.ins().band_imm_s(unaligned, !15i64)
        };
        let tid = builder.ins().load(
            types::I32,
            MemFlagsData::trusted(),
            ic_ptr,
            AllocIc::TYPE_ID_OFFSET,
        );
        emit.emit_inline_tlab_alloc(
            builder,
            total_size,
            const_total_size,
            tid,
            count,
            slow_block,
            done_block,
        );
    }

    builder.switch_to_block(slow_block);
    let leaf_prev = emit
        .shadow
        .spill_and_link(builder, locals, &refs, &[], bci)?;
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
    let raw_obj = builder.inst_results(call)[0];
    let obj = i64_to_ptr(builder, emit.ptr_type, raw_obj);
    emit.shadow.unlink_if_leaf(builder, leaf_prev);
    emit.emit_pending_exception_check_coop(builder, locals, stack, bci);
    builder.ins().jump(done_block, &[BlockArg::Value(obj)]);

    builder.seal_block(done_block);
    builder.switch_to_block(done_block);
    let result = builder.block_params(done_block)[0];
    emit.barrier_elision.on_safepoint_or_call();
    if const_total_size.is_some() {
        emit.barrier_elision.record_fresh_young(result);
    }
    emit.barrier_elision.record_non_null(result);
    emit.barrier_elision.record_array_length(result, count);
    if let Some(clen) = const_len {
        emit.barrier_elision.record_const_array_length(result, clen);
    }
    if let Some(tid) = resolved_tid {
        emit.barrier_elision.record_type_id(result, tid);
    }
    stack.push_object(builder, result)
}

pub(super) fn emit_multianewarray(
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
    let leaf_prev = emit
        .shadow
        .spill_and_link(builder, locals, &refs, &[], bci)?;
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
    let raw_obj = builder.inst_results(call)[0];
    let obj = i64_to_ptr(builder, emit.ptr_type, raw_obj);
    emit.shadow.unlink_if_leaf(builder, leaf_prev);
    emit.emit_pending_exception_check_coop(builder, locals, stack, bci);
    emit.barrier_elision.on_safepoint_or_call();
    emit.barrier_elision.record_non_null(obj);
    stack.push_object(builder, obj)
}
