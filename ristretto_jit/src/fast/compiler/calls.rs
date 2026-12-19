//! Method invocation, callee bytecode inlining, and direct JIT-to-JIT call emitters.

use super::dispatch::{
    emit_bytecode_loop, encode_stack_value_to_u64, field_type_to_stack_type,
    field_type_to_value_kind, pop_value_by_kind, push_value_by_kind, stack_live_refs,
};
use super::ea;
use super::pipeline::{
    BytecodeAnalysis, emit_exception_dispatches, has_branch_to_zero, written_local_slots,
};
use super::{
    ActiveDeoptParent, BarrierElisionState, EmitCtx, FastHelpers, IcCursors, InlineCalleeKind,
    InlinePlanEntry, InlineProvider, KnownIntrinsic, PendingExceptionDispatch, ShadowState,
    ThrowPolicy, VirtualObject, call_target_info, class_has_final_instance_fields,
    classify_intrinsic, emit_inline_thin_monitorenter, emit_inline_thin_monitorexit,
};
use crate::Error::{InternalError, InvalidBlockAddress, UnsupportedMethod};
use crate::Result;
use crate::control_flow_graph::{self, StackType};
use crate::fast::abi::{
    CallIc, CallIcMega, CallIcMegaEntry, CallIcPic, DeoptReason, DeoptSite, FastIcTable,
    FastJitContext, FastValueKind, FlatHeapAbi, IndyIc, MAX_REG_ARGS, PIC_ENTRIES,
};
use crate::instruction::{CallTarget, call_signature};
use crate::local_type::LocalType;
use crate::local_variables::LocalVariables;
use crate::operand_stack::OperandStack;
use crate::reference_liveness::ReferenceLiveness;
use ahash::{AHashMap, AHashSet};
use cranelift::codegen::ir::{BlockArg, MemFlagsData, SigRef, StackSlot};
use cranelift::codegen::isa::TargetIsa;
use cranelift::prelude::*;
use ristretto_classfile::attributes::Attribute;
use ristretto_classfile::{ClassFile, FieldType, Method, MethodAccessFlags};
use std::any::Any;
use std::rc::Rc;
use std::sync::Arc;

