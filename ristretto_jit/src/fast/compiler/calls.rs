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
    i32_to_ptr_unsigned, i64_to_ptr, ptr_to_i64,
};
use crate::Error::{InternalError, InvalidBlockAddress, UnsupportedMethod};
use crate::Result;
use crate::control_flow_graph::{self, StackType};
use crate::fast::abi::{
    AbiLayout, CallIc, CallIcMega, CallIcMegaEntry, CallIcPic, DeoptFrameDesc, DeoptReason,
    DeoptSite, FastIcTable, FastJitContext, FastValueKind, FlatHeapAbi, IndyIc, MAX_REG_ARGS,
    PIC_ENTRIES,
};
use crate::fast::wasm_backend::CompileTarget;
use crate::instruction::{CallTarget, call_signature};
use crate::local_type::LocalType;
use crate::local_variables::LocalVariables;
use crate::operand_stack::OperandStack;
use crate::reference_liveness::ReferenceLiveness;
use ahash::{AHashMap, AHashSet};
use cranelift::codegen::ir::{BlockArg, BlockCall, JumpTableData, MemFlagsData, SigRef, StackSlot};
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
    known_actual_tid: Option<Value>,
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
            let (cp_idx, _, kind_code) = call_target_info(target);
            let is_direct_only =
                emit.inliner
                    .is_direct_virtual_call(emit.declaring_class_ptr, kind_code, cp_idx);
            if is_direct_only {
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
                if known_actual_tid.is_none() {
                    emit.emit_null_check(builder, locals, refs, recv, bci)?;
                }
                let fn_addr = builder
                    .ins()
                    .iadd_imm_s(ic_ptr, i64::from(emit.abi.call_ic_fn_ptr));
                let fn_ptr =
                    builder
                        .ins()
                        .atomic_load(emit.ptr_type, MemFlagsData::trusted(), fn_addr);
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
            } else {
                // Inside cold catch-handler bytecode on `wasm32`, omit the megamorphic hash table and
                // profiling machinery and limit PIC probing to 2 entries so cold recovery paths stay
                // compact (~300B vs ~1.7KB) while still accelerating direct/bimorphic catch calls.
                let compact_cold = emit.abi.is_wasm32 && emit.in_cold_bytecode;
                let prefer_mega_first = !compact_cold
                    && emit.inliner.is_call_site_megamorphic(
                        emit.declaring_class_ptr,
                        emit.scope_id,
                        bci,
                    );
                let direct_block = mk_block(builder);
                let poly_block = mk_block(builder);
                let mega_valid = (!compact_cold).then(|| {
                    let blk = mk_block(builder);
                    builder.append_block_param(blk, emit.ptr_type);
                    blk
                });
                let fast_call_block = mk_block(builder);
                builder.append_block_param(fast_call_block, emit.ptr_type);

                let check_state_block =
                    mega_valid.filter(|_| prefer_mega_first).map(|mega_valid| {
                        // Known-megamorphic site: check `ic.mega_ptr != 0` on the very first branch
                        // (1 atomic load + 1 branch, skipping `state` load and DIRECT/POLY checks!).
                        let fallback_state = builder.create_block();
                        builder.set_cold_block(fallback_state);
                        let mega_ptr_addr = builder
                            .ins()
                            .iadd_imm_s(ic_ptr, i64::from(emit.abi.call_ic_mega_ptr));
                        let mega_ptr = builder.ins().atomic_load(
                            emit.ptr_type,
                            MemFlagsData::trusted(),
                            mega_ptr_addr,
                        );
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
                    .iadd_imm_s(ic_ptr, i64::from(emit.abi.call_ic_fn_ptr));
                let fn_ptr =
                    builder
                        .ins()
                        .atomic_load(emit.ptr_type, MemFlagsData::trusted(), fn_addr);
                builder
                    .ins()
                    .jump(fast_call_block, &[BlockArg::Value(fn_ptr)]);

                // Fast path 2: 1..4-entry polymorphic inline cache (PIC).
                builder.switch_to_block(check_poly);
                let is_poly = builder.ins().icmp_imm_s(
                    IntCC::Equal,
                    state,
                    i64::from(CallIc::POLYMORPHIC_FAST),
                );
                if let Some(mega_valid) = mega_valid.filter(|_| check_state_block.is_none()) {
                    let check_mega = mk_block(builder);
                    let mega_block = mk_block(builder);
                    builder
                        .ins()
                        .brif(is_poly, poly_block, &[], check_mega, &[]);
                    builder.seal_block(check_mega);

                    // Fast path 3: open-addressed megamorphic dispatch table.
                    builder.switch_to_block(check_mega);
                    let is_mega = builder.ins().icmp_imm_s(
                        IntCC::Equal,
                        state,
                        i64::from(CallIc::MEGAMORPHIC),
                    );
                    builder
                        .ins()
                        .brif(is_mega, mega_block, &[], slow_block, &[]);
                    builder.seal_block(mega_block);

                    builder.switch_to_block(mega_block);
                    let mega_ptr_addr = builder
                        .ins()
                        .iadd_imm_s(ic_ptr, i64::from(emit.abi.call_ic_mega_ptr));
                    let mega_ptr = builder.ins().atomic_load(
                        emit.ptr_type,
                        MemFlagsData::trusted(),
                        mega_ptr_addr,
                    );
                    builder.ins().brif(
                        mega_ptr,
                        mega_valid,
                        &[BlockArg::Value(mega_ptr)],
                        slow_block,
                        &[],
                    );
                } else {
                    builder
                        .ins()
                        .brif(is_poly, poly_block, &[], slow_block, &[]);
                }
                builder.seal_block(poly_block);
                if let Some(mega_valid) = mega_valid {
                    builder.seal_block(mega_valid);
                }

                // Single-load immutable PIC dispatch (zero seqlock, zero per-slot atomics).
                builder.switch_to_block(poly_block);
                emit.emit_null_check(builder, locals, refs, recv, bci)?;
                let pic_ptr_addr = builder
                    .ins()
                    .iadd_imm_s(ic_ptr, i64::from(emit.abi.call_ic_pic_ptr));
                let pic_ptr =
                    builder
                        .ins()
                        .atomic_load(emit.ptr_type, MemFlagsData::trusted(), pic_ptr_addr);
                let pic_valid = mk_block(builder);
                builder.ins().brif(pic_ptr, pic_valid, &[], slow_block, &[]);
                builder.seal_block(pic_valid);

                builder.switch_to_block(pic_valid);
                let actual_tid = known_actual_tid.unwrap_or_else(|| {
                    builder.ins().load(
                        types::I32,
                        MemFlagsData::trusted().with_readonly(true),
                        recv,
                        emit.heap.type_id_offset as i32,
                    )
                });
                let probe_entry = mk_block(builder);
                builder
                    .ins()
                    .brif(actual_tid, probe_entry, &[], slow_block, &[]);
                builder.seal_block(probe_entry);

                let mut cur_probe = probe_entry;
                let pic_limit = if compact_cold {
                    2.min(PIC_ENTRIES)
                } else {
                    PIC_ENTRIES
                };
                for slot in 0..pic_limit {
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
                        emit.ptr_type,
                        MemFlagsData::trusted().with_readonly(true),
                        pic_ptr,
                        emit.abi.call_ic_pic_fn_offset(slot),
                    );
                    builder
                        .ins()
                        .jump(fast_call_block, &[BlockArg::Value(fn_ptr)]);

                    builder.switch_to_block(miss_block);
                    if slot + 1 < pic_limit {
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

                if let Some(mega_valid) = mega_valid {
                    // Lock-free inline contiguous open-addressed megamorphic dispatch (2-cycle hash +
                    // inline linear probe loop over `[mega_ptr + 16]` -> `call_indirect`, zero secondary
                    // pointer chase, zero false misses).
                    builder.switch_to_block(mega_valid);
                    let mega_ptr = builder.block_params(mega_valid)[0];
                    if known_actual_tid.is_none() {
                        emit.emit_null_check(builder, locals, refs, recv, bci)?;
                    }
                    let mega_tid = known_actual_tid.unwrap_or_else(|| {
                        builder.ins().load(
                            types::I32,
                            MemFlagsData::trusted().with_readonly(true),
                            recv,
                            emit.heap.type_id_offset as i32,
                        )
                    });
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

                    let mega_hit = mk_block(builder);
                    builder.append_block_param(mega_hit, emit.ptr_type);
                    let mega_probe_loop = builder.create_block();
                    builder.set_cold_block(mega_probe_loop);
                    builder.append_block_param(mega_probe_loop, types::I32);

                    // Unrolled Probe #0: at <=25% load factor ~92% of megamorphic calls hit on the
                    // first slot, avoiding a loop header and block-param phi on the common path.
                    let idx0_ptr = i32_to_ptr_unsigned(builder, emit.ptr_type, idx0);
                    let off0 = builder.ins().ishl_imm_s(idx0_ptr, 4);
                    let slot0 = builder.ins().iadd(entries_ptr, off0);
                    let slot0_tid = builder.ins().load(
                        types::I32,
                        MemFlagsData::trusted().with_readonly(true),
                        slot0,
                        CallIcMegaEntry::TID_OFFSET,
                    );
                    let tid0_hit = builder.ins().icmp(IntCC::Equal, mega_tid, slot0_tid);
                    let mega_miss0 = builder.create_block();
                    builder.set_cold_block(mega_miss0);
                    builder.ins().brif(
                        tid0_hit,
                        mega_hit,
                        &[BlockArg::Value(slot0)],
                        mega_miss0,
                        &[],
                    );
                    builder.seal_block(mega_miss0);

                    builder.switch_to_block(mega_miss0);
                    let mega_next0 = builder.create_block();
                    builder.set_cold_block(mega_next0);
                    builder
                        .ins()
                        .brif(slot0_tid, mega_next0, &[], slow_block, &[]);
                    builder.seal_block(mega_next0);

                    builder.switch_to_block(mega_next0);
                    let idx1_raw = builder.ins().iadd_imm_s(idx0, 1);
                    let idx1 = builder.ins().band(idx1_raw, mask32);
                    builder
                        .ins()
                        .jump(mega_probe_loop, &[BlockArg::Value(idx1)]);

                    // Collision linear-probe loop (cold): probes slots 1.. until match or empty sentinel.
                    let mega_miss = builder.create_block();
                    builder.set_cold_block(mega_miss);
                    let mega_next = builder.create_block();
                    builder.set_cold_block(mega_next);

                    builder.switch_to_block(mega_probe_loop);
                    let cur_idx = builder.block_params(mega_probe_loop)[0];
                    let cur_idx_ptr = i32_to_ptr_unsigned(builder, emit.ptr_type, cur_idx);
                    let cur_off = builder.ins().ishl_imm_s(cur_idx_ptr, 4);
                    let cur_slot = builder.ins().iadd(entries_ptr, cur_off);
                    let probed_tid = builder.ins().load(
                        types::I32,
                        MemFlagsData::trusted().with_readonly(true),
                        cur_slot,
                        CallIcMegaEntry::TID_OFFSET,
                    );
                    let probed_hit = builder.ins().icmp(IntCC::Equal, mega_tid, probed_tid);
                    builder.ins().brif(
                        probed_hit,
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
                        .brif(probed_tid, mega_next, &[], slow_block, &[]);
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
                    // Profile per-receiver megamorphic frequency until final specialization disables it:
                    // Tier-1/Tier-2 promote at `MEGA_PROFILE_PROMOTE_THRESHOLD`; Tier-3a keeps lightweight
                    // profiling only on its `miss_block` at `MEGA_PROFILE_RESPECIALIZE_THRESHOLD` to
                    // detect workload phase shifts; final Tier-3b omits this counter completely.
                    if let Some(promote_threshold) = emit.inliner.mega_profile_threshold() {
                        let prev_hits = builder.ins().load(
                            types::I32,
                            MemFlagsData::trusted(),
                            hit_slot,
                            CallIcMegaEntry::HIT_COUNT_OFFSET,
                        );
                        let next_hits = builder.ins().iadd_imm_s(prev_hits, 1);
                        builder.ins().store(
                            MemFlagsData::trusted(),
                            next_hits,
                            hit_slot,
                            CallIcMegaEntry::HIT_COUNT_OFFSET,
                        );
                        let reached = builder.ins().icmp_imm_s(
                            IntCC::Equal,
                            next_hits,
                            i64::from(promote_threshold),
                        );
                        let signal_blk = builder.create_block();
                        builder.set_cold_block(signal_blk);
                        let after_signal = mk_block(builder);
                        builder
                            .ins()
                            .brif(reached, signal_blk, &[], after_signal, &[]);
                        builder.seal_block(signal_blk);

                        builder.switch_to_block(signal_blk);
                        let flag_ptr = builder.ins().iconst(
                            emit.ptr_type,
                            emit.ic_table.mega_profile_ready_ptr() as usize as i64,
                        );
                        let one = builder.ins().iconst(types::I32, 1);
                        builder
                            .ins()
                            .store(MemFlagsData::trusted(), one, flag_ptr, 0);
                        if emit.abi.is_wasm32 {
                            // Force the next cooperative loop entry/backedge to enter
                            // `jit_fast_safepoint_poll` promptly instead of waiting for a 1024+ trip loop.
                            let zero = builder.ins().iconst(types::I32, 0);
                            builder.ins().store(
                                MemFlagsData::trusted(),
                                zero,
                                emit.ctx_ptr,
                                emit.abi.ctx_coop_budget,
                            );
                        }
                        builder.ins().jump(after_signal, &[]);
                        builder.seal_block(after_signal);

                        builder.switch_to_block(after_signal);
                    }
                    let hit_fn = builder.ins().load(
                        emit.ptr_type,
                        MemFlagsData::trusted().with_readonly(true),
                        hit_slot,
                        CallIcMegaEntry::FN_PTR_OFFSET,
                    );
                    builder
                        .ins()
                        .jump(fast_call_block, &[BlockArg::Value(hit_fn)]);
                }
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
                .iadd_imm_s(ic_ptr, i64::from(emit.abi.call_ic_fn_ptr));
            let fn_ptr = builder
                .ins()
                .atomic_load(emit.ptr_type, MemFlagsData::trusted(), fn_addr);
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
                .iadd_imm_s(ic_ptr, i64::from(emit.abi.call_ic_fn_ptr));
            let fn_ptr = builder
                .ins()
                .atomic_load(emit.ptr_type, MemFlagsData::trusted(), fn_addr);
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
                .stack_store(ptr_type, arg, slot, (i * 8) as i32);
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
            let cold_poll = builder.create_block();
            builder.set_cold_block(cold_poll);
            if emit.abi.is_wasm32 {
                let budget = builder.ins().load(
                    types::I32,
                    MemFlagsData::trusted(),
                    emit.ctx_ptr,
                    emit.abi.ctx_coop_budget,
                );
                let next_budget = builder.ins().iadd_imm_s(budget, -1);
                builder.ins().store(
                    MemFlagsData::trusted(),
                    next_budget,
                    emit.ctx_ptr,
                    emit.abi.ctx_coop_budget,
                );
                let expired = builder.ins().icmp_imm_s(IntCC::Equal, next_budget, 0);
                builder.ins().brif(expired, cold_poll, &[], loop_block, &[]);
            } else {
                let sp_flag_ptr = emit.safepoint_flag_ptr.unwrap_or_else(|| {
                    builder.ins().load(
                        emit.ptr_type,
                        MemFlagsData::trusted().with_readonly(true),
                        emit.ctx_ptr,
                        emit.abi.ctx_safepoint_flag,
                    )
                });
                let flag =
                    builder
                        .ins()
                        .atomic_load(types::I8, MemFlagsData::trusted(), sp_flag_ptr);
                builder.ins().brif(flag, cold_poll, &[], loop_block, &[]);
            }

            builder.switch_to_block(cold_poll);
            emit.shadow.spill_inherited_and_extra(builder, &ref_args, 0);
            builder
                .ins()
                .call(emit.helpers.safepoint_poll, &[emit.ctx_ptr]);
            if emit.abi.is_wasm32 {
                let pend = builder.ins().load(
                    types::I64,
                    MemFlagsData::trusted(),
                    emit.ctx_ptr,
                    emit.abi.ctx_pending_exception,
                );
                let unwind_blk = builder.create_block();
                builder.set_cold_block(unwind_blk);
                builder.ins().brif(pend, unwind_blk, &[], loop_block, &[]);
                builder.seal_block(unwind_blk);
                builder.switch_to_block(unwind_blk);
                emit.emit_coop_backedge_capture(builder, locals, &[], 0);
            } else {
                builder.ins().jump(loop_block, &[]);
            }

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

        let mut preserve_cha_epoch = false;
        match plan_entry {
            InlinePlanEntry::Unconditional {
                child_scope_id,
                child_inline_frame_id,
                kind,
            } => {
                let already_cha_verified = (emit.abi.is_wasm32
                    && emit.barrier_elision.is_cha_epoch_verified())
                    || recv_val.is_some_and(|r| emit.barrier_elision.is_cha_verified(r));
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

                    if (emit.scope_id == 0 || emit.abi.is_wasm32)
                        && !emit.has_monitors
                        && emit.ea_plan.scalar_allocs.is_empty()
                        && let Some(slot_kinds) = emit.deopt_local_types.get(&bci).cloned()
                    {
                        // One-way CHA deopt guard: reads the per-function `cha_valid` flag once
                        // per call-free epoch on single-threaded `wasm32` (or once per unique
                        // receiver SSA value on native) and exits directly via `DEOPT_TRAP` if
                        // invalidated — zero cold-call merges or 400-line CallIc fallback bloat!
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
                        let ic = emit.next_call_ic(builder, CallIc::INLINED, bci, false)?;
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
                        let call_state = emit.shadow.spill_and_link_for_call(
                            builder,
                            locals,
                            &remaining_refs,
                            &ref_args,
                            bci,
                            emit.helpers.throw_stack_overflow,
                            emit.epilogue_block,
                        )?;
                        emit.begin_coop_site(builder);
                        let slow_ret =
                            emit_slow_invoke(emit, builder, bci, target, ic, &raw_args, call_state);
                        builder
                            .ins()
                            .jump(inline_done_block, &[BlockArg::Value(slow_ret)]);
                        emit.finish_coop_site(builder, locals, stack, bci);
                    }
                    builder.switch_to_block(inline_body);
                    // Once `cha_valid` passes for an already-allocated non-null receiver SSA
                    // value, its immutable runtime class cannot be any future subclass.
                    if let Some(recv) = recv_val {
                        emit.barrier_elision.record_cha_verified(recv);
                    }
                    if emit.abi.is_wasm32 {
                        emit.barrier_elision.record_cha_epoch_verified();
                    }
                }

                let mut local_lazy_dispatch: Option<Block> = None;
                let mut child_deopt_chain_vec: Vec<ActiveDeoptParent> = Vec::new();
                if emit.abi.is_wasm32 {
                    child_deopt_chain_vec.extend_from_slice(emit.deopt_chain);
                    let parent_locals = emit.snapshot_deopt_locals_raw(builder, locals, bci, bci);
                    let parent_stack = stack.snapshot_typed(builder);
                    child_deopt_chain_vec.push(ActiveDeoptParent {
                        class_ptr: emit.declaring_class_ptr,
                        method_ptr: emit.declaring_method_ptr,
                        caller_bci: bci as u32,
                        locals: parent_locals,
                        stack: parent_stack,
                        has_return_type: emit.has_return_type,
                    });
                }
                let child_deopt_chain: &[ActiveDeoptParent] = if emit.abi.is_wasm32 {
                    &child_deopt_chain_vec
                } else {
                    emit.deopt_chain
                };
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
                let mut child_had_call = true;
                let mut child_cha_verified = false;
                let mut inline_err: Option<crate::Error> = None;
                let parent_has_monitors = emit.has_monitors;
                let outer_direct_npe = emit.direct_npe_handler(bci);
                let outer_direct_aioobe = emit.direct_aioobe_handler(bci);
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
                                emit.wasm_coop_chunk,
                                emit.satb_active_ptr,
                                emit.card_table_bias,
                                emit.arena_base,
                                emit.arena_len,
                                emit.has_calls,
                                parent_has_monitors,
                                outer_direct_npe,
                                outer_direct_aioobe,
                                emit.epilogue_block,
                                emit.epilogue_no_unlock_block,
                                inline_done_block,
                                emit.call_args_slot,
                                emit.deopt_vals_slot,
                                emit.direct_sigs,
                                emit.pending_dispatches,
                                child_policy,
                                emit.ic_table,
                                child_scope_id,
                                child_inline_frame_id,
                                emit.cursors,
                                emit.call_site_locations,
                                emit.deopt_sites,
                                child_deopt_chain,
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
                                Ok((did_return, had_call, cha_ok)) => {
                                    emitted_return = did_return;
                                    child_had_call = had_call;
                                    child_cha_verified = cha_ok;
                                }
                                Err(err) => inline_err = Some(err),
                            }
                        };
                    inliner.with_inline_callee(caller_class_ptr, kind_code, cp_idx, &mut run_inline)
                };
                preserve_cha_epoch = emit.abi.is_wasm32
                    && !child_had_call
                    && (emit.barrier_elision.is_cha_epoch_verified() || child_cha_verified);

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
                        matching_entries: None,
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
                // When an enclosing guarded inline already constrained `recv`'s concrete `type_id`
                // set, narrow checks to the surviving intersection and elide unreachable targets
                // and `miss_block` completely (eliminating redundant nested `br_table`s!).
                let recv =
                    recv_val.ok_or_else(|| InternalError("missing guarded receiver".to_owned()))?;
                let known_set: Option<Vec<u32>> =
                    if let Some(tid) = emit.barrier_elision.known_type_id(recv) {
                        Some(vec![tid])
                    } else {
                        emit.barrier_elision
                            .known_type_id_set(recv)
                            .map(<[u32]>::to_vec)
                    };
                let effective_tids: Vec<Vec<u32>> = targets
                    .iter()
                    .map(|gt| {
                        if let Some(kset) = &known_set {
                            gt.expected_type_ids
                                .iter()
                                .copied()
                                .filter(|tid| kset.contains(tid))
                                .collect()
                        } else {
                            gt.expected_type_ids.clone()
                        }
                    })
                    .collect();
                let active_target_indices: Vec<usize> = effective_tids
                    .iter()
                    .enumerate()
                    .filter_map(|(i, tids)| (!tids.is_empty()).then_some(i))
                    .collect();
                let fully_covered = known_set.as_ref().is_some_and(|kset| {
                    !kset.is_empty()
                        && kset
                            .iter()
                            .all(|tid| effective_tids.iter().any(|tids| tids.contains(tid)))
                });

                // Capture the caller's cooperative deopt snapshot in the dominating pre-dispatch
                // block BEFORE branching into `body_blocks` / `miss_block` so every SSA value
                // strictly dominates all speculatively inlined callee bodies (and never emits
                // instructions after `miss_block`'s terminator).
                let mut child_deopt_chain_vec: Vec<ActiveDeoptParent> = Vec::new();
                if emit.abi.is_wasm32 {
                    child_deopt_chain_vec.extend_from_slice(emit.deopt_chain);
                    let parent_locals = emit.snapshot_deopt_locals_raw(builder, locals, bci, bci);
                    let parent_stack = stack.snapshot_typed(builder);
                    child_deopt_chain_vec.push(ActiveDeoptParent {
                        class_ptr: emit.declaring_class_ptr,
                        method_ptr: emit.declaring_method_ptr,
                        caller_bci: bci as u32,
                        locals: parent_locals,
                        stack: parent_stack,
                        has_return_type: emit.has_return_type,
                    });
                }

                let mut body_blocks: Vec<Option<Block>> = vec![None; targets.len()];
                for &idx in &active_target_indices {
                    body_blocks[idx] = Some(builder.create_block());
                }

                if fully_covered && active_target_indices.len() == 1 {
                    // Every concrete receiver `type_id` possible at this program point resolves to
                    // one single target method: jump straight into its inlined body with ZERO
                    // `type_id` load, ZERO guard branches, and ZERO `miss_block`!
                    let only_blk = body_blocks[active_target_indices[0]]
                        .ok_or_else(|| InternalError("missing guarded body block".to_owned()))?;
                    builder.ins().jump(only_blk, &[]);
                    builder.seal_block(only_blk);
                } else if fully_covered && active_target_indices.len() >= 2 {
                    // Every possible `type_id` is covered by `active_target_indices`: use the
                    // largest group as the default fallthrough so we only test the smaller
                    // group(s) and completely omit `miss_block`!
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
                    let default_idx = *active_target_indices
                        .iter()
                        .max_by_key(|&&idx| effective_tids[idx].len())
                        .unwrap_or(&active_target_indices[0]);
                    let mut checks: Vec<(u32, usize)> = Vec::new();
                    for &target_idx in &active_target_indices {
                        if target_idx == default_idx {
                            continue;
                        }
                        for &expected_tid in &effective_tids[target_idx] {
                            checks.push((expected_tid, target_idx));
                        }
                    }
                    let default_blk = body_blocks[default_idx]
                        .ok_or_else(|| InternalError("missing default guarded block".to_owned()))?;
                    let hash_table_plan = if checks.len() >= 8
                        || (checks.len() >= 5 && active_target_indices.len() >= 3)
                    {
                        find_perfect_tid_hash(&checks)
                    } else {
                        None
                    };
                    if let Some((table_len, shift, slot_map)) = hash_table_plan {
                        let mask = (table_len - 1) as i64;
                        let mixed = if shift == 0 {
                            actual_tid
                        } else {
                            let shifted = builder.ins().ushr_imm_s(actual_tid, i64::from(shift));
                            builder.ins().bxor(actual_tid, shifted)
                        };
                        let slot_idx = builder.ins().band_imm_s(mixed, mask);
                        let mut verify_blocks: Vec<(Block, u32, usize)> =
                            Vec::with_capacity(checks.len());
                        let mut jt_blocks = vec![default_blk; table_len];
                        for (slot, entry) in slot_map.into_iter().enumerate() {
                            if let Some((expected_tid, target_idx)) = entry {
                                let vblk = builder.create_block();
                                jt_blocks[slot] = vblk;
                                verify_blocks.push((vblk, expected_tid, target_idx));
                            }
                        }
                        let def_call = builder.func.dfg.block_call(default_blk, &[]);
                        let jt_calls: Vec<BlockCall> = jt_blocks
                            .into_iter()
                            .map(|blk| builder.func.dfg.block_call(blk, &[]))
                            .collect();
                        let jt = builder.create_jump_table(JumpTableData::new(def_call, &jt_calls));
                        builder.ins().br_table(slot_idx, jt);
                        for (vblk, expected_tid, target_idx) in verify_blocks {
                            builder.seal_block(vblk);
                            builder.switch_to_block(vblk);
                            let is_match = builder.ins().icmp_imm_s(
                                IntCC::Equal,
                                actual_tid,
                                i64::from(expected_tid),
                            );
                            let target_blk = body_blocks[target_idx].ok_or_else(|| {
                                InternalError("missing guarded target block".to_owned())
                            })?;
                            builder
                                .ins()
                                .brif(is_match, target_blk, &[], default_blk, &[]);
                        }
                    } else {
                        for (c_idx, &(expected_tid, target_idx)) in checks.iter().enumerate() {
                            let is_match = builder.ins().icmp_imm_s(
                                IntCC::Equal,
                                actual_tid,
                                i64::from(expected_tid),
                            );
                            let next_check = if c_idx + 1 < checks.len() {
                                builder.create_block()
                            } else {
                                default_blk
                            };
                            let target_blk = body_blocks[target_idx].ok_or_else(|| {
                                InternalError("missing guarded target block".to_owned())
                            })?;
                            builder
                                .ins()
                                .brif(is_match, target_blk, &[], next_check, &[]);
                            if c_idx + 1 < checks.len() {
                                builder.seal_block(next_check);
                                builder.switch_to_block(next_check);
                            }
                        }
                    }
                    for &idx in &active_target_indices {
                        if let Some(blk) = body_blocks[idx] {
                            builder.seal_block(blk);
                        }
                    }
                } else {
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
                    let is_miss_cold = !emit.inliner.is_partial_megamorphic_site(
                        emit.declaring_class_ptr,
                        emit.scope_id,
                        bci,
                    );
                    let miss_block = builder.create_block();
                    if is_miss_cold {
                        builder.set_cold_block(miss_block);
                    }

                    let mut checks: Vec<(u32, usize)> = Vec::new();
                    for &target_idx in &active_target_indices {
                        for &expected_tid in &effective_tids[target_idx] {
                            checks.push((expected_tid, target_idx));
                        }
                    }
                    let hash_table_plan = if checks.len() >= 8
                        || (checks.len() >= 5 && active_target_indices.len() >= 3)
                    {
                        find_perfect_tid_hash(&checks)
                    } else {
                        None
                    };
                    if let Some((table_len, shift, slot_map)) = hash_table_plan {
                        // O(1) collision-free hash `br_table` dispatch for multi-way guarded /
                        // partial-megamorphic inlining: eliminates N-step unpredictable branch chains!
                        let mask = (table_len - 1) as i64;
                        let mixed = if shift == 0 {
                            actual_tid
                        } else {
                            let shifted = builder.ins().ushr_imm_s(actual_tid, i64::from(shift));
                            builder.ins().bxor(actual_tid, shifted)
                        };
                        let slot_idx = builder.ins().band_imm_s(mixed, mask);
                        let mut verify_blocks: Vec<(Block, u32, usize)> =
                            Vec::with_capacity(checks.len());
                        let mut jt_blocks = vec![miss_block; table_len];
                        for (slot, entry) in slot_map.into_iter().enumerate() {
                            if let Some((expected_tid, target_idx)) = entry {
                                let vblk = builder.create_block();
                                jt_blocks[slot] = vblk;
                                verify_blocks.push((vblk, expected_tid, target_idx));
                            }
                        }
                        let def_call = builder.func.dfg.block_call(miss_block, &[]);
                        let jt_calls: Vec<BlockCall> = jt_blocks
                            .into_iter()
                            .map(|blk| builder.func.dfg.block_call(blk, &[]))
                            .collect();
                        let jt = builder.create_jump_table(JumpTableData::new(def_call, &jt_calls));
                        builder.ins().br_table(slot_idx, jt);
                        for (vblk, expected_tid, target_idx) in verify_blocks {
                            builder.seal_block(vblk);
                            builder.switch_to_block(vblk);
                            let is_match = builder.ins().icmp_imm_s(
                                IntCC::Equal,
                                actual_tid,
                                i64::from(expected_tid),
                            );
                            let target_blk = body_blocks[target_idx].ok_or_else(|| {
                                InternalError("missing guarded target block".to_owned())
                            })?;
                            builder
                                .ins()
                                .brif(is_match, target_blk, &[], miss_block, &[]);
                        }
                    } else if checks.is_empty() {
                        builder.ins().jump(miss_block, &[]);
                    } else {
                        for (c_idx, &(expected_tid, target_idx)) in checks.iter().enumerate() {
                            let is_match = builder.ins().icmp_imm_s(
                                IntCC::Equal,
                                actual_tid,
                                i64::from(expected_tid),
                            );
                            let next_check = if c_idx + 1 < checks.len() {
                                builder.create_block()
                            } else {
                                miss_block
                            };
                            let target_blk = body_blocks[target_idx].ok_or_else(|| {
                                InternalError("missing guarded target block".to_owned())
                            })?;
                            builder
                                .ins()
                                .brif(is_match, target_blk, &[], next_check, &[]);
                            if c_idx + 1 < checks.len() {
                                builder.seal_block(next_check);
                                builder.switch_to_block(next_check);
                            }
                        }
                    }
                    builder.seal_block(miss_block);
                    for &idx in &active_target_indices {
                        if let Some(blk) = body_blocks[idx] {
                            builder.seal_block(blk);
                        }
                    }

                    // Miss fallback: dispatch via full CallIc fast path (`DIRECT_FAST` /
                    // `POLYMORPHIC_FAST` / `MEGAMORPHIC` -> `call_indirect`), reusing `actual_tid`
                    // already loaded in register above.
                    builder.switch_to_block(miss_block);
                    if is_miss_cold && (cfg!(target_family = "wasm") || !emit.abi.is_wasm32) {
                        // Count runtime misses on speculative guards and signal safepoint
                        // re-specialization only once this function crosses
                        // `GUARDED_MISS_REOPT_THRESHOLD`, preventing cold 1-hit guard misses from
                        // causing recompilation storms.
                        let hits_ptr = builder.ins().iconst(
                            emit.ptr_type,
                            emit.ic_table.guarded_miss_hits_ptr() as usize as i64,
                        );
                        let hits =
                            builder
                                .ins()
                                .load(types::I32, MemFlagsData::trusted(), hits_ptr, 0);
                        let next_hits = builder.ins().iadd_imm_s(hits, 1);
                        builder
                            .ins()
                            .store(MemFlagsData::trusted(), next_hits, hits_ptr, 0);
                        let hit_threshold = builder.ins().icmp_imm_s(
                            IntCC::Equal,
                            next_hits,
                            i64::from(FastIcTable::GUARDED_MISS_REOPT_THRESHOLD),
                        );
                        let mark_ready_blk = builder.create_block();
                        let cont_miss_blk = builder.create_block();
                        builder.set_cold_block(mark_ready_blk);
                        builder.set_cold_block(cont_miss_blk);
                        builder
                            .ins()
                            .brif(hit_threshold, mark_ready_blk, &[], cont_miss_blk, &[]);
                        builder.seal_block(mark_ready_blk);
                        builder.switch_to_block(mark_ready_blk);
                        let ready_ptr = builder.ins().iconst(
                            emit.ptr_type,
                            emit.ic_table.pic_miss_reopt_ready_ptr() as usize as i64,
                        );
                        let one = builder.ins().iconst(types::I32, 1);
                        builder
                            .ins()
                            .store(MemFlagsData::trusted(), one, ready_ptr, 0);
                        if emit.abi.is_wasm32 {
                            // Force the next cooperative loop entry/backedge to enter
                            // `jit_fast_safepoint_poll` immediately so guard-miss healing happens
                            // during the active workload phase rather than queuing up indefinitely.
                            let zero = builder.ins().iconst(types::I32, 0);
                            builder.ins().store(
                                MemFlagsData::trusted(),
                                zero,
                                emit.ctx_ptr,
                                emit.abi.ctx_coop_budget,
                            );
                        }
                        builder.ins().jump(cont_miss_blk, &[]);
                        builder.seal_block(cont_miss_blk);
                        builder.switch_to_block(cont_miss_blk);
                    }
                    let ic = emit.next_call_ic(builder, CallIc::UNRESOLVED, bci, true)?;
                    let (raw_args, ref_args) = encode_fallback_args(builder);
                    if emit.shadow.leaf_meta.is_none() {
                        emit.shadow
                            .spill(builder, locals, &remaining_refs, &ref_args, bci)?;
                    }
                    emit.begin_coop_site(builder);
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
                        Some(actual_tid),
                        &raw_args,
                        inline_done_block,
                        is_miss_cold,
                    )?;
                    emit.finish_coop_site(builder, locals, stack, bci);
                }

                let mut local_lazy_dispatch: Option<Block> = None;
                let child_deopt_chain: &[ActiveDeoptParent] = if emit.abi.is_wasm32 {
                    &child_deopt_chain_vec
                } else {
                    emit.deopt_chain
                };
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

                let parent_has_monitors = emit.has_monitors;
                let outer_direct_npe = emit.direct_npe_handler(bci);
                let outer_direct_aioobe = emit.direct_aioobe_handler(bci);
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
                            let Some(body_blk) = body_blocks[pos] else {
                                return;
                            };
                            emitted_targets[pos] = true;
                            let gt = &targets[pos];
                            builder.switch_to_block(body_blk);
                            let mut child_elision =
                                emit.barrier_elision.seed_for_inline(&typed_args);
                            child_elision.record_type_id_set(recv, &effective_tids[pos]);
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
                                emit.wasm_coop_chunk,
                                emit.satb_active_ptr,
                                emit.card_table_bias,
                                emit.arena_base,
                                emit.arena_len,
                                emit.has_calls,
                                parent_has_monitors,
                                outer_direct_npe,
                                outer_direct_aioobe,
                                emit.epilogue_block,
                                emit.epilogue_no_unlock_block,
                                inline_done_block,
                                emit.call_args_slot,
                                emit.deopt_vals_slot,
                                emit.direct_sigs,
                                emit.pending_dispatches,
                                child_policy,
                                emit.ic_table,
                                gt.child_scope_id,
                                gt.child_inline_frame_id,
                                emit.cursors,
                                emit.call_site_locations,
                                emit.deopt_sites,
                                child_deopt_chain,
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
                                Ok((true, _, _)) => emitted_count += 1,
                                Ok((false, _, _)) => {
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
                if emitted_count != active_target_indices.len() {
                    return Err(InternalError(
                        "planned speculative inline callee unavailable during codegen".to_owned(),
                    ));
                }
                if let Some(dispatch_block) = local_lazy_dispatch {
                    emit.pending_dispatches.push(PendingExceptionDispatch {
                        dispatch_block,
                        bci,
                        matching_entries: None,
                    });
                }
            }
        }

        builder.seal_block(inline_done_block);
        builder.switch_to_block(inline_done_block);
        emit.barrier_elision.on_safepoint_or_call();
        if preserve_cha_epoch {
            emit.barrier_elision.record_cha_epoch_verified();
        }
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
        let r64 = ptr_to_i64(builder, emit.ptr_type, r);
        if let Some(slot) = raw_args.first_mut() {
            *slot = r64;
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
        let zero_ic = builder.ins().iconst(emit.ptr_type, 0);
        let call_state = emit.shadow.spill_and_link_for_call(
            builder,
            locals,
            &refs,
            &ref_args,
            bci,
            emit.helpers.throw_stack_overflow,
            emit.epilogue_block,
        )?;
        emit.begin_coop_site(builder);
        let slow_ret = emit_slow_invoke(emit, builder, bci, target, zero_ic, &raw_args, call_state);
        let ok_blk = builder.create_block();
        builder.ins().jump(ok_blk, &[]);
        emit.finish_coop_site(builder, locals, stack, bci);
        builder.seal_block(ok_blk);
        builder.switch_to_block(ok_blk);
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

    let ic_ptr = emit.next_call_ic(builder, CallIc::UNRESOLVED, bci, false)?;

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

    emit.begin_coop_site(builder);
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
        None,
        &raw_args,
        done_block,
        emit.in_cold_bytecode,
    )?;
    emit.finish_coop_site(builder, locals, stack, bci);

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
    emit.begin_coop_site(builder);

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
            .iadd_imm_s(ic_ptr, i64::from(emit.abi.indy_ic_payload));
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
            .iadd_imm_s(ic_ptr, i64::from(emit.abi.indy_ic_fn_ptr));
        let ctor_fn_ptr =
            builder
                .ins()
                .atomic_load(emit.ptr_type, MemFlagsData::trusted(), ctor_fn_addr);
        let payload_addr = builder
            .ins()
            .iadd_imm_s(ic_ptr, i64::from(emit.abi.indy_ic_payload));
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
        let size_ptr = i64_to_ptr(builder, emit.ptr_type, size64);
        let aux_zero = builder.ins().iconst(types::I32, 0);
        let construct_init_block = builder.create_block();
        builder.append_block_param(construct_init_block, emit.ptr_type);
        emit.emit_inline_tlab_alloc(
            builder,
            size_ptr,
            None,
            type_id,
            aux_zero,
            slow_block,
            construct_init_block,
        );

        builder.switch_to_block(construct_init_block);
        let new_obj = builder.block_params(construct_init_block)[0];
        let new_obj64 = ptr_to_i64(builder, emit.ptr_type, new_obj);
        let mut ctor_args = Vec::with_capacity(raw_args.len() + 1);
        ctor_args.push(new_obj64);
        ctor_args.extend_from_slice(&raw_args);
        let mut ctor_ref_args = Vec::with_capacity(ref_args.len() + 1);
        ctor_ref_args.push(new_obj);
        ctor_ref_args.extend_from_slice(&ref_args);
        emit.shadow
            .spill(builder, locals, &refs, &ctor_ref_args, bci)?;
        let _ = emit_direct_call_indirect(emit, builder, ctor_fn_ptr, &ctor_args)?;
        emit.emit_pending_exception_check(builder, bci);
        builder
            .ins()
            .jump(done_block, &[BlockArg::Value(new_obj64)]);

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
        .iadd_imm_s(ic_ptr, i64::from(emit.abi.indy_ic_fn_ptr));
    let fn_ptr = builder
        .ins()
        .atomic_load(emit.ptr_type, MemFlagsData::trusted(), fn_addr);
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
            .iadd_imm_s(ic_ptr, i64::from(emit.abi.indy_ic_fn_ptr));
        let recv_fn_ptr =
            builder
                .ins()
                .atomic_load(emit.ptr_type, MemFlagsData::trusted(), recv_fn_addr);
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
        let recv = i64_to_ptr(builder, emit.ptr_type, raw_args[0]);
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
                .stack_store(ptr_type, arg, slot, (i * 8) as i32);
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
    emit.finish_coop_site(builder, locals, stack, bci);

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
    isa: CompileTarget<'a>,
    heap: FlatHeapAbi,
    helpers: &'a FastHelpers,
    parent_shadow: &ShadowState,
    ctx_ptr: Value,
    ic_table_ptr: Value,
    safepoint_flag_ptr: Option<Value>,
    wasm_coop_chunk: Option<(Variable, Variable)>,
    satb_active_ptr: Option<Value>,
    card_table_bias: Option<Value>,
    arena_base: Option<Value>,
    arena_len: Option<Value>,
    has_calls: bool,
    parent_has_monitors: bool,
    outer_direct_npe: Option<Block>,
    outer_direct_aioobe: Option<Block>,
    epilogue_block: Block,
    epilogue_no_unlock_block: Block,
    inline_done_block: Block,
    call_args_slot: Option<StackSlot>,
    deopt_vals_slot: &'a mut Option<StackSlot>,
    direct_sigs: [SigRef; MAX_REG_ARGS + 2],
    pending_dispatches: &'a mut Vec<PendingExceptionDispatch>,
    throw_policy: ThrowPolicy<'a>,
    ic_table: &'a FastIcTable,
    child_scope_id: usize,
    child_inline_frame_id: u32,
    cursors: &'a mut IcCursors,
    call_site_locations: &'a mut Vec<(usize, usize, u32)>,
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
) -> Result<(bool, bool, bool)> {
    let Some((max_stack, max_locals, instructions, exception_table)) =
        callee_method.attributes.iter().find_map(|attr| {
            if let Attribute::Code {
                max_stack,
                max_locals,
                code,
                exception_table,
                ..
            } = attr
            {
                Some((*max_stack, *max_locals, code, exception_table))
            } else {
                None
            }
        })
    else {
        return Err(InternalError(
            "Inlined callee missing Code attribute".to_owned(),
        ));
    };

    let ptr_type = builder.func.dfg.value_type(ctx_ptr);
    let abi = AbiLayout::for_ptr_type(ptr_type);
    let callee_pool = &callee_cf.constant_pool;
    let (callee_entry, callee_blocks, callee_ref_params) = control_flow_graph::get_blocks_for_ptr(
        builder,
        callee_pool,
        instructions,
        exception_table,
        ptr_type,
    )?;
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
    let mut callee_locals = LocalVariables::new_for_ptr(ptr_type);
    let mut callee_param_slots = Vec::with_capacity(typed_args.len());
    let mut local_idx = 0usize;
    for &(kind, val) in typed_args {
        callee_param_slots.push((local_idx, kind));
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
        ptr_type,
        abi,
        liveness: callee_liveness,
        frame_slot: Rc::clone(&parent_shadow.frame_slot),
        roots_slot: Rc::clone(&parent_shadow.roots_slot),
        capacity: parent_shadow.capacity,
        pinned_roots: parent_shadow.pinned_roots.clone(),
        inherited_roots: caller_live_roots,
        virtual_ref_vars: parent_shadow.virtual_ref_vars.clone(),
        inline_frame_id: child_inline_frame_id,
        leaf_meta: parent_shadow.leaf_meta,
    };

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
                    abi.ctx_pending_exception,
                );
                let exc_blk = b.create_block();
                b.set_cold_block(exc_blk);
                b.ins().brif(pending, exc_blk, &[], done, &[]);
                b.seal_block(exc_blk);
                b.switch_to_block(exc_blk);
                if abi.is_wasm32 {
                    let coop_blk = b.create_block();
                    let java_exc_blk = b.create_block();
                    b.set_cold_block(coop_blk);
                    b.set_cold_block(java_exc_blk);
                    let is_coop = b.ins().icmp_imm_u(
                        IntCC::Equal,
                        pending,
                        i64::try_from(FastJitContext::COOP_YIELD_SENTINEL).unwrap_or(2),
                    );
                    b.ins().brif(is_coop, coop_blk, &[], java_exc_blk, &[]);
                    b.seal_block(coop_blk);
                    b.seal_block(java_exc_blk);

                    b.switch_to_block(coop_blk);
                    let mut frames = Vec::with_capacity(deopt_chain.len() + 1);
                    let mut flat_vals: Vec<Value> = Vec::new();
                    let mut zero_i64: Option<Value> = None;
                    for parent in deopt_chain {
                        let mut local_descs = Vec::with_capacity(parent.locals.len());
                        for &(idx, kind, opt_v) in &parent.locals {
                            local_descs.push((idx, kind));
                            let encoded = match opt_v {
                                Some(raw_v) => encode_stack_value_to_u64(b, kind, raw_v),
                                None => {
                                    *zero_i64.get_or_insert_with(|| b.ins().iconst(types::I64, 0))
                                }
                            };
                            flat_vals.push(encoded);
                        }
                        let mut stack_descs = Vec::with_capacity(parent.stack.len());
                        for &(kind, raw_v) in &parent.stack {
                            stack_descs.push(kind);
                            flat_vals.push(encode_stack_value_to_u64(b, kind, raw_v));
                        }
                        frames.push(DeoptFrameDesc {
                            class_ptr: parent.class_ptr,
                            method_ptr: parent.method_ptr,
                            bci: parent.caller_bci,
                            locals: local_descs.into_boxed_slice(),
                            stack: stack_descs.into_boxed_slice(),
                            has_return_type: parent.has_return_type,
                        });
                    }
                    let mut callee_local_descs = Vec::with_capacity(callee_param_slots.len());
                    for (&(slot, _), &(st, raw_v)) in
                        callee_param_slots.iter().zip(typed_args.iter())
                    {
                        let kind = match st {
                            StackType::Reference => FastValueKind::Object,
                            StackType::Primitive(t) if t == types::I64 => FastValueKind::Long,
                            StackType::Primitive(t) if t == types::F32 => FastValueKind::Float,
                            StackType::Primitive(t) if t == types::F64 => FastValueKind::Double,
                            StackType::Primitive(_) => FastValueKind::Int,
                        };
                        callee_local_descs.push((slot as u16, kind));
                        flat_vals.push(encode_stack_value_to_u64(b, kind, raw_v));
                    }
                    frames.push(DeoptFrameDesc {
                        class_ptr: callee_class_ptr,
                        method_ptr: callee_method_ptr,
                        bci: 0,
                        locals: callee_local_descs.into_boxed_slice(),
                        stack: Box::new([]),
                        has_return_type: callee_ret_type.is_some(),
                    });
                    let site_id = deopt_sites.len() as i64;
                    deopt_sites.push(DeoptSite {
                        frames: frames.into_boxed_slice(),
                        reason: DeoptReason::CoopYield,
                    });
                    let vals_ptr = if flat_vals.is_empty() {
                        b.ins().iconst(ptr_type, 0)
                    } else {
                        let need_bytes = (flat_vals.len() * 8) as u32;
                        let slot = if let Some(existing) = *deopt_vals_slot {
                            let data = &mut b.func.sized_stack_slots[existing];
                            if data.size < need_bytes {
                                data.size = need_bytes;
                            }
                            existing
                        } else {
                            let fresh = b.create_sized_stack_slot(StackSlotData::new(
                                StackSlotKind::ExplicitSlot,
                                need_bytes,
                                3,
                            ));
                            *deopt_vals_slot = Some(fresh);
                            fresh
                        };
                        for (i, &val) in flat_vals.iter().enumerate() {
                            b.ins().stack_store(ptr_type, val, slot, (i * 8) as i32);
                        }
                        b.ins().stack_addr(ptr_type, slot, 0)
                    };
                    let site_v = b.ins().iconst(types::I32, site_id);
                    let nvals_v = b.ins().iconst(types::I32, flat_vals.len() as i64);
                    let call = b.ins().call(
                        helpers.deopt_trap,
                        &[ctx_ptr, site_v, ic_table_ptr, vals_ptr, nvals_v],
                    );
                    let ret = b.inst_results(call)[0];
                    b.ins()
                        .jump(epilogue_no_unlock_block, &[BlockArg::Value(ret)]);

                    b.switch_to_block(java_exc_blk);
                }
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

    let mut callee_stack = OperandStack::with_capacity_and_ptr(max_stack, ptr_type);
    callee_stack.mark_references(callee_ref_params);

    let has_callee_handlers = !exception_table.is_empty();
    let mut callee_pending_dispatches: Vec<PendingExceptionDispatch> = Vec::new();
    let mut callee_unmatched: Option<Block> = None;

    let (child_return_emitted, child_had_call, child_cha_ok) = {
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
            ptr_type,
            abi,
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
            wasm_coop_chunk,
            satb_active_ptr,
            card_table_bias,
            arena_base,
            arena_len,
            has_calls,
            has_monitors: parent_has_monitors || sync_monitor_obj.is_some(),
            sync_monitor_obj,
            max_locals: usize::from(max_locals),
            param_slots: callee_param_slots,
            deopt_local_types: AHashMap::default(),
            tail_call: None,
            block_terminated_override: false,
            rce_elided_bcis: AHashSet::default(),
            epilogue_block,
            epilogue_no_unlock_block,
            return_block: body_return_block,
            return_emitted: false,
            call_args_slot,
            deopt_vals_slot,
            direct_sigs,
            pending_dispatches: child_pending,
            shared_dispatch_blocks: AHashMap::default(),
            direct_npe_handlers: AHashMap::default(),
            direct_aioobe_handlers: AHashMap::default(),
            outer_direct_npe: if sync_monitor_obj.is_some() {
                None
            } else {
                outer_direct_npe
            },
            outer_direct_aioobe: if sync_monitor_obj.is_some() {
                None
            } else {
                outer_direct_aioobe
            },
            throw_policy: child_throw_policy,
            ic_table,
            method_kind_flags: callee_method_kind_flags,
            emit_final_freeze: callee_emit_final_freeze,
            return_base_type: callee_return_base_type,
            has_return_type: callee_ret_type.is_some(),
            coop_yield_block: None,
            scope_id: child_scope_id,
            entry_bci: 0,
            entry_block_switched: true,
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
        (
            child_emit.return_emitted,
            child_emit.barrier_elision.had_safepoint_or_call() || sync_monitor_obj.is_some(),
            child_emit.barrier_elision.is_cha_epoch_verified(),
        )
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
                        let ret_ptr = i64_to_ptr(b, ptr_type, ret_bits);
                        callee_shadow.spill_inherited_and_extra(b, &[ret_ptr], 0);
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
                        abi.ctx_pending_exception,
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
            if abi.is_wasm32 {
                let pending = builder.ins().load(
                    types::I64,
                    MemFlagsData::trusted(),
                    ctx_ptr,
                    abi.ctx_pending_exception,
                );
                let is_coop = builder.ins().icmp_imm_u(
                    IntCC::Equal,
                    pending,
                    i64::try_from(FastJitContext::COOP_YIELD_SENTINEL).unwrap_or(2),
                );
                let unlock_blk = builder.create_block();
                builder.set_cold_block(unlock_blk);
                let zero = builder.ins().iconst(types::I64, 0);
                builder.ins().brif(
                    is_coop,
                    epilogue_no_unlock_block,
                    &[BlockArg::Value(zero)],
                    unlock_blk,
                    &[],
                );
                builder.seal_block(unlock_blk);
                builder.switch_to_block(unlock_blk);
            }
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

    Ok((child_return_emitted, child_had_call, child_cha_ok))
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
        let ptr_type = builder.func.dfg.value_type(emit.ctx_ptr);
        for (i, &arg) in raw_args.iter().enumerate() {
            builder
                .ins()
                .stack_store(ptr_type, arg, slot, (i * 8) as i32);
        }
        let args_ptr = builder.ins().stack_addr(ptr_type, slot, 0);
        let sig = emit.direct_sigs[MAX_REG_ARGS + 1];
        let call = builder
            .ins()
            .call_indirect(sig, fn_ptr, &[emit.ctx_ptr, args_ptr]);
        Ok(builder.inst_results(call)[0])
    }
}

/// Finds a compact power-of-2 collision-free hash `(tid ^ (tid >> shift)) & (len - 1)` mapping
/// all `(expected_tid, target_idx)` pairs in `checks` to distinct jump-table slots.
#[expect(
    clippy::type_complexity,
    reason = "compact internal helper returning (table_len, shift, slot_assignments)"
)]
fn find_perfect_tid_hash(
    checks: &[(u32, usize)],
) -> Option<(usize, u32, Vec<Option<(u32, usize)>>)> {
    let min_len = checks.len().next_power_of_two().max(8);
    let mut table_len = min_len;
    while table_len <= 128 {
        let mask = (table_len - 1) as u32;
        for shift in 0..16u32 {
            let mut slots: Vec<Option<(u32, usize)>> = vec![None; table_len];
            let mut ok = true;
            for &(tid, target_idx) in checks {
                let h = if shift == 0 {
                    tid & mask
                } else {
                    (tid ^ (tid >> shift)) & mask
                } as usize;
                if slots[h].is_some() {
                    ok = false;
                    break;
                }
                slots[h] = Some((tid, target_idx));
            }
            if ok {
                return Some((table_len, shift, slots));
            }
        }
        table_len *= 2;
    }
    None
}