fn emit_call_ic_dispatch(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    refs: &[Value],
    ref_args: &[Value],
    bci: usize,
    target: CallTarget,
    ic_ptr: Value,
    recv_val: Option<Value>,
    raw_args: &[Value],
    done_block: Block,
    is_cold: bool,
) -> Result<()> {
    let mk_block = |b: &mut FunctionBuilder<'_>| -> Block {
        let blk = b.create_block();
        if is_cold {
            b.set_cold_block(blk);
        }
        blk
    };
    let slow_block = builder.create_block();
    builder.set_cold_block(slow_block);
    let is_leaf = emit.shadow.leaf_meta.is_some();

    match target {
        CallTarget::Virtual(_) | CallTarget::Interface(_, _) => {
            let recv = recv_val.ok_or_else(|| InternalError("missing call receiver".to_owned()))?;
            let prefer_mega_first = !is_cold
                && emit.inliner.is_call_site_megamorphic(
                    emit.declaring_class_ptr,
                    emit.scope_id,
                    bci,
                );
            let direct_block = mk_block(builder);
            let poly_block = mk_block(builder);
            let mega_valid = mk_block(builder);
            builder.append_block_param(mega_valid, types::I64);
            let fast_call_block = mk_block(builder);
            builder.append_block_param(fast_call_block, types::I64);

            let check_state_block = prefer_mega_first.then(|| {
                // Known-megamorphic site: check `ic.mega_ptr != 0` on the very first branch
                // (1 atomic load + 1 branch, skipping `state` load and DIRECT/POLY checks!).
                let fallback_state = builder.create_block();
                builder.set_cold_block(fallback_state);
                let mega_ptr_addr = builder
                    .ins()
                    .iadd_imm_s(ic_ptr, i64::from(CallIc::MEGA_PTR_OFFSET));
                let mega_ptr =
                    builder
                        .ins()
                        .atomic_load(types::I64, MemFlagsData::trusted(), mega_ptr_addr);
                builder.ins().brif(
                    mega_ptr,
                    mega_valid,
                    &[BlockArg::Value(mega_ptr)],
                    fallback_state,
                    &[],
                );
                builder.seal_block(fallback_state);
                builder.switch_to_block(fallback_state);
                fallback_state
            });

            let state = builder
                .ins()
                .atomic_load(types::I32, MemFlagsData::trusted(), ic_ptr);

            // Fast path 1: single-target devirtualized call (`final`, `private`, or CHA unique
            // virtual/interface target) — 1 branch, zero PIC/type_id lookup.
            let is_direct =
                builder
                    .ins()
                    .icmp_imm_s(IntCC::Equal, state, i64::from(CallIc::DIRECT_FAST));
            let check_poly = mk_block(builder);
            builder
                .ins()
                .brif(is_direct, direct_block, &[], check_poly, &[]);
            builder.seal_block(direct_block);
            builder.seal_block(check_poly);

            builder.switch_to_block(direct_block);
            emit.emit_null_check(builder, locals, refs, recv, bci)?;
            let fn_addr = builder
                .ins()
                .iadd_imm_s(ic_ptr, i64::from(CallIc::FN_PTR_OFFSET));
            let fn_ptr = builder
                .ins()
                .atomic_load(types::I64, MemFlagsData::trusted(), fn_addr);
            builder
                .ins()
                .jump(fast_call_block, &[BlockArg::Value(fn_ptr)]);

            // Fast path 2: 1..4-entry polymorphic inline cache (PIC).
            builder.switch_to_block(check_poly);
            let is_poly =
                builder
                    .ins()
                    .icmp_imm_s(IntCC::Equal, state, i64::from(CallIc::POLYMORPHIC_FAST));
            if check_state_block.is_some() {
                builder
                    .ins()
                    .brif(is_poly, poly_block, &[], slow_block, &[]);
            } else {
                let check_mega = mk_block(builder);
                let mega_block = mk_block(builder);
                builder
                    .ins()
                    .brif(is_poly, poly_block, &[], check_mega, &[]);
                builder.seal_block(check_mega);

                // Fast path 3: open-addressed megamorphic dispatch table.
                builder.switch_to_block(check_mega);
                let is_mega =
                    builder
                        .ins()
                        .icmp_imm_s(IntCC::Equal, state, i64::from(CallIc::MEGAMORPHIC));
                builder
                    .ins()
                    .brif(is_mega, mega_block, &[], slow_block, &[]);
                builder.seal_block(mega_block);

                builder.switch_to_block(mega_block);
                let mega_ptr_addr = builder
                    .ins()
                    .iadd_imm_s(ic_ptr, i64::from(CallIc::MEGA_PTR_OFFSET));
                let mega_ptr =
                    builder
                        .ins()
                        .atomic_load(types::I64, MemFlagsData::trusted(), mega_ptr_addr);
                builder.ins().brif(
                    mega_ptr,
                    mega_valid,
                    &[BlockArg::Value(mega_ptr)],
                    slow_block,
                    &[],
                );
            }
            builder.seal_block(poly_block);
            builder.seal_block(mega_valid);

            // Single-load immutable PIC dispatch (zero seqlock, zero per-slot atomics).
            builder.switch_to_block(poly_block);
            emit.emit_null_check(builder, locals, refs, recv, bci)?;
            let pic_ptr_addr = builder
                .ins()
                .iadd_imm_s(ic_ptr, i64::from(CallIc::PIC_PTR_OFFSET));
            let pic_ptr =
                builder
                    .ins()
                    .atomic_load(types::I64, MemFlagsData::trusted(), pic_ptr_addr);
            let pic_valid = mk_block(builder);
            builder.ins().brif(pic_ptr, pic_valid, &[], slow_block, &[]);
            builder.seal_block(pic_valid);

            builder.switch_to_block(pic_valid);
            let actual_tid = builder.ins().load(
                types::I32,
                MemFlagsData::trusted().with_readonly(true),
                recv,
                emit.heap.type_id_offset as i32,
            );
            let probe_entry = mk_block(builder);
            builder
                .ins()
                .brif(actual_tid, probe_entry, &[], slow_block, &[]);
            builder.seal_block(probe_entry);

            let mut cur_probe = probe_entry;
            for slot in 0..PIC_ENTRIES {
                builder.switch_to_block(cur_probe);
                let cached_tid = builder.ins().load(
                    types::I32,
                    MemFlagsData::trusted().with_readonly(true),
                    pic_ptr,
                    CallIcPic::tid_offset(slot),
                );
                let tid_match = builder.ins().icmp(IntCC::Equal, actual_tid, cached_tid);
                let hit_load_block = mk_block(builder);
                let miss_block = mk_block(builder);
                builder
                    .ins()
                    .brif(tid_match, hit_load_block, &[], miss_block, &[]);
                builder.seal_block(hit_load_block);
                builder.seal_block(miss_block);

                builder.switch_to_block(hit_load_block);
                let fn_ptr = builder.ins().load(
                    types::I64,
                    MemFlagsData::trusted().with_readonly(true),
                    pic_ptr,
                    CallIcPic::fn_offset(slot),
                );
                builder
                    .ins()
                    .jump(fast_call_block, &[BlockArg::Value(fn_ptr)]);

                builder.switch_to_block(miss_block);
                if slot + 1 < PIC_ENTRIES {
                    let next_probe = mk_block(builder);
                    builder
                        .ins()
                        .brif(cached_tid, next_probe, &[], slow_block, &[]);
                    builder.seal_block(next_probe);
                    cur_probe = next_probe;
                } else {
                    builder.ins().jump(slow_block, &[]);
                }
            }

            // Lock-free inline contiguous open-addressed megamorphic dispatch (2-cycle hash +
            // inline linear probe loop over `[mega_ptr + 16]` -> `call_indirect`, zero secondary
            // pointer chase, zero false misses).
            builder.switch_to_block(mega_valid);
            let mega_ptr = builder.block_params(mega_valid)[0];
            emit.emit_null_check(builder, locals, refs, recv, bci)?;
            let mega_tid = builder.ins().load(
                types::I32,
                MemFlagsData::trusted().with_readonly(true),
                recv,
                emit.heap.type_id_offset as i32,
            );
            let mega_probe_init = mk_block(builder);
            builder
                .ins()
                .brif(mega_tid, mega_probe_init, &[], slow_block, &[]);
            builder.seal_block(mega_probe_init);

            builder.switch_to_block(mega_probe_init);
            let mask32 = builder.ins().load(
                types::I32,
                MemFlagsData::trusted().with_readonly(true),
                mega_ptr,
                CallIcMega::MASK_OFFSET,
            );
            let entries_ptr = builder
                .ins()
                .iadd_imm_s(mega_ptr, i64::from(CallIcMega::ENTRIES_OFFSET));
            let h1 = builder.ins().ushr_imm_s(mega_tid, 8);
            let h = builder.ins().bxor(mega_tid, h1);
            let idx0 = builder.ins().band(h, mask32);

            let mega_probe_loop = mk_block(builder);
            builder.append_block_param(mega_probe_loop, types::I32);
            let mega_hit = mk_block(builder);
            builder.append_block_param(mega_hit, types::I64);
            let mega_miss = mk_block(builder);
            let mega_next = mk_block(builder);
            builder
                .ins()
                .jump(mega_probe_loop, &[BlockArg::Value(idx0)]);

            builder.switch_to_block(mega_probe_loop);
            let cur_idx = builder.block_params(mega_probe_loop)[0];
            let cur_idx64 = builder.ins().uextend(types::I64, cur_idx);
            let cur_off = builder.ins().ishl_imm_s(cur_idx64, 4);
            let cur_slot = builder.ins().iadd(entries_ptr, cur_off);
            let slot_tid = builder.ins().load(
                types::I32,
                MemFlagsData::trusted().with_readonly(true),
                cur_slot,
                CallIcMegaEntry::TID_OFFSET,
            );
            let tid_hit = builder.ins().icmp(IntCC::Equal, mega_tid, slot_tid);
            builder.ins().brif(
                tid_hit,
                mega_hit,
                &[BlockArg::Value(cur_slot)],
                mega_miss,
                &[],
            );
            builder.seal_block(mega_hit);
            builder.seal_block(mega_miss);

            builder.switch_to_block(mega_miss);
            builder
                .ins()
                .brif(slot_tid, mega_next, &[], slow_block, &[]);
            builder.seal_block(mega_next);

            builder.switch_to_block(mega_next);
            let next_idx_raw = builder.ins().iadd_imm_s(cur_idx, 1);
            let next_idx = builder.ins().band(next_idx_raw, mask32);
            builder
                .ins()
                .jump(mega_probe_loop, &[BlockArg::Value(next_idx)]);
            builder.seal_block(mega_probe_loop);

            builder.switch_to_block(mega_hit);
            let hit_slot = builder.block_params(mega_hit)[0];
            let hit_fn = builder.ins().load(
                types::I64,
                MemFlagsData::trusted().with_readonly(true),
                hit_slot,
                CallIcMegaEntry::FN_PTR_OFFSET,
            );
            builder
                .ins()
                .jump(fast_call_block, &[BlockArg::Value(hit_fn)]);
            builder.seal_block(fast_call_block);

            builder.switch_to_block(fast_call_block);
            let target_fn_ptr = builder.block_params(fast_call_block)[0];
            let leaf_state = if is_leaf {
                emit.shadow.spill_and_link_for_call(
                    builder,
                    locals,
                    refs,
                    ref_args,
                    bci,
                    emit.helpers.throw_stack_overflow,
                    emit.epilogue_block,
                )?
            } else {
                None
            };
            let ret = emit_direct_call_indirect(emit, builder, target_fn_ptr, raw_args)?;
            emit.shadow.unlink_for_call(builder, leaf_state);
            emit.emit_pending_exception_check(builder, bci);
            builder.ins().jump(done_block, &[BlockArg::Value(ret)]);
        }
        CallTarget::Special(_) => {
            let state = builder
                .ins()
                .atomic_load(types::I32, MemFlagsData::trusted(), ic_ptr);
            let recv = recv_val.ok_or_else(|| InternalError("missing call receiver".to_owned()))?;
            let direct_block = mk_block(builder);
            let check_noop = mk_block(builder);
            let is_direct =
                builder
                    .ins()
                    .icmp_imm_s(IntCC::Equal, state, i64::from(CallIc::DIRECT_FAST));
            builder
                .ins()
                .brif(is_direct, direct_block, &[], check_noop, &[]);
            builder.seal_block(direct_block);
            builder.seal_block(check_noop);

            builder.switch_to_block(check_noop);
            let is_noop =
                builder
                    .ins()
                    .icmp_imm_s(IntCC::Equal, state, i64::from(CallIc::NOOP_INIT));
            let noop_block = mk_block(builder);
            builder
                .ins()
                .brif(is_noop, noop_block, &[], slow_block, &[]);
            builder.seal_block(noop_block);

            builder.switch_to_block(noop_block);
            emit.emit_null_check(builder, locals, refs, recv, bci)?;
            let zero = builder.ins().iconst(types::I64, 0);
            builder.ins().jump(done_block, &[BlockArg::Value(zero)]);

            builder.switch_to_block(direct_block);
            emit.emit_null_check(builder, locals, refs, recv, bci)?;
            let fn_addr = builder
                .ins()
                .iadd_imm_s(ic_ptr, i64::from(CallIc::FN_PTR_OFFSET));
            let fn_ptr = builder
                .ins()
                .atomic_load(types::I64, MemFlagsData::trusted(), fn_addr);
            let leaf_state = if is_leaf {
                emit.shadow.spill_and_link_for_call(
                    builder,
                    locals,
                    refs,
                    ref_args,
                    bci,
                    emit.helpers.throw_stack_overflow,
                    emit.epilogue_block,
                )?
            } else {
                None
            };
            let ret = emit_direct_call_indirect(emit, builder, fn_ptr, raw_args)?;
            emit.shadow.unlink_for_call(builder, leaf_state);
            emit.emit_pending_exception_check(builder, bci);
            builder.ins().jump(done_block, &[BlockArg::Value(ret)]);
        }
        CallTarget::Static(_) => {
            let state = builder
                .ins()
                .atomic_load(types::I32, MemFlagsData::trusted(), ic_ptr);
            let direct_block = mk_block(builder);
            let is_direct =
                builder
                    .ins()
                    .icmp_imm_s(IntCC::Equal, state, i64::from(CallIc::DIRECT_FAST));
            builder
                .ins()
                .brif(is_direct, direct_block, &[], slow_block, &[]);
            builder.seal_block(direct_block);

            builder.switch_to_block(direct_block);
            let fn_addr = builder
                .ins()
                .iadd_imm_s(ic_ptr, i64::from(CallIc::FN_PTR_OFFSET));
            let fn_ptr = builder
                .ins()
                .atomic_load(types::I64, MemFlagsData::trusted(), fn_addr);
            let leaf_state = if is_leaf {
                emit.shadow.spill_and_link_for_call(
                    builder,
                    locals,
                    refs,
                    ref_args,
                    bci,
                    emit.helpers.throw_stack_overflow,
                    emit.epilogue_block,
                )?
            } else {
                None
            };
            let ret = emit_direct_call_indirect(emit, builder, fn_ptr, raw_args)?;
            emit.shadow.unlink_for_call(builder, leaf_state);
            emit.emit_pending_exception_check(builder, bci);
            builder.ins().jump(done_block, &[BlockArg::Value(ret)]);
        }
    }

    builder.seal_block(slow_block);
    builder.switch_to_block(slow_block);
    let slow_leaf_state = if is_leaf {
        emit.shadow.spill_and_link_for_call(
            builder,
            locals,
            refs,
            ref_args,
            bci,
            emit.helpers.throw_stack_overflow,
            emit.epilogue_block,
        )?
    } else {
        None
    };
    let slow_ret = emit_slow_invoke(
        emit,
        builder,
        bci,
        target,
        ic_ptr,
        raw_args,
        slow_leaf_state,
    );
    builder.ins().jump(done_block, &[BlockArg::Value(slow_ret)]);
    Ok(())
}

fn emit_slow_invoke(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    bci: usize,
    target: CallTarget,
    ic_ptr: Value,
    raw_args: &[Value],
    leaf_call_state: Option<(Value, Value)>,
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
    emit.shadow.unlink_for_call(builder, leaf_call_state);
    emit.emit_pending_exception_check(builder, bci);
    slow_ret
}

pub(super) fn emit_invoke(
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
        emit.isa.has_native_fma(),
    ) {
        match intrinsic {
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
            KnownIntrinsic::LongNumberOfTrailingZeros => {
                let v = stack.pop_long(builder)?;
                let tz64 = builder.ins().ctz(v);
                let tz32 = builder.ins().ireduce(types::I32, tz64);
                return stack.push_int(builder, tz32);
            }
            KnownIntrinsic::IntNumberOfTrailingZeros => {
                let v = stack.pop_int(builder)?;
                let tz = builder.ins().ctz(v);
                return stack.push_int(builder, tz);
            }
            KnownIntrinsic::LongBitCount => {
                let v = stack.pop_long(builder)?;
                let bc64 = builder.ins().popcnt(v);
                let bc32 = builder.ins().ireduce(types::I32, bc64);
                return stack.push_int(builder, bc32);
            }
            KnownIntrinsic::IntBitCount => {
                let v = stack.pop_int(builder)?;
                let bc = builder.ins().popcnt(v);
                return stack.push_int(builder, bc);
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
            KnownIntrinsic::MathAbsInt => {
                let v = stack.pop_int(builder)?;
                let a = builder.ins().iabs(v);
                return stack.push_int(builder, a);
            }
            KnownIntrinsic::MathAbsLong => {
                let v = stack.pop_long(builder)?;
                let a = builder.ins().iabs(v);
                return stack.push_long(builder, a);
            }
            KnownIntrinsic::MathAbsFloat => {
                let v = stack.pop_float(builder)?;
                let a = builder.ins().fabs(v);
                return stack.push_float(builder, a);
            }
            KnownIntrinsic::MathAbsDouble => {
                let v = stack.pop_double(builder)?;
                let a = builder.ins().fabs(v);
                return stack.push_double(builder, a);
            }
            KnownIntrinsic::MathSqrt => {
                let v = stack.pop_double(builder)?;
                let r = builder.ins().sqrt(v);
                return stack.push_double(builder, r);
            }
            KnownIntrinsic::MathSin => {
                let v = stack.pop_double(builder)?;
                let call = builder.ins().call(emit.helpers.sin, &[v]);
                let r = builder.inst_results(call)[0];
                return stack.push_double(builder, r);
            }
            KnownIntrinsic::MathCos => {
                let v = stack.pop_double(builder)?;
                let call = builder.ins().call(emit.helpers.cos, &[v]);
                let r = builder.inst_results(call)[0];
                return stack.push_double(builder, r);
            }
            KnownIntrinsic::MathFmaDouble => {
                let c = stack.pop_double(builder)?;
                let b = stack.pop_double(builder)?;
                let a = stack.pop_double(builder)?;
                let r = builder.ins().fma(a, b, c);
                return stack.push_double(builder, r);
            }
            KnownIntrinsic::DoubleToRawLongBits => {
                let v = stack.pop_double(builder)?;
                let bits = builder.ins().bitcast(types::I64, MemFlagsData::new(), v);
                return stack.push_long(builder, bits);
            }
            KnownIntrinsic::DoubleLongBitsToDouble => {
                let bits = stack.pop_long(builder)?;
                let v = builder.ins().bitcast(types::F64, MemFlagsData::new(), bits);
                return stack.push_double(builder, v);
            }
            KnownIntrinsic::FloatToRawIntBits => {
                let v = stack.pop_float(builder)?;
                let bits = builder.ins().bitcast(types::I32, MemFlagsData::new(), v);
                return stack.push_int(builder, bits);
            }
            KnownIntrinsic::FloatIntBitsToFloat => {
                let bits = stack.pop_int(builder)?;
                let v = builder.ins().bitcast(types::F32, MemFlagsData::new(), bits);
                return stack.push_float(builder, v);
            }
            KnownIntrinsic::ObjectInit => {
                let recv = stack.pop_object(builder)?;
                if !emit
                    .ea_plan
                    .scalar_non_null_calls
                    .contains(&(emit.scope_id, bci))
                {
                    let refs = stack_live_refs(stack);
                    emit.emit_null_check(builder, locals, &refs, recv, bci)?;
                }
                emit.barrier_elision.record_non_null(recv);
                return Ok(());
            }
        }
    }

    // 2. Inline planned hot callees directly into the caller's Cranelift CFG.
    let (cp_idx, has_recv, kind_code) = call_target_info(target);
    let (param_types, ret_type) = call_signature(emit.constant_pool, target)?;

    // 2a. Tail Self-Recursion Elimination (TCE): lower provably direct tail self-calls into a
    // direct jump back to `block_zero` with a bounded depth guard (`StackOverflowError`-safe) and
    // cooperative GC safepoint poll.
    if emit
        .tail_call
        .as_ref()
        .is_some_and(|tc| tc.tail_bcis.contains(&bci))
    {
        let total_args = param_types.len() + usize::from(has_recv);
        if stack.len() == total_args {
            let (loop_block, param_slots, depth_var) = {
                let tc = emit
                    .tail_call
                    .as_ref()
                    .ok_or_else(|| InternalError("missing tail call target".to_owned()))?;
                (tc.loop_block, tc.param_slots.clone(), tc.depth_var)
            };
            let mut typed_args: Vec<(StackType, Value)> = Vec::with_capacity(total_args);
            let mut ref_args: Vec<Value> = Vec::new();
            for ft in param_types.iter().rev() {
                let vk = field_type_to_value_kind(ft);
                let st = field_type_to_stack_type(ft);
                let val = pop_value_by_kind(builder, stack, vk)?;
                if vk == FastValueKind::Object {
                    ref_args.push(val);
                }
                typed_args.push((st, val));
            }
            let recv_val = if has_recv {
                let r = stack.pop_object(builder)?;
                ref_args.push(r);
                typed_args.push((StackType::Reference, r));
                Some(r)
            } else {
                None
            };
            typed_args.reverse();
            if let Some(recv) = recv_val {
                emit.emit_null_check(builder, locals, &[], recv, bci)?;
            }
            for (&(slot, slot_ty), &(_, val)) in param_slots.iter().zip(typed_args.iter()) {
                locals.set_by_stack_type(builder, slot, slot_ty, val)?;
            }
            let prev_d = builder.use_var(depth_var);
            let next_d = builder.ins().iadd_imm_s(prev_d, 1);
            builder.def_var(depth_var, next_d);
            let overflowed =
                builder
                    .ins()
                    .icmp_imm_u(IntCC::UnsignedGreaterThanOrEqual, next_d, 4096);
            let overflow_blk = builder.create_block();
            let poll_blk = builder.create_block();
            builder.set_cold_block(overflow_blk);
            builder
                .ins()
                .brif(overflowed, overflow_blk, &[], poll_blk, &[]);

            builder.switch_to_block(overflow_blk);
            emit.shadow.spill_inherited_and_extra(builder, &[], bci);
            let bci_v = builder.ins().iconst(types::I32, bci as i64);
            builder
                .ins()
                .call(emit.helpers.throw_stack_overflow, &[emit.ctx_ptr, bci_v]);
            let zero_ret = builder.ins().iconst(types::I64, 0);
            builder
                .ins()
                .jump(emit.epilogue_block, &[BlockArg::Value(zero_ret)]);

            builder.switch_to_block(poll_blk);
            let sp_flag_ptr = emit.safepoint_flag_ptr.unwrap_or_else(|| {
                let ptr_type = builder.func.dfg.value_type(emit.ctx_ptr);
                builder.ins().load(
                    ptr_type,
                    MemFlagsData::trusted().with_readonly(true),
                    emit.ctx_ptr,
                    FastJitContext::SAFEPOINT_FLAG_OFFSET,
                )
            });
            let flag = builder
                .ins()
                .atomic_load(types::I8, MemFlagsData::trusted(), sp_flag_ptr);
            let cold_poll = builder.create_block();
            builder.set_cold_block(cold_poll);
            builder.ins().brif(flag, cold_poll, &[], loop_block, &[]);

            builder.switch_to_block(cold_poll);
            emit.shadow.spill_inherited_and_extra(builder, &ref_args, 0);
            builder
                .ins()
                .call(emit.helpers.safepoint_poll, &[emit.ctx_ptr]);
            builder.ins().jump(loop_block, &[]);

            emit.block_terminated_override = true;
            return Ok(());
        }
    }

    if let Some(plan_entry) = emit.inline_plan.get(&(emit.scope_id, bci)).cloned() {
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
            if !emit
                .ea_plan
                .scalar_non_null_calls
                .contains(&(emit.scope_id, bci))
            {
                emit.emit_null_check(builder, locals, &remaining_refs, recv, bci)?;
            }
            emit.barrier_elision.record_non_null(recv);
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

        let caller_has_handler = matches!(emit.throw_policy, ThrowPolicy::Local { .. }) && {
            let pc_u16 = u16::try_from(bci).unwrap_or(u16::MAX);
            emit.exception_table
                .iter()
                .any(|e| e.range_pc.contains(&pc_u16))
        };

        let encode_fallback_args = |b: &mut FunctionBuilder<'_>| -> (Vec<Value>, Vec<Value>) {
            let kinds = has_recv
                .then_some(FastValueKind::Object)
                .into_iter()
                .chain(param_types.iter().map(field_type_to_value_kind));
            let mut raw_args = Vec::with_capacity(typed_args.len());
            let mut ref_args = Vec::new();
            for ((_, value), kind) in typed_args.iter().zip(kinds) {
                raw_args.push(encode_stack_value_to_u64(b, kind, *value));
                if kind == FastValueKind::Object {
                    ref_args.push(*value);
                }
            }
            (raw_args, ref_args)
        };

        match plan_entry {
            InlinePlanEntry::Unconditional {
                child_scope_id,
                child_inline_frame_id,
                kind,
            } => {
                let already_cha_verified =
                    recv_val.is_some_and(|r| emit.barrier_elision.is_cha_verified(r));
                let skip_ic_guard = kind == InlineCalleeKind::Direct
                    || already_cha_verified
                    || emit
                        .ea_plan
                        .scalar_exact_cha_sites
                        .contains(&(emit.scope_id, bci));
                if !skip_ic_guard {
                    let inline_body = builder.create_block();
                    let invalidated = builder.create_block();
                    builder.set_cold_block(invalidated);

                    if emit.scope_id == 0
                        && !emit.has_monitors
                        && emit.ea_plan.scalar_allocs.is_empty()
                        && let Some(slot_kinds) = emit.deopt_local_types.get(&bci).cloned()
                    {
                        // One-way CHA deopt guard: reads the per-function `cha_valid` flag once
                        // per unique receiver SSA value and exits directly to `epilogue_block` via
                        // `DEOPT_TRAP` if invalidated — zero cold-call merges into the hot path!
                        let ptr_type = builder.func.dfg.value_type(emit.ctx_ptr);
                        let cha_ptr = builder
                            .ins()
                            .iconst(ptr_type, emit.ic_table.cha_valid_ptr() as usize as i64);
                        let valid =
                            builder
                                .ins()
                                .atomic_load(types::I32, MemFlagsData::trusted(), cha_ptr);
                        builder
                            .ins()
                            .brif(valid, inline_body, &[], invalidated, &[]);
                        builder.seal_block(inline_body);
                        builder.seal_block(invalidated);

                        builder.switch_to_block(invalidated);
                        let live_refs: AHashSet<usize> = emit.shadow.liveness.at(bci)?.collect();
                        let zero_i64 = builder.ins().iconst(types::I64, 0);
                        let mut encoded_locals = Vec::with_capacity(slot_kinds.len());
                        for (slot, slot_kind) in slot_kinds {
                            let encoded = if slot_kind == FastValueKind::Object
                                && !live_refs.contains(&usize::from(slot))
                            {
                                zero_i64
                            } else if let Some(val) =
                                locals.get_by_kind(builder, usize::from(slot), slot_kind)
                            {
                                encode_stack_value_to_u64(builder, slot_kind, val)
                            } else {
                                zero_i64
                            };
                            encoded_locals.push((slot, slot_kind, encoded));
                        }
                        let mut encoded_stack: Vec<(FastValueKind, Value)> = stack
                            .snapshot_typed(builder)
                            .into_iter()
                            .map(|(sk, sv)| (sk, encode_stack_value_to_u64(builder, sk, sv)))
                            .collect();
                        let arg_kinds = has_recv
                            .then_some(FastValueKind::Object)
                            .into_iter()
                            .chain(param_types.iter().map(field_type_to_value_kind));
                        for ((_, val), ak) in typed_args.iter().zip(arg_kinds) {
                            encoded_stack.push((ak, encode_stack_value_to_u64(builder, ak, *val)));
                        }
                        let (_, ref_args) = encode_fallback_args(builder);
                        let leaf_prev = emit.shadow.spill_and_link(
                            builder,
                            locals,
                            &remaining_refs,
                            &ref_args,
                            bci,
                        )?;
                        emit.emit_deopt_trap(
                            builder,
                            emit.declaring_class_ptr,
                            emit.declaring_method_ptr,
                            &encoded_locals,
                            &encoded_stack,
                            bci,
                            DeoptReason::ClassHierarchyInvalidated,
                            leaf_prev,
                        );
                    } else {
                        let ic = emit.next_call_ic(builder, CallIc::INLINED, bci)?;
                        let state =
                            builder
                                .ins()
                                .atomic_load(types::I32, MemFlagsData::trusted(), ic);
                        let valid = builder.ins().icmp_imm_s(
                            IntCC::Equal,
                            state,
                            i64::from(CallIc::INLINED),
                        );
                        builder
                            .ins()
                            .brif(valid, inline_body, &[], invalidated, &[]);
                        builder.seal_block(inline_body);
                        builder.seal_block(invalidated);

                        builder.switch_to_block(invalidated);
                        let (raw_args, ref_args) = encode_fallback_args(builder);
                        if emit.shadow.leaf_meta.is_none() {
                            emit.shadow
                                .spill(builder, locals, &remaining_refs, &ref_args, bci)?;
                        }
                        emit_call_ic_dispatch(
                            emit,
                            builder,
                            locals,
                            &remaining_refs,
                            &ref_args,
                            bci,
                            target,
                            ic,
                            recv_val,
                            &raw_args,
                            inline_done_block,
                            true,
                        )?;
                    }
                    builder.switch_to_block(inline_body);
                    // Once `cha_valid` passes for an already-allocated non-null receiver SSA
                    // value, its immutable runtime class cannot be any future subclass.
                    if let Some(recv) = recv_val {
                        emit.barrier_elision.record_cha_verified(recv);
                    }
                }

                let mut local_lazy_dispatch: Option<Block> = None;
                let inliner = emit.inliner;
                let inline_plan = emit.inline_plan;
                let scope_analyses = emit.scope_analyses;
                let ea_plan = emit.ea_plan;
                let virtual_objs = emit.virtual_objs;
                let caller_class_ptr = emit.declaring_class_ptr;
                let elide_sync_lock = emit
                    .ea_plan
                    .no_escape_lock_sites
                    .contains(&(emit.scope_id, bci));
                let mut child_elision = Some(emit.barrier_elision.seed_for_inline(&typed_args));
                let mut emitted_return = false;
                let mut inline_err: Option<crate::Error> = None;
                let found = {
                    let mut run_inline =
                        |callee_cf: &ClassFile<'_>,
                         callee_method: &Method,
                         callee_class_ptr: usize,
                         callee_method_ptr: usize,
                         _callee_kind: InlineCalleeKind,
                         _owner: Option<Arc<dyn Any + Send + Sync>>| {
                            let child_policy = match &mut emit.throw_policy {
                                ThrowPolicy::LazyDispatch(parent_slot) => {
                                    ThrowPolicy::LazyDispatch(parent_slot)
                                }
                                ThrowPolicy::Local { .. } if caller_has_handler => {
                                    ThrowPolicy::LazyDispatch(&mut local_lazy_dispatch)
                                }
                                ThrowPolicy::Local {
                                    fallback: Some(parent_fallback),
                                } => ThrowPolicy::LazyDispatch(parent_fallback),
                                ThrowPolicy::Local { fallback: None }
                                | ThrowPolicy::DirectEpilogue => ThrowPolicy::DirectEpilogue,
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
                                emit.has_calls,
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
                                emit.call_site_locations,
                                emit.deopt_sites,
                                emit.deopt_chain,
                                inliner,
                                inline_plan,
                                scope_analyses,
                                ea_plan,
                                virtual_objs,
                                child_elision.take().unwrap_or_default(),
                                elide_sync_lock,
                                builder,
                                callee_cf,
                                callee_method,
                                callee_class_ptr,
                                callee_method_ptr,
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
            }
            InlinePlanEntry::Guarded { targets } => {
                // Profile-guided grouped guarded virtual/interface inline: concrete receiver
                // `type_id`s inheriting the exact same target method share one inlined body!
                let recv =
                    recv_val.ok_or_else(|| InternalError("missing guarded receiver".to_owned()))?;
                let actual_tid = if let Some(known) = emit.barrier_elision.known_type_id(recv) {
                    builder.ins().iconst(types::I32, i64::from(known))
                } else {
                    builder.ins().load(
                        types::I32,
                        MemFlagsData::trusted().with_readonly(true),
                        recv,
                        emit.heap.type_id_offset as i32,
                    )
                };

                let mut body_blocks = Vec::with_capacity(targets.len());
                for _ in &targets {
                    body_blocks.push(builder.create_block());
                }
                let miss_block = builder.create_block();
                builder.set_cold_block(miss_block);

                let mut checks: Vec<(u32, usize)> = Vec::new();
                for (target_idx, gt) in targets.iter().enumerate() {
                    for &expected_tid in &gt.expected_type_ids {
                        checks.push((expected_tid, target_idx));
                    }
                }
                for (c_idx, &(expected_tid, target_idx)) in checks.iter().enumerate() {
                    let is_match =
                        builder
                            .ins()
                            .icmp_imm_s(IntCC::Equal, actual_tid, i64::from(expected_tid));
                    let next_check = if c_idx + 1 < checks.len() {
                        builder.create_block()
                    } else {
                        miss_block
                    };
                    builder
                        .ins()
                        .brif(is_match, body_blocks[target_idx], &[], next_check, &[]);
                    if c_idx + 1 < checks.len() {
                        builder.seal_block(next_check);
                        builder.switch_to_block(next_check);
                    }
                }
                builder.seal_block(miss_block);
                for &blk in &body_blocks {
                    builder.seal_block(blk);
                }

                // Cold miss fallback: dispatch via full CallIc fast path (`DIRECT_FAST` /
                // `POLYMORPHIC_FAST` / `MEGAMORPHIC` -> `call_indirect`) with every internal
                // block marked cold so miss code stays out of hot L1 I-cache lines.
                builder.switch_to_block(miss_block);
                let ic = emit.next_call_ic(builder, CallIc::UNRESOLVED, bci)?;
                let (raw_args, ref_args) = encode_fallback_args(builder);
                if emit.shadow.leaf_meta.is_none() {
                    emit.shadow
                        .spill(builder, locals, &remaining_refs, &ref_args, bci)?;
                }
                emit_call_ic_dispatch(
                    emit,
                    builder,
                    locals,
                    &remaining_refs,
                    &ref_args,
                    bci,
                    target,
                    ic,
                    recv_val,
                    &raw_args,
                    inline_done_block,
                    true,
                )?;

                let mut local_lazy_dispatch: Option<Block> = None;
                let inliner = emit.inliner;
                let inline_plan = emit.inline_plan;
                let scope_analyses = emit.scope_analyses;
                let ea_plan = emit.ea_plan;
                let virtual_objs = emit.virtual_objs;
                let caller_class_ptr = emit.declaring_class_ptr;
                let caller_scope_id = emit.scope_id;
                let mut emitted_targets = vec![false; targets.len()];
                let mut emitted_count = 0usize;
                let mut inline_err: Option<crate::Error> = None;

                {
                    let mut run_spec =
                        |expected_tid: u32,
                         callee_cf: &ClassFile<'_>,
                         callee_method: &Method,
                         callee_class_ptr: usize,
                         callee_method_ptr: usize,
                         _owner: Option<Arc<dyn Any + Send + Sync>>| {
                            if inline_err.is_some() {
                                return;
                            }
                            let Some(pos) = targets
                                .iter()
                                .position(|gt| gt.expected_type_ids.contains(&expected_tid))
                            else {
                                return;
                            };
                            if emitted_targets[pos] {
                                return;
                            }
                            emitted_targets[pos] = true;
                            let gt = &targets[pos];
                            builder.switch_to_block(body_blocks[pos]);
                            let mut child_elision =
                                emit.barrier_elision.seed_for_inline(&typed_args);
                            if gt.expected_type_ids.len() == 1 {
                                child_elision.record_type_id(recv, expected_tid);
                            }
                            let child_policy = match &mut emit.throw_policy {
                                ThrowPolicy::LazyDispatch(parent_slot) => {
                                    ThrowPolicy::LazyDispatch(parent_slot)
                                }
                                ThrowPolicy::Local { .. } if caller_has_handler => {
                                    ThrowPolicy::LazyDispatch(&mut local_lazy_dispatch)
                                }
                                ThrowPolicy::Local {
                                    fallback: Some(parent_fallback),
                                } => ThrowPolicy::LazyDispatch(parent_fallback),
                                ThrowPolicy::Local { fallback: None }
                                | ThrowPolicy::DirectEpilogue => ThrowPolicy::DirectEpilogue,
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
                                emit.has_calls,
                                emit.epilogue_block,
                                inline_done_block,
                                emit.call_args_slot,
                                emit.direct_sigs,
                                emit.pending_dispatches,
                                child_policy,
                                emit.ic_table,
                                gt.child_scope_id,
                                gt.child_inline_frame_id,
                                emit.cursors,
                                emit.call_site_locations,
                                emit.deopt_sites,
                                emit.deopt_chain,
                                inliner,
                                inline_plan,
                                scope_analyses,
                                ea_plan,
                                virtual_objs,
                                child_elision,
                                false,
                                builder,
                                callee_cf,
                                callee_method,
                                callee_class_ptr,
                                callee_method_ptr,
                                &typed_args,
                                caller_live_roots.clone(),
                            ) {
                                Ok(true) => emitted_count += 1,
                                Ok(false) => {
                                    inline_err = Some(UnsupportedMethod(
                                        "speculatively inlined callee has no reachable return"
                                            .to_owned(),
                                    ));
                                }
                                Err(err) => inline_err = Some(err),
                            }
                        };
                    let _ = inliner.with_speculative_callees(
                        caller_class_ptr,
                        caller_scope_id,
                        bci,
                        kind_code,
                        cp_idx,
                        &mut run_spec,
                    );
                }

                if let Some(err) = inline_err {
                    return Err(err);
                }
                if emitted_count != targets.len() {
                    return Err(InternalError(
                        "planned speculative inline callee unavailable during codegen".to_owned(),
                    ));
                }
                if let Some(dispatch_block) = local_lazy_dispatch {
                    emit.pending_dispatches.push(PendingExceptionDispatch {
                        dispatch_block,
                        bci,
                    });
                }
            }
        }

        builder.seal_block(inline_done_block);
        builder.switch_to_block(inline_done_block);
        emit.barrier_elision.on_safepoint_or_call();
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

    // `athrow`-only error tails (`!reaches_return`) emit a compact ~35-byte direct slow call with
    // a null `CallIc` instead of ~750 bytes of `DIRECT`/`PIC`/`MEGA` inline-cache machinery, while
    // recoverable `catch` handlers keep full `CallIc` dispatch with cold block layout.
    if emit.in_throw_only_bytecode {
        let zero_ic = builder.ins().iconst(types::I64, 0);
        let call_state = emit.shadow.spill_and_link_for_call(
            builder,
            locals,
            &refs,
            &ref_args,
            bci,
            emit.helpers.throw_stack_overflow,
            emit.epilogue_block,
        )?;
        let slow_ret = emit_slow_invoke(emit, builder, bci, target, zero_ic, &raw_args, call_state);
        emit.barrier_elision.on_safepoint_or_call();
        if let Some(recv) = recv_val {
            emit.barrier_elision.record_non_null(recv);
        }
        if let Some(rt) = ret_type {
            let vk = field_type_to_value_kind(&rt);
            push_value_by_kind(builder, stack, vk, slow_ret)?;
        }
        return Ok(());
    }

    let ic_ptr = emit.next_call_ic(builder, CallIc::UNRESOLVED, bci)?;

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
        builder.seal_block(call_ic_fallback);
        builder.switch_to_block(call_ic_fallback);
    }

    // Spill live refs + call ref arguments ONCE before calling (covers both direct & slow paths!).
    if emit.shadow.leaf_meta.is_none() {
        emit.shadow.spill(builder, locals, &refs, &ref_args, bci)?;
    }

    emit_call_ic_dispatch(
        emit,
        builder,
        locals,
        &refs,
        &ref_args,
        bci,
        target,
        ic_ptr,
        recv_val,
        &raw_args,
        done_block,
        emit.in_cold_bytecode,
    )?;

    builder.seal_block(done_block);
    builder.switch_to_block(done_block);
    emit.barrier_elision.on_safepoint_or_call();
    if let Some(recv) = recv_val {
        emit.barrier_elision.record_non_null(recv);
    }
    let result_bits = builder.block_params(done_block)[0];
    if let Some(rt) = ret_type {
        let vk = field_type_to_value_kind(&rt);
        push_value_by_kind(builder, stack, vk, result_bits)?;
    }
    Ok(())
}

pub(super) fn emit_invokedynamic(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    cp_idx: u16,
) -> Result<()> {
    let (_, nat_idx) = emit.constant_pool.try_get_invoke_dynamic(cp_idx)?;
    let (_, desc_idx) = emit.constant_pool.try_get_name_and_type(*nat_idx)?;
    let desc = emit.constant_pool.try_get_utf8(*desc_idx)?;
    let (param_types, ret_type) = FieldType::parse_method_descriptor(desc)?;

    let mut raw_args = vec![builder.ins().iconst(types::I64, 0); param_types.len()];
    let mut ref_args = Vec::new();
    for (pos, ft) in param_types.iter().enumerate().rev() {
        let vk = field_type_to_value_kind(ft);
        let val = pop_value_by_kind(builder, stack, vk)?;
        let encoded = encode_stack_value_to_u64(builder, vk, val);
        if let Some(slot) = raw_args.get_mut(pos) {
            *slot = encoded;
        }
        if vk == FastValueKind::Object {
            ref_args.push(val);
        }
    }

    let refs = stack_live_refs(stack);
    let ic_ptr = emit.next_indy_ic(builder)?;
    let done_block = builder.create_block();
    builder.append_block_param(done_block, types::I64);

    // Spill live refs and indy reference arguments once for both fast and slow paths.
    emit.shadow.spill(builder, locals, &refs, &ref_args, bci)?;

    let state = builder
        .ins()
        .atomic_load(types::I32, MemFlagsData::trusted(), ic_ptr);
    let epoch_addr = builder
        .ins()
        .iadd_imm_s(ic_ptr, i64::from(IndyIc::EPOCH_OFFSET));
    let epoch0 = builder
        .ins()
        .atomic_load(types::I32, MemFlagsData::trusted(), epoch_addr);

    let slow_block = builder.create_block();
    builder.set_cold_block(slow_block);

    let can_constant_value = param_types.is_empty() && ret_type.is_some();
    let can_receiver_fast = matches!(
        param_types.first(),
        Some(FieldType::Object(_) | FieldType::Array(_))
    );
    let can_construct_fast = matches!(ret_type, Some(FieldType::Object(_)));

    if can_constant_value {
        let const_block = builder.create_block();
        let next_check = builder.create_block();
        let is_const =
            builder
                .ins()
                .icmp_imm_s(IntCC::Equal, state, i64::from(IndyIc::CONSTANT_VALUE));
        builder
            .ins()
            .brif(is_const, const_block, &[], next_check, &[]);

        builder.switch_to_block(const_block);
        let payload_addr = builder
            .ins()
            .iadd_imm_s(ic_ptr, i64::from(IndyIc::PAYLOAD_OFFSET));
        let payload = builder
            .ins()
            .atomic_load(types::I64, MemFlagsData::trusted(), payload_addr);
        let epoch1 = builder
            .ins()
            .atomic_load(types::I32, MemFlagsData::trusted(), epoch_addr);
        let changed = builder.ins().bxor(epoch0, epoch1);
        let odd = builder.ins().band_imm_s(epoch0, 1);
        let epoch_invalid = builder.ins().bor(changed, odd);
        builder.ins().brif(
            epoch_invalid,
            slow_block,
            &[],
            done_block,
            &[BlockArg::Value(payload)],
        );

        builder.switch_to_block(next_check);
    }

    if can_construct_fast {
        let construct_check_block = builder.create_block();
        let after_construct_check = builder.create_block();
        let is_construct =
            builder
                .ins()
                .icmp_imm_s(IntCC::Equal, state, i64::from(IndyIc::CONSTRUCT_FAST));
        builder.ins().brif(
            is_construct,
            construct_check_block,
            &[],
            after_construct_check,
            &[],
        );

        builder.switch_to_block(construct_check_block);
        let ctor_fn_addr = builder
            .ins()
            .iadd_imm_s(ic_ptr, i64::from(IndyIc::FN_PTR_OFFSET));
        let ctor_fn_ptr =
            builder
                .ins()
                .atomic_load(types::I64, MemFlagsData::trusted(), ctor_fn_addr);
        let payload_addr = builder
            .ins()
            .iadd_imm_s(ic_ptr, i64::from(IndyIc::PAYLOAD_OFFSET));
        let payload = builder
            .ins()
            .atomic_load(types::I64, MemFlagsData::trusted(), payload_addr);
        let c_epoch1 = builder
            .ins()
            .atomic_load(types::I32, MemFlagsData::trusted(), epoch_addr);
        let c_changed = builder.ins().bxor(epoch0, c_epoch1);
        let c_odd = builder.ins().band_imm_s(epoch0, 1);
        let c_stale = builder.ins().bor(c_changed, c_odd);
        let construct_alloc_block = builder.create_block();
        builder
            .ins()
            .brif(c_stale, slow_block, &[], construct_alloc_block, &[]);

        builder.switch_to_block(construct_alloc_block);
        let type_id = builder.ins().ireduce(types::I32, payload);
        let size64 = builder.ins().ushr_imm_s(payload, 32);
        let aux_zero = builder.ins().iconst(types::I32, 0);
        let construct_init_block = builder.create_block();
        builder.append_block_param(construct_init_block, types::I64);
        emit.emit_inline_tlab_alloc(
            builder,
            size64,
            None,
            type_id,
            aux_zero,
            slow_block,
            construct_init_block,
        );

        builder.switch_to_block(construct_init_block);
        let new_obj = builder.block_params(construct_init_block)[0];
        let mut ctor_args = Vec::with_capacity(raw_args.len() + 1);
        ctor_args.push(new_obj);
        ctor_args.extend_from_slice(&raw_args);
        let mut ctor_ref_args = Vec::with_capacity(ref_args.len() + 1);
        ctor_ref_args.push(new_obj);
        ctor_ref_args.extend_from_slice(&ref_args);
        emit.shadow
            .spill(builder, locals, &refs, &ctor_ref_args, bci)?;
        let _ = emit_direct_call_indirect(emit, builder, ctor_fn_ptr, &ctor_args)?;
        emit.emit_pending_exception_check(builder, bci);
        builder.ins().jump(done_block, &[BlockArg::Value(new_obj)]);

        builder.switch_to_block(after_construct_check);
    }

    let direct_static_block = builder.create_block();
    let after_static_check = if can_receiver_fast {
        builder.create_block()
    } else {
        slow_block
    };
    let is_direct_static =
        builder
            .ins()
            .icmp_imm_s(IntCC::Equal, state, i64::from(IndyIc::DIRECT_STATIC_FAST));
    builder.ins().brif(
        is_direct_static,
        direct_static_block,
        &[],
        after_static_check,
        &[],
    );

    builder.switch_to_block(direct_static_block);
    let fn_addr = builder
        .ins()
        .iadd_imm_s(ic_ptr, i64::from(IndyIc::FN_PTR_OFFSET));
    let fn_ptr = builder
        .ins()
        .atomic_load(types::I64, MemFlagsData::trusted(), fn_addr);
    let epoch1 = builder
        .ins()
        .atomic_load(types::I32, MemFlagsData::trusted(), epoch_addr);
    let changed = builder.ins().bxor(epoch0, epoch1);
    let odd = builder.ins().band_imm_s(epoch0, 1);
    let epoch_invalid = builder.ins().bor(changed, odd);
    let static_call_block = builder.create_block();
    builder
        .ins()
        .brif(epoch_invalid, slow_block, &[], static_call_block, &[]);

    builder.switch_to_block(static_call_block);
    let ret = emit_direct_call_indirect(emit, builder, fn_ptr, &raw_args)?;
    emit.emit_pending_exception_check(builder, bci);
    builder.ins().jump(done_block, &[BlockArg::Value(ret)]);

    if can_receiver_fast {
        builder.switch_to_block(after_static_check);
        let direct_recv_block = builder.create_block();
        let is_direct_recv =
            builder
                .ins()
                .icmp_imm_s(IntCC::Equal, state, i64::from(IndyIc::DIRECT_RECEIVER_FAST));
        builder
            .ins()
            .brif(is_direct_recv, direct_recv_block, &[], slow_block, &[]);

        builder.switch_to_block(direct_recv_block);
        let recv_fn_addr = builder
            .ins()
            .iadd_imm_s(ic_ptr, i64::from(IndyIc::FN_PTR_OFFSET));
        let recv_fn_ptr =
            builder
                .ins()
                .atomic_load(types::I64, MemFlagsData::trusted(), recv_fn_addr);
        let recv_epoch1 =
            builder
                .ins()
                .atomic_load(types::I32, MemFlagsData::trusted(), epoch_addr);
        let recv_changed = builder.ins().bxor(epoch0, recv_epoch1);
        let recv_odd = builder.ins().band_imm_s(epoch0, 1);
        let recv_stale = builder.ins().bor(recv_changed, recv_odd);
        let recv_call_block = builder.create_block();
        builder
            .ins()
            .brif(recv_stale, slow_block, &[], recv_call_block, &[]);

        builder.switch_to_block(recv_call_block);
        let recv = raw_args[0];
        emit.emit_null_check(builder, locals, &refs, recv, bci)?;
        let ret = emit_direct_call_indirect(emit, builder, recv_fn_ptr, &raw_args)?;
        emit.emit_pending_exception_check(builder, bci);
        builder.ins().jump(done_block, &[BlockArg::Value(ret)]);
    }

    builder.switch_to_block(slow_block);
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
    let cp_v = builder.ins().iconst(types::I32, i64::from(cp_idx));
    let nargs_v = builder.ins().iconst(types::I32, raw_args.len() as i64);
    let call = builder.ins().call(
        emit.helpers.invokedynamic_slow,
        &[
            emit.ctx_ptr,
            bci_v,
            emit.class_ptr,
            emit.method_ptr,
            cp_v,
            ic_ptr,
            emit.ic_table_ptr,
            args_ptr,
            nargs_v,
        ],
    );
    let slow_ret = builder.inst_results(call)[0];
    emit.emit_pending_exception_check(builder, bci);
    builder.ins().jump(done_block, &[BlockArg::Value(slow_ret)]);

    builder.switch_to_block(done_block);
    emit.barrier_elision.on_safepoint_or_call();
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
    safepoint_flag_ptr: Option<Value>,
    satb_active_ptr: Option<Value>,
    card_table_bias: Option<Value>,
    arena_base: Option<Value>,
    arena_len: Option<Value>,
    has_calls: bool,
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
    call_site_locations: &'a mut Vec<(usize, u32)>,
    deopt_sites: &'a mut Vec<DeoptSite>,
    deopt_chain: &'a [ActiveDeoptParent],
    inliner: &'a dyn InlineProvider,
    inline_plan: &'a AHashMap<(usize, usize), InlinePlanEntry>,
    scope_analyses: &'a AHashMap<usize, BytecodeAnalysis>,
    ea_plan: &'a ea::EaPlan,
    virtual_objs: &'a AHashMap<ea::AllocKey, VirtualObject>,
    barrier_elision: BarrierElisionState,
    elide_sync_lock: bool,
    builder: &mut FunctionBuilder<'_>,
    callee_cf: &'a ClassFile<'a>,
    callee_method: &Method,
    callee_class_ptr: usize,
    callee_method_ptr: usize,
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
    builder.seal_block(callee_entry);
    builder.switch_to_block(callee_entry);

    let callee_written = written_local_slots(instructions);
    let mut callee_locals = LocalVariables::new();
    let mut local_idx = 0usize;
    for &(kind, val) in typed_args {
        if callee_written.contains(&local_idx) {
            let var = callee_locals.declare(builder, local_idx, kind);
            builder.def_var(var, val);
        } else {
            callee_locals.declare_immutable(local_idx, kind, val);
        }
        local_idx += if kind.is_category_two() { 2 } else { 1 };
    }
    for ins in instructions {
        if let Some((index, ft)) = ins.local_type()? {
            callee_locals.ensure_declared(builder, index, field_type_to_stack_type(&ft));
        }
    }

    let callee_ref_indices = callee_locals.reference_indices();
    let callee_liveness =
        ReferenceLiveness::new(instructions, exception_table, callee_ref_indices)?;
    let is_sync_instance = !elide_sync_lock
        && callee_method
            .access_flags
            .contains(MethodAccessFlags::SYNCHRONIZED)
        && !callee_method
            .access_flags
            .contains(MethodAccessFlags::STATIC);
    let mut caller_live_roots = caller_live_roots;
    let sync_monitor_obj = if is_sync_instance {
        let this_obj = typed_args
            .first()
            .map(|&(_, v)| v)
            .ok_or_else(|| InternalError("missing synchronized inline receiver".to_owned()))?;
        if !caller_live_roots.contains(&this_obj) {
            caller_live_roots.push(this_obj);
        }
        Some(this_obj)
    } else {
        None
    };
    let callee_shadow = ShadowState {
        liveness: callee_liveness,
        frame_slot: Rc::clone(&parent_shadow.frame_slot),
        roots_slot: Rc::clone(&parent_shadow.roots_slot),
        capacity: parent_shadow.capacity,
        inherited_roots: caller_live_roots,
        virtual_ref_vars: parent_shadow.virtual_ref_vars.clone(),
        inline_frame_id: child_inline_frame_id,
        leaf_meta: parent_shadow.leaf_meta,
    };

    let ptr_type = builder.func.dfg.value_type(ctx_ptr);
    let callee_class_ptr_val = builder.ins().iconst(ptr_type, callee_class_ptr as i64);
    let callee_method_ptr_val = builder.ins().iconst(ptr_type, callee_method_ptr as i64);
    let callee_method_name = callee_pool
        .try_get_utf8(callee_method.name_index)?
        .to_str_lossy();
    let callee_descriptor = callee_pool.try_get_utf8(callee_method.descriptor_index)?;
    let (_, callee_ret_type) = FieldType::parse_method_descriptor(callee_descriptor)?;
    let callee_returns_object = matches!(
        callee_ret_type,
        Some(FieldType::Object(_) | FieldType::Array(_))
    );
    let callee_return_base_type = match callee_ret_type {
        Some(FieldType::Base(bt)) => Some(bt),
        _ => None,
    };
    let callee_method_kind_flags: i32 = match callee_method_name.as_ref() {
        "<init>" => 1 << 30,
        "<clinit>" => 1 << 29,
        _ => 0,
    };
    let callee_emit_final_freeze =
        callee_method_name.as_ref() == "<init>" && class_has_final_instance_fields(callee_cf);

    let mut outer_throw_policy = throw_policy;
    let jump_outer_throw = |b: &mut FunctionBuilder<'_>, policy: &mut ThrowPolicy<'_>| match policy
    {
        ThrowPolicy::LazyDispatch(slot)
        | ThrowPolicy::Local {
            fallback: Some(slot),
        } => {
            let target = *slot.get_or_insert_with(|| b.create_block());
            b.ins().jump(target, &[]);
        }
        ThrowPolicy::Local { fallback: None } | ThrowPolicy::DirectEpilogue => {
            let zero = b.ins().iconst(types::I64, 0);
            b.ins().jump(epilogue_block, &[BlockArg::Value(zero)]);
        }
    };

    let Some(&block_zero) = callee_blocks.get(&0) else {
        return Err(InvalidBlockAddress(0));
    };
    let (body_return_block, mut sync_throw_block) = if let Some(sync_obj) = sync_monitor_obj {
        emit_inline_thin_monitorenter(
            builder,
            ctx_ptr,
            heap,
            sync_obj,
            0,
            helpers.monitorenter,
            |b| {
                callee_shadow.spill_inherited_and_extra(b, &[], 0);
                Ok(())
            },
            |b, done| {
                let pending = b.ins().load(
                    types::I64,
                    MemFlagsData::trusted(),
                    ctx_ptr,
                    FastJitContext::PENDING_EXCEPTION_OFFSET,
                );
                let exc_blk = b.create_block();
                b.set_cold_block(exc_blk);
                b.ins().brif(pending, exc_blk, &[], done, &[]);
                b.switch_to_block(exc_blk);
                jump_outer_throw(b, &mut outer_throw_policy);
            },
        )?;
        let ret_blk = builder.create_block();
        builder.append_block_param(ret_blk, types::I64);
        (ret_blk, None::<Block>)
    } else {
        (inline_done_block, None::<Block>)
    };
    builder.ins().jump(block_zero, &[]);
    if !has_branch_to_zero(instructions, exception_table) {
        builder.seal_block(block_zero);
    }
    builder.switch_to_block(block_zero);

    let mut callee_stack = OperandStack::with_capacity(max_stack);
    callee_stack.mark_references(callee_ref_params);

    let has_callee_handlers = !exception_table.is_empty();
    let mut callee_pending_dispatches: Vec<PendingExceptionDispatch> = Vec::new();
    let mut callee_unmatched: Option<Block> = None;

    let child_return_emitted = {
        let (child_pending, child_throw_policy) = if has_callee_handlers {
            (
                &mut callee_pending_dispatches,
                ThrowPolicy::Local {
                    fallback: Some(&mut callee_unmatched),
                },
            )
        } else if sync_monitor_obj.is_some() {
            (
                pending_dispatches,
                ThrowPolicy::LazyDispatch(&mut sync_throw_block),
            )
        } else {
            let p = match &mut outer_throw_policy {
                ThrowPolicy::Local {
                    fallback: Some(slot),
                } => ThrowPolicy::Local {
                    fallback: Some(slot),
                },
                ThrowPolicy::Local { fallback: None } => ThrowPolicy::Local { fallback: None },
                ThrowPolicy::DirectEpilogue => ThrowPolicy::DirectEpilogue,
                ThrowPolicy::LazyDispatch(slot) => ThrowPolicy::LazyDispatch(slot),
            };
            (pending_dispatches, p)
        };
        let mut child_emit = EmitCtx {
            isa,
            heap,
            constant_pool: callee_pool,
            exception_table,
            helpers,
            shadow: &callee_shadow,
            ctx_ptr,
            class_ptr: callee_class_ptr_val,
            method_ptr: callee_method_ptr_val,
            declaring_class_ptr: callee_class_ptr,
            declaring_method_ptr: callee_method_ptr,
            ic_table_ptr,
            safepoint_flag_ptr,
            satb_active_ptr,
            card_table_bias,
            arena_base,
            arena_len,
            has_calls,
            has_monitors: sync_monitor_obj.is_some(),
            max_locals: 0,
            param_slots: Vec::new(),
            deopt_local_types: AHashMap::default(),
            tail_call: None,
            block_terminated_override: false,
            rce_elided_bcis: AHashSet::default(),
            epilogue_block,
            return_block: body_return_block,
            return_emitted: false,
            call_args_slot,
            direct_sigs,
            pending_dispatches: child_pending,
            throw_policy: child_throw_policy,
            ic_table,
            method_kind_flags: callee_method_kind_flags,
            emit_final_freeze: callee_emit_final_freeze,
            return_base_type: callee_return_base_type,
            scope_id: child_scope_id,
            cursors,
            call_site_locations,
            deopt_sites,
            deopt_chain,
            inliner,
            inline_plan,
            scope_analyses,
            ea_plan,
            virtual_objs,
            barrier_elision,
            in_cold_bytecode: false,
            in_throw_only_bytecode: false,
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
        child_emit.return_emitted
    };

    if has_callee_handlers {
        emit_exception_dispatches(
            builder,
            ctx_ptr,
            callee_class_ptr_val,
            helpers,
            &callee_shadow,
            &callee_locals,
            exception_table,
            &callee_blocks,
            callee_pending_dispatches,
            |b| {
                let target = *callee_unmatched.get_or_insert_with(|| b.create_block());
                b.ins().jump(target, &[]);
            },
        )?;
        if let Some(unmatched_blk) = callee_unmatched {
            builder.switch_to_block(unmatched_blk);
            builder.set_cold_block(unmatched_blk);
            if sync_monitor_obj.is_some() {
                let target = *sync_throw_block.get_or_insert_with(|| builder.create_block());
                builder.ins().jump(target, &[]);
            } else {
                jump_outer_throw(builder, &mut outer_throw_policy);
            }
        }
    }

    if let Some(sync_obj) = sync_monitor_obj {
        if child_return_emitted {
            builder.switch_to_block(body_return_block);
            let ret_bits = builder.block_params(body_return_block)[0];
            emit_inline_thin_monitorexit(
                builder,
                ctx_ptr,
                heap,
                sync_obj,
                0,
                helpers.monitorexit,
                |b| {
                    if callee_returns_object {
                        callee_shadow.spill_inherited_and_extra(b, &[ret_bits], 0);
                    } else {
                        callee_shadow.spill_inherited_and_extra(b, &[], 0);
                    }
                    Ok(())
                },
                |b, done| {
                    let pending = b.ins().load(
                        types::I64,
                        MemFlagsData::trusted(),
                        ctx_ptr,
                        FastJitContext::PENDING_EXCEPTION_OFFSET,
                    );
                    let exc_blk = b.create_block();
                    b.set_cold_block(exc_blk);
                    b.ins().brif(pending, exc_blk, &[], done, &[]);
                    b.switch_to_block(exc_blk);
                    jump_outer_throw(b, &mut outer_throw_policy);
                },
            )?;
            builder
                .ins()
                .jump(inline_done_block, &[BlockArg::Value(ret_bits)]);
        }
        if let Some(stb) = sync_throw_block {
            builder.switch_to_block(stb);
            builder.set_cold_block(stb);
            emit_inline_thin_monitorexit(
                builder,
                ctx_ptr,
                heap,
                sync_obj,
                0,
                helpers.monitorexit,
                |b| {
                    callee_shadow.spill_inherited_and_extra(b, &[], 0);
                    Ok(())
                },
                |b, done| {
                    b.ins().jump(done, &[]);
                },
            )?;
            jump_outer_throw(builder, &mut outer_throw_policy);
        }
    }

    Ok(child_return_emitted)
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
