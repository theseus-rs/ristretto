//! Planned speculative, guarded, CHA-dominant, partial early-return, and bundled call emission.

use super::super::dispatch::{
    encode_stack_value_to_u64, field_type_to_stack_type, field_type_to_value_kind,
    pop_value_by_kind, stack_live_refs,
};
use super::super::{
    ActiveDeoptParent, EarlyReturnGuardSource, EmitCtx, GuardedTargetBody, InlineCalleeKind,
    InlinePlanEntry, PendingExceptionDispatch, SharedThrowBlocks, ThrowPolicy, i64_to_ptr,
};
use super::ic_dispatch::{emit_call_ic_dispatch, emit_slow_invoke, emit_tid_dispatch};
use super::inlining::{emit_bundled_wasm_call, emit_inlined_callee};
use super::{jump_with_decoded_raw_ret, native_return_param_type};
use crate::Error::{InternalError, UnsupportedMethod};
use crate::Result;
use crate::control_flow_graph::StackType;
use crate::fast::abi::{CallIc, DeoptReason, FastFieldKind, FastIcTable, FastValueKind};
use crate::instruction::CallTarget;
use crate::local_variables::LocalVariables;
use crate::operand_stack::OperandStack;
use ahash::AHashSet;
use cranelift::codegen::ir::{BlockArg, MemFlagsData};
use cranelift::prelude::*;
use ristretto_classfile::{ClassFile, FieldType, Method};
use std::any::Any;
use std::sync::Arc;

/// Materializes any scalar-replaced `VirtualObject` arguments on a cold CHA-invalidation
/// fallback path so `emit_slow_invoke` receives genuine initialized heap objects.
fn materialize_cha_fallback_args(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    remaining_refs: &[Value],
    typed_args: &[(StackType, Value)],
    bci: usize,
) -> Result<Vec<(StackType, Value)>> {
    let mut fb_typed_args = typed_args.to_vec();
    let Some(mat_args) = emit
        .ea_plan
        .cha_materialize_args
        .get(&(emit.scope_id, bci))
        .cloned()
    else {
        return Ok(fb_typed_args);
    };
    let mut mat_extra_roots: Vec<Value> = fb_typed_args
        .iter()
        .filter_map(|&(st, v)| (st == StackType::Reference).then_some(v))
        .collect();
    for (arg_i, alloc_key) in mat_args {
        let (Some(info), Some(vobj)) = (
            emit.ea_plan.scalar_allocs.get(&alloc_key),
            emit.virtual_objs.get(&alloc_key),
        ) else {
            continue;
        };
        let ready_ic_addr = emit
            .ic_table
            .alloc_ready_alloc_ic(info.type_id, info.alloc_size);
        let leaf_prev =
            emit.shadow
                .spill_and_link(builder, locals, remaining_refs, &mat_extra_roots, bci)?;
        let bci_v = builder.ins().iconst(types::I32, bci as i64);
        let zero_cp = builder.ins().iconst(types::I32, 0);
        let ready_ic_v = builder.ins().iconst(emit.ptr_type, ready_ic_addr as i64);
        let call = builder.ins().call(
            emit.helpers.alloc_object_slow,
            &[
                emit.ctx_ptr,
                bci_v,
                emit.class_ptr,
                zero_cp,
                ready_ic_v,
                emit.ic_table_ptr,
            ],
        );
        let raw_obj = builder.inst_results(call)[0];
        emit.shadow.unlink_if_leaf(builder, leaf_prev);
        emit.emit_pending_exception_check(builder, bci);
        let mat_obj = i64_to_ptr(builder, emit.ptr_type, raw_obj);
        for (&byte_offset, &(var, fkind)) in &vobj.fields {
            let fv = builder.use_var(var);
            let off_i32 = byte_offset as i32;
            match fkind {
                FastFieldKind::Boolean => {
                    let b = builder.ins().band_imm_s(fv, 1);
                    builder
                        .ins()
                        .istore8(MemFlagsData::trusted(), b, mat_obj, off_i32);
                }
                FastFieldKind::Byte => {
                    builder
                        .ins()
                        .istore8(MemFlagsData::trusted(), fv, mat_obj, off_i32);
                }
                FastFieldKind::Char | FastFieldKind::Short => {
                    builder
                        .ins()
                        .istore16(MemFlagsData::trusted(), fv, mat_obj, off_i32);
                }
                FastFieldKind::Int
                | FastFieldKind::Long
                | FastFieldKind::Float
                | FastFieldKind::Double => {
                    builder
                        .ins()
                        .store(MemFlagsData::trusted(), fv, mat_obj, off_i32);
                }
                FastFieldKind::Reference => {
                    let slot_addr = builder.ins().iadd_imm_s(mat_obj, i64::from(byte_offset));
                    emit.emit_ref_store_with_barrier(
                        builder,
                        locals,
                        remaining_refs,
                        &[mat_obj],
                        mat_obj,
                        slot_addr,
                        Some(byte_offset),
                        fv,
                        bci,
                        false,
                        false,
                    );
                }
            }
        }
        if let Some(slot) = fb_typed_args.get_mut(arg_i) {
            slot.1 = mat_obj;
        }
        mat_extra_roots.push(mat_obj);
    }
    Ok(fb_typed_args)
}

pub(super) fn try_emit_planned_invoke(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    target: CallTarget,
    cp_idx: u16,
    has_recv: bool,
    kind_code: u32,
    param_types: &[FieldType],
    ret_type: Option<&FieldType>,
) -> Result<bool> {
    let Some(plan_entry) = emit.inline_plan.get(&(emit.scope_id, bci)).cloned() else {
        return Ok(false);
    };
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

    let ret_kind = ret_type.map_or(FastValueKind::Void, field_type_to_value_kind);
    let inline_done_param_ty = native_return_param_type(ret_kind, emit.ptr_type);
    let inline_done_block = builder.create_block();
    if let Some(ty) = inline_done_param_ty {
        builder.append_block_param(inline_done_block, ty);
    }

    let caller_has_handler = matches!(emit.throw_policy, ThrowPolicy::Local { .. }) && {
        let pc_u16 = u16::try_from(bci).unwrap_or(u16::MAX);
        emit.exception_table
            .iter()
            .any(|e| e.range_pc.contains(&pc_u16))
    };

    let encode_fallback_args_for =
        |b: &mut FunctionBuilder<'_>, args: &[(StackType, Value)]| -> (Vec<Value>, Vec<Value>) {
            let kinds = has_recv
                .then_some(FastValueKind::Object)
                .into_iter()
                .chain(param_types.iter().map(field_type_to_value_kind));
            let mut raw_args = Vec::with_capacity(args.len());
            let mut ref_args = Vec::new();
            for ((_, value), kind) in args.iter().zip(kinds) {
                raw_args.push(encode_stack_value_to_u64(b, kind, *value));
                if kind == FastValueKind::Object {
                    ref_args.push(*value);
                }
            }
            (raw_args, ref_args)
        };
    let encode_fallback_args =
        |b: &mut FunctionBuilder<'_>| encode_fallback_args_for(b, &typed_args);

    let mut preserve_cha_epoch = false;
    let mut skip_safepoint_clear = false;
    let mut inlined_exit_facts: Option<super::super::ImmutableFacts> = None;
    let mut inlined_ret_val_fact: Option<super::super::VobjRefFact> = None;
    match plan_entry {
        InlinePlanEntry::Unconditional {
            child_scope_id,
            child_inline_frame_id,
            kind,
            exact_tid,
        } => {
            let already_cha_verified = emit.barrier_elision.is_cha_epoch_verified()
                || recv_val.is_some_and(|r| emit.barrier_elision.is_cha_verified(r));
            let skip_ic_guard = kind == InlineCalleeKind::Direct
                || already_cha_verified
                || emit
                    .ea_plan
                    .scalar_exact_cha_sites
                    .contains(&(emit.scope_id, bci));
            let mut cha_guard_deopts = true;
            if !skip_ic_guard {
                let inline_body = builder.create_block();
                let invalidated = builder.create_block();
                builder.set_cold_block(invalidated);

                let used_cha_flag = if !emit.has_monitors
                    && !emit.in_synthetic_thunk
                    && emit.ea_plan.scalar_allocs.is_empty()
                    && let Some(slot_kinds) = emit.deopt_local_types.get(&bci).cloned()
                {
                    // One-way CHA deopt guard: reads the shared `cha_valid` flag once
                    // per call-free/safepoint-free epoch (sound on both `wasm32` and native
                    // because CHA invalidation runs `execute_fence_handshake` before any
                    // instance of the newly linked overriding subclass can be allocated) and
                    // exits directly via `DEOPT_TRAP` if invalidated. Using a plain load lets
                    // Cranelift's egraph/alias-analysis CSE fields across inlined CHA calls.
                    let ptr_type = builder.func.dfg.value_type(emit.ctx_ptr);
                    let cha_ptr = builder.ins().iconst(ptr_type, emit.cha_valid_ptr as i64);
                    let valid = builder
                        .ins()
                        .load(types::I32, MemFlagsData::trusted(), cha_ptr, 0);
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
                    true
                } else {
                    let (ic, ic_addr) =
                        emit.next_call_ic_with_addr(builder, CallIc::INLINED, bci, false)?;
                    let state = builder.ins().load(
                        types::I32,
                        MemFlagsData::trusted().with_volatile(true),
                        ic,
                        0,
                    );
                    let valid =
                        builder
                            .ins()
                            .icmp_imm_s(IntCC::Equal, state, i64::from(CallIc::INLINED));
                    builder
                        .ins()
                        .brif(valid, inline_body, &[], invalidated, &[]);
                    builder.seal_block(inline_body);
                    builder.seal_block(invalidated);

                    builder.switch_to_block(invalidated);
                    let fb_typed_args = materialize_cha_fallback_args(
                        emit,
                        builder,
                        locals,
                        &remaining_refs,
                        &typed_args,
                        bci,
                    )?;
                    let (raw_args, ref_args) = encode_fallback_args_for(builder, &fb_typed_args);
                    let call_state = emit.spill_and_link_for_call(
                        builder,
                        locals,
                        &remaining_refs,
                        &ref_args,
                        bci,
                    )?;
                    emit.begin_coop_site(builder);
                    let slow_ret = emit_slow_invoke(
                        emit, builder, bci, target, ic_addr, &raw_args, call_state,
                    );
                    jump_with_decoded_raw_ret(
                        builder,
                        ret_kind,
                        emit.ptr_type,
                        slow_ret,
                        inline_done_block,
                    );
                    emit.finish_coop_site(builder, locals, stack, bci);
                    false
                };
                builder.switch_to_block(inline_body);
                cha_guard_deopts = used_cha_flag;
                // Only mutate parent `emit.barrier_elision` when invalidation deopts (so
                // `invalidated` cannot merge into `inline_done_block` with unverified CHA).
                if used_cha_flag {
                    if let Some(recv) = recv_val {
                        emit.barrier_elision.record_cha_verified(recv);
                    }
                    emit.barrier_elision.record_all_preexisting_cha_verified();
                    emit.barrier_elision.record_cha_epoch_verified();
                }
            }

            let mut local_lazy_dispatch: Option<Block> = None;
            let local_lazy_throws = SharedThrowBlocks::default();
            let (child_lazy_throws, child_lazy_caught) = match &emit.throw_policy {
                ThrowPolicy::LazyDispatch(_) => {
                    (emit.lazy_shared_throws, emit.lazy_caught_builtins)
                }
                ThrowPolicy::Local { .. } if caller_has_handler => {
                    if emit.abi.is_wasm32 && !emit.has_monitors {
                        (Some(&local_lazy_throws), 0u8)
                    } else {
                        (None, 0b111u8)
                    }
                }
                ThrowPolicy::Local { fallback: Some(_) } => (
                    emit.lazy_shared_throws,
                    emit.lazy_caught_builtins | emit.local_caught_builtins_at(bci),
                ),
                ThrowPolicy::Local { fallback: None } | ThrowPolicy::DirectEpilogue => {
                    (None, 0b111u8)
                }
            };
            let mut child_deopt_chain_vec: Vec<ActiveDeoptParent> = Vec::new();
            let track_deopt_chain =
                emit.abi.is_wasm32 || (!emit.has_monitors && emit.ea_plan.scalar_allocs.is_empty());
            if track_deopt_chain {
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
            let child_deopt_chain: &[ActiveDeoptParent] = if track_deopt_chain {
                &child_deopt_chain_vec
            } else {
                emit.deopt_chain
            };
            let inliner = emit.inliner;
            let inline_plan = emit.inline_plan;
            let indy_plan = emit.indy_plan;
            let scope_analyses = emit.scope_analyses;
            let ea_plan = emit.ea_plan;
            let virtual_objs = emit.virtual_objs;
            let caller_class_ptr = emit.declaring_class_ptr;
            let elide_sync_lock = emit
                .ea_plan
                .no_escape_lock_sites
                .contains(&(emit.scope_id, bci));
            let mut child_elision = Some({
                let mut ce = emit.barrier_elision.seed_for_inline(&typed_args);
                if !cha_guard_deopts {
                    // Inside `inline_body`, the `CallIc::INLINED` guard passed even though
                    // the `invalidated` slow-call arm merges into `inline_done_block`.
                    if let Some(recv) = recv_val {
                        ce.record_cha_verified(recv);
                    }
                    if emit.abi.is_wasm32 {
                        ce.record_all_preexisting_cha_verified();
                    }
                    ce.record_cha_epoch_verified();
                }
                ce
            });
            let mut emitted_return = false;
            let mut child_had_call = true;
            let mut child_cha_verified = false;
            let mut inline_err: Option<crate::Error> = None;
            let parent_has_monitors = emit.has_monitors;
            let outer_direct_npe = emit.direct_npe_handler(bci);
            let outer_direct_aioobe = emit.direct_aioobe_handler(bci);
            let child_outer_caught_builtins =
                emit.outer_caught_builtins | emit.local_caught_builtins_at(bci);
            let found = {
                let mut run_inline =
                    |callee_cf: &ClassFile<'_>,
                     callee_method: &Method,
                     callee_class_ptr: usize,
                     callee_method_ptr: usize| {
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
                            ThrowPolicy::Local { fallback: None } | ThrowPolicy::DirectEpilogue => {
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
                            emit.native_sp_countdown,
                            emit.wasm_coop_chunk,
                            emit.satb_active_ptr,
                            emit.card_table_bias,
                            emit.arena_base,
                            emit.arena_len,
                            emit.has_calls,
                            emit.has_allocs,
                            emit.has_hot_allocs,
                            emit.in_init_method,
                            emit.in_synthetic_thunk,
                            parent_has_monitors,
                            outer_direct_npe,
                            outer_direct_aioobe,
                            child_outer_caught_builtins,
                            child_lazy_throws,
                            child_lazy_caught,
                            emit.epilogue_block,
                            emit.epilogue_no_unlock_block,
                            inline_done_block,
                            emit.call_args_slot,
                            emit.deopt_vals_slot,
                            emit.direct_sigs,
                            emit.self_call_ref,
                            emit.bundled_func_refs,
                            emit.fast_leaf_map,
                            emit.bundled_call_sites,
                            emit.pending_dispatches,
                            child_policy,
                            emit.ic_table,
                            emit.cha_valid_ptr,
                            child_scope_id,
                            child_inline_frame_id,
                            emit.cursors,
                            emit.call_site_locations,
                            emit.deopt_sites,
                            child_deopt_chain,
                            inliner,
                            inline_plan,
                            indy_plan,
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
                            Ok(outcome) => {
                                emitted_return = outcome.return_emitted;
                                child_had_call = outcome.had_call;
                                child_cha_verified = outcome.cha_ok;
                                if skip_ic_guard || cha_guard_deopts {
                                    inlined_exit_facts = outcome.exit_facts;
                                    inlined_ret_val_fact = outcome.ret_val_fact;
                                }
                            }
                            Err(err) => inline_err = Some(err),
                        }
                    };
                if let Some(tid) = exact_tid {
                    let mut called = false;
                    let _ = inliner.with_tids_callees(
                        caller_class_ptr,
                        kind_code,
                        cp_idx,
                        &[tid],
                        &mut |_, cf, m, cptr, mptr, _| {
                            if !called {
                                called = true;
                                run_inline(cf, m, cptr, mptr);
                            }
                        },
                    );
                    called
                } else {
                    inliner.with_inline_callee(
                        caller_class_ptr,
                        kind_code,
                        cp_idx,
                        &mut |cf, m, cptr, mptr, _, _| run_inline(cf, m, cptr, mptr),
                    )
                }
            };
            preserve_cha_epoch = cha_guard_deopts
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
            let lazy_npe = local_lazy_throws.npe.get();
            let lazy_aioobe = local_lazy_throws.aioobe.get();
            let lazy_arith = local_lazy_throws.arith.get();
            if lazy_npe.is_some() || lazy_aioobe.is_some() || lazy_arith.is_some() {
                let _ = local_lazy_dispatch.get_or_insert_with(|| builder.create_block());
            }
            if let Some(dispatch_block) = local_lazy_dispatch {
                emit.pending_dispatches.push(PendingExceptionDispatch {
                    dispatch_block,
                    bci,
                    matching_entries: None,
                    lazy_npe,
                    lazy_aioobe,
                    lazy_arith,
                });
            }
            if !emitted_return {
                return Err(UnsupportedMethod(
                    "inlined callee has no reachable return".to_owned(),
                ));
            }
        }
        InlinePlanEntry::PartialEarlyReturn { guards, kind } => {
            let already_cha_verified = emit.barrier_elision.is_cha_epoch_verified()
                || recv_val.is_some_and(|r| emit.barrier_elision.is_cha_verified(r));
            let skip_ic_guard = kind == InlineCalleeKind::Direct
                || already_cha_verified
                || emit
                    .ea_plan
                    .scalar_exact_cha_sites
                    .contains(&(emit.scope_id, bci));
            emit.begin_coop_site(builder);
            if !skip_ic_guard {
                let guard_entry = builder.create_block();
                let invalidated = builder.create_block();
                builder.set_cold_block(invalidated);

                let used_cha_flag = if !emit.has_monitors
                    && !emit.in_synthetic_thunk
                    && emit.ea_plan.scalar_allocs.is_empty()
                    && let Some(slot_kinds) = emit.deopt_local_types.get(&bci).cloned()
                {
                    let ptr_type = builder.func.dfg.value_type(emit.ctx_ptr);
                    let cha_ptr = builder.ins().iconst(ptr_type, emit.cha_valid_ptr as i64);
                    let valid = builder
                        .ins()
                        .load(types::I32, MemFlagsData::trusted(), cha_ptr, 0);
                    builder
                        .ins()
                        .brif(valid, guard_entry, &[], invalidated, &[]);
                    builder.seal_block(guard_entry);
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
                    true
                } else {
                    let (ic, ic_addr) =
                        emit.next_call_ic_with_addr(builder, CallIc::INLINED, bci, false)?;
                    let state = builder.ins().load(
                        types::I32,
                        MemFlagsData::trusted().with_volatile(true),
                        ic,
                        0,
                    );
                    let valid =
                        builder
                            .ins()
                            .icmp_imm_s(IntCC::Equal, state, i64::from(CallIc::INLINED));
                    builder
                        .ins()
                        .brif(valid, guard_entry, &[], invalidated, &[]);
                    builder.seal_block(guard_entry);
                    builder.seal_block(invalidated);

                    builder.switch_to_block(invalidated);
                    let fb_typed_args = materialize_cha_fallback_args(
                        emit,
                        builder,
                        locals,
                        &remaining_refs,
                        &typed_args,
                        bci,
                    )?;
                    let (raw_args, ref_args) = encode_fallback_args_for(builder, &fb_typed_args);
                    let call_state = emit.spill_and_link_for_call(
                        builder,
                        locals,
                        &remaining_refs,
                        &ref_args,
                        bci,
                    )?;
                    let slow_ret = emit_slow_invoke(
                        emit, builder, bci, target, ic_addr, &raw_args, call_state,
                    );
                    jump_with_decoded_raw_ret(
                        builder,
                        ret_kind,
                        emit.ptr_type,
                        slow_ret,
                        inline_done_block,
                    );
                    false
                };
                builder.switch_to_block(guard_entry);
                if used_cha_flag {
                    if let Some(recv) = recv_val {
                        emit.barrier_elision.record_cha_verified(recv);
                    }
                    emit.barrier_elision.record_all_preexisting_cha_verified();
                    emit.barrier_elision.record_cha_epoch_verified();
                }
            }

            let slow_call_blk = builder.create_block();
            let slow_done = builder.create_block();
            builder.set_cold_block(slow_call_blk);
            builder.set_cold_block(slow_done);
            builder.append_block_param(slow_done, types::I64);

            for (gi, guard) in guards.iter().enumerate() {
                let val =
                    match guard.source {
                        EarlyReturnGuardSource::ThisField { byte_offset, kind } => {
                            let recv = recv_val.ok_or_else(|| {
                                InternalError("missing partial-inline receiver".to_owned())
                            })?;
                            let off = byte_offset as i32;
                            match kind {
                                FastFieldKind::Reference => builder.ins().load(
                                    emit.ptr_type,
                                    MemFlagsData::trusted(),
                                    recv,
                                    off,
                                ),
                                FastFieldKind::Boolean | FastFieldKind::Byte => builder
                                    .ins()
                                    .sload8(types::I32, MemFlagsData::trusted(), recv, off),
                                FastFieldKind::Char | FastFieldKind::Short => builder
                                    .ins()
                                    .uload16(types::I32, MemFlagsData::trusted(), recv, off),
                                FastFieldKind::Int => builder.ins().load(
                                    types::I32,
                                    MemFlagsData::trusted(),
                                    recv,
                                    off,
                                ),
                                _ => {
                                    return Err(InternalError(
                                        "unsupported partial-inline field kind".to_owned(),
                                    ));
                                }
                            }
                        }
                        EarlyReturnGuardSource::StaticField { cell_ptr, is_ref } => {
                            let ptr = builder.ins().iconst(emit.ptr_type, cell_ptr as i64);
                            if emit.isa.is_big_endian() {
                                let bits =
                                    builder
                                        .ins()
                                        .load(types::I64, MemFlagsData::trusted(), ptr, 0);
                                if is_ref {
                                    i64_to_ptr(builder, emit.ptr_type, bits)
                                } else {
                                    builder.ins().ireduce(types::I32, bits)
                                }
                            } else {
                                let ty = if is_ref { emit.ptr_type } else { types::I32 };
                                builder.ins().load(ty, MemFlagsData::trusted(), ptr, 0)
                            }
                        }
                        EarlyReturnGuardSource::Arg { arg_index, .. } => {
                            typed_args
                                .get(arg_index)
                                .ok_or_else(|| {
                                    InternalError(
                                        "partial-inline arg index out of range".to_owned(),
                                    )
                                })?
                                .1
                        }
                    };
                let fast_target = if gi + 1 < guards.len() {
                    builder.create_block()
                } else {
                    inline_done_block
                };
                if guard.fast_if_zero {
                    builder
                        .ins()
                        .brif(val, slow_call_blk, &[], fast_target, &[]);
                } else {
                    builder
                        .ins()
                        .brif(val, fast_target, &[], slow_call_blk, &[]);
                }
                if gi + 1 < guards.len() {
                    builder.seal_block(fast_target);
                    builder.switch_to_block(fast_target);
                }
            }

            builder.seal_block(slow_call_blk);
            builder.switch_to_block(slow_call_blk);
            let (raw_args, ref_args) = encode_fallback_args(builder);
            let (ic_ptr, ic_addr) =
                emit.next_call_ic_with_addr(builder, CallIc::UNRESOLVED, bci, false)?;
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
                ic_ptr,
                ic_addr,
                recv_val,
                None,
                &raw_args,
                slow_done,
                true,
            )?;
            emit.finish_coop_site(builder, locals, stack, bci);
            builder.seal_block(slow_done);
            builder.switch_to_block(slow_done);
            builder.ins().jump(inline_done_block, &[]);
        }
        InlinePlanEntry::BundledCall {
            wasm_func_idx,
            kind,
            pure_gc_free_nothrow,
        } => {
            let already_cha_verified = emit.barrier_elision.is_cha_epoch_verified()
                || recv_val.is_some_and(|r| emit.barrier_elision.is_cha_verified(r));
            let skip_ic_guard = kind == InlineCalleeKind::Direct
                || already_cha_verified
                || emit
                    .ea_plan
                    .scalar_exact_cha_sites
                    .contains(&(emit.scope_id, bci));
            let need_coop = !pure_gc_free_nothrow || !skip_ic_guard;
            if need_coop {
                emit.begin_coop_site(builder);
            }
            let mut had_slow_fallback = false;
            if !skip_ic_guard {
                let call_body = builder.create_block();
                let invalidated = builder.create_block();
                builder.set_cold_block(invalidated);

                let used_cha_flag = if !emit.has_monitors
                    && !emit.in_synthetic_thunk
                    && emit.ea_plan.scalar_allocs.is_empty()
                    && let Some(slot_kinds) = emit.deopt_local_types.get(&bci).cloned()
                {
                    let ptr_type = builder.func.dfg.value_type(emit.ctx_ptr);
                    let cha_ptr = builder.ins().iconst(ptr_type, emit.cha_valid_ptr as i64);
                    let valid = builder
                        .ins()
                        .load(types::I32, MemFlagsData::trusted(), cha_ptr, 0);
                    builder.ins().brif(valid, call_body, &[], invalidated, &[]);
                    builder.seal_block(call_body);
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
                    true
                } else {
                    had_slow_fallback = true;
                    let (ic, ic_addr) =
                        emit.next_call_ic_with_addr(builder, CallIc::INLINED, bci, false)?;
                    let state = builder.ins().load(
                        types::I32,
                        MemFlagsData::trusted().with_volatile(true),
                        ic,
                        0,
                    );
                    let valid =
                        builder
                            .ins()
                            .icmp_imm_s(IntCC::Equal, state, i64::from(CallIc::INLINED));
                    builder.ins().brif(valid, call_body, &[], invalidated, &[]);
                    builder.seal_block(call_body);
                    builder.seal_block(invalidated);

                    builder.switch_to_block(invalidated);
                    let fb_typed_args = materialize_cha_fallback_args(
                        emit,
                        builder,
                        locals,
                        &remaining_refs,
                        &typed_args,
                        bci,
                    )?;
                    let (raw_args, ref_args) = encode_fallback_args_for(builder, &fb_typed_args);
                    let call_state = emit.spill_and_link_for_call(
                        builder,
                        locals,
                        &remaining_refs,
                        &ref_args,
                        bci,
                    )?;
                    let slow_ret = emit_slow_invoke(
                        emit, builder, bci, target, ic_addr, &raw_args, call_state,
                    );
                    jump_with_decoded_raw_ret(
                        builder,
                        ret_kind,
                        emit.ptr_type,
                        slow_ret,
                        inline_done_block,
                    );
                    false
                };
                builder.switch_to_block(call_body);
                if used_cha_flag {
                    if let Some(recv) = recv_val {
                        emit.barrier_elision.record_cha_verified(recv);
                    }
                    emit.barrier_elision.record_all_preexisting_cha_verified();
                    emit.barrier_elision.record_cha_epoch_verified();
                }
            }

            let typed_ref_args: Vec<Value> = typed_args
                .iter()
                .filter_map(|&(st, v)| matches!(st, StackType::Reference).then_some(v))
                .collect();
            emit_bundled_wasm_call(
                emit,
                builder,
                locals,
                &remaining_refs,
                &typed_ref_args,
                bci,
                wasm_func_idx,
                &typed_args,
                ret_type,
                inline_done_block,
                false,
                !pure_gc_free_nothrow,
                pure_gc_free_nothrow,
                had_slow_fallback,
            )?;
            if pure_gc_free_nothrow && !had_slow_fallback {
                skip_safepoint_clear = true;
            }
            if need_coop {
                emit.finish_coop_site(builder, locals, stack, bci);
            }
        }
        InlinePlanEntry::Guarded {
            targets,
            cha_dominant,
        } => {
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

            let has_any_inline = active_target_indices
                .iter()
                .any(|&idx| matches!(targets[idx].body, GuardedTargetBody::Inline { .. }));
            let fast_leaf_map = emit.fast_leaf_map;
            let is_fast_leaf_arm = |idx: usize| -> bool {
                if let GuardedTargetBody::BundledCall {
                    wasm_func_idx,
                    pure_gc_free_nothrow: false,
                } = targets[idx].body
                {
                    wasm_func_idx != 0
                        && fast_leaf_map.is_some_and(|m| {
                            m.get(&wasm_func_idx).is_some_and(|&(_, rk)| rk == ret_kind)
                        })
                } else {
                    false
                }
            };
            let has_any_fast_leaf = active_target_indices
                .iter()
                .any(|&idx| is_fast_leaf_arm(idx));
            let non_pure_bundled_count = active_target_indices
                .iter()
                .filter(|&&idx| {
                    matches!(
                        targets[idx].body,
                        GuardedTargetBody::BundledCall {
                            pure_gc_free_nothrow: false,
                            ..
                        }
                    ) && !is_fast_leaf_arm(idx)
                })
                .count();
            let has_any_bundled = active_target_indices
                .iter()
                .any(|&idx| matches!(targets[idx].body, GuardedTargetBody::BundledCall { .. }));
            let typed_ref_args: Vec<Value> = if non_pure_bundled_count > 0 || has_any_fast_leaf {
                typed_args
                    .iter()
                    .filter_map(|&(st, v)| matches!(st, StackType::Reference).then_some(v))
                    .collect()
            } else {
                Vec::new()
            };
            // When ALL arms are intra-module bundled targets on a non-leaf frame, hoist
            // shadow-frame root spilling ONCE before the `br_table` and share ONE post-call
            // exception-check block across all non-pure bundled arms. When hot arms are inlined
            // or use pure fast-leaf companions (`H_fast`), keep the spill inside the non-fast
            // bundled arms only so fast paths execute zero shadow-frame memory stores.
            let hoisted_bundled_spill = non_pure_bundled_count >= 2
                && !has_any_inline
                && !has_any_fast_leaf
                && emit.shadow.leaf_meta.is_none();
            if hoisted_bundled_spill {
                emit.shadow
                    .spill(builder, locals, &remaining_refs, &typed_ref_args, bci)?;
            }

            // Capture the caller's deopt snapshot in the dominating pre-dispatch
            // block BEFORE branching into `body_blocks` / `miss_block` so every SSA value
            // strictly dominates all speculatively inlined callee bodies (and never emits
            // instructions after `miss_block`'s terminator).
            let mut child_deopt_chain_vec: Vec<ActiveDeoptParent> = Vec::new();
            let track_deopt_chain = has_any_inline
                && (emit.abi.is_wasm32
                    || (!emit.has_monitors && emit.ea_plan.scalar_allocs.is_empty()));
            if track_deopt_chain {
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

            let use_cha_dominant: Option<(usize, &[u32])> = cha_dominant
                .as_ref()
                .filter(|(dom_idx, excluded_tids)| {
                    !fully_covered
                        && known_set.is_none()
                        && !excluded_tids.is_empty()
                        && active_target_indices.contains(dom_idx)
                        && active_target_indices.iter().all(|&i| {
                            i == *dom_idx
                                || effective_tids[i].iter().any(|t| excluded_tids.contains(t))
                        })
                })
                .map(|(dom_idx, excluded_tids)| (*dom_idx, excluded_tids.as_slice()));

            let need_shared_coop = !fully_covered || has_any_bundled;
            if need_shared_coop {
                emit.begin_coop_site(builder);
            }

            let mut has_miss_block = !fully_covered;
            let mut miss_block_to_emit: Option<(Block, Value, bool)> = None;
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
                emit_tid_dispatch(
                    builder,
                    actual_tid,
                    &checks,
                    &body_blocks,
                    default_blk,
                    active_target_indices.len(),
                )?;
                for &idx in &active_target_indices {
                    if let Some(blk) = body_blocks[idx] {
                        builder.seal_block(blk);
                    }
                }
            } else if let Some((dom_idx, excluded_tids)) = use_cha_dominant {
                // CHA-backed negative guard: verify `cha_valid != 0` (elided when already
                // verified in this call-free epoch or for this preexisting receiver), check
                // ONLY the 1..=4 concrete subclasses that override the dominant target, and
                // fall through directly to `body_blocks[dom_idx]` with zero guard misses for
                // all inheriting subclasses (including future non-overriding subclasses).
                let already_cha_verified = emit.barrier_elision.is_cha_epoch_verified()
                    || emit.barrier_elision.is_cha_verified(recv);
                let miss_slot = targets.len();
                let mut checks: Vec<(u32, usize)> = Vec::with_capacity(excluded_tids.len());
                for &excl_tid in excluded_tids {
                    if let Some(&other_idx) = active_target_indices
                        .iter()
                        .find(|&&i| i != dom_idx && effective_tids[i].contains(&excl_tid))
                    {
                        checks.push((excl_tid, other_idx));
                    } else {
                        checks.push((excl_tid, miss_slot));
                    }
                }
                let need_miss =
                    !already_cha_verified || checks.iter().any(|&(_, slot)| slot == miss_slot);
                has_miss_block = need_miss;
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
                let miss_block_opt = need_miss.then(|| {
                    let blk = builder.create_block();
                    builder.set_cold_block(blk);
                    blk
                });
                if let Some(miss_blk) = miss_block_opt
                    && !already_cha_verified
                {
                    let cha_ok_block = builder.create_block();
                    let cha_ptr = builder
                        .ins()
                        .iconst(emit.ptr_type, emit.cha_valid_ptr as i64);
                    let valid = builder
                        .ins()
                        .load(types::I32, MemFlagsData::trusted(), cha_ptr, 0);
                    builder.ins().brif(valid, cha_ok_block, &[], miss_blk, &[]);
                    builder.seal_block(cha_ok_block);
                    builder.switch_to_block(cha_ok_block);
                }
                let mut dispatch_blocks = Vec::with_capacity(targets.len() + 1);
                dispatch_blocks.extend_from_slice(&body_blocks);
                dispatch_blocks.push(miss_block_opt);
                let dom_blk = body_blocks[dom_idx]
                    .ok_or_else(|| InternalError("missing dominant guarded block".to_owned()))?;
                emit_tid_dispatch(
                    builder,
                    actual_tid,
                    &checks,
                    &dispatch_blocks,
                    dom_blk,
                    active_target_indices.len() + usize::from(miss_block_opt.is_some()),
                )?;
                if let Some(miss_blk) = miss_block_opt {
                    builder.seal_block(miss_blk);
                    miss_block_to_emit = Some((miss_blk, actual_tid, true));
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

                let mut ordered_targets = active_target_indices.clone();
                if is_miss_cold {
                    // Stable-sort larger multi-subclass target groups ahead of single-subclass
                    // startup targets while preserving profile order among equal-sized groups.
                    ordered_targets
                        .sort_by(|&a, &b| effective_tids[b].len().cmp(&effective_tids[a].len()));
                }
                let mut checks: Vec<(u32, usize)> = Vec::new();
                for &target_idx in &ordered_targets {
                    for &expected_tid in &effective_tids[target_idx] {
                        checks.push((expected_tid, target_idx));
                    }
                }
                emit_tid_dispatch(
                    builder,
                    actual_tid,
                    &checks,
                    &body_blocks,
                    miss_block,
                    active_target_indices.len(),
                )?;
                builder.seal_block(miss_block);
                for &idx in &active_target_indices {
                    if let Some(blk) = body_blocks[idx] {
                        builder.seal_block(blk);
                    }
                }
                miss_block_to_emit = Some((miss_block, actual_tid, is_miss_cold));
            }

            if let Some((miss_block, actual_tid, is_miss_cold)) = miss_block_to_emit {
                // Miss fallback: dispatch via full CallIc fast path (`DIRECT_FAST` /
                // `POLYMORPHIC_FAST` / `MEGAMORPHIC` -> `call_indirect`), reusing `actual_tid`
                // already loaded in register above.
                builder.switch_to_block(miss_block);
                let fb_typed_args = materialize_cha_fallback_args(
                    emit,
                    builder,
                    locals,
                    &remaining_refs,
                    &typed_args,
                    bci,
                )?;
                let (raw_args, ref_args) = encode_fallback_args_for(builder, &fb_typed_args);
                if is_miss_cold && (cfg!(target_family = "wasm") || !emit.abi.is_wasm32) {
                    // Count runtime misses on speculative guards and signal safepoint
                    // re-specialization only once this function crosses
                    // `GUARDED_MISS_REOPT_THRESHOLD`, preventing cold 1-hit guard misses from
                    // causing recompilation storms.
                    let hits_ptr = builder.ins().iconst(
                        emit.ptr_type,
                        emit.ic_table.guarded_miss_hits_ptr() as usize as i64,
                    );
                    let hits = builder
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
                    } else {
                        let leaf_prev = emit.shadow.spill_and_link(
                            builder,
                            locals,
                            &remaining_refs,
                            &ref_args,
                            bci,
                        )?;
                        builder
                            .ins()
                            .call(emit.helpers.safepoint_poll, &[emit.ctx_ptr]);
                        emit.shadow.unlink_if_leaf(builder, leaf_prev);
                    }
                    builder.ins().jump(cont_miss_blk, &[]);
                    builder.seal_block(cont_miss_blk);
                    builder.switch_to_block(cont_miss_blk);
                }
                let (ic, ic_addr) =
                    emit.next_call_ic_with_addr(builder, CallIc::UNRESOLVED, bci, true)?;
                if emit.shadow.leaf_meta.is_none() && !hoisted_bundled_spill {
                    emit.shadow
                        .spill(builder, locals, &remaining_refs, &ref_args, bci)?;
                }
                let miss_done_block = builder.create_block();
                if is_miss_cold {
                    builder.set_cold_block(miss_done_block);
                }
                builder.append_block_param(miss_done_block, types::I64);
                emit_call_ic_dispatch(
                    emit,
                    builder,
                    locals,
                    &remaining_refs,
                    &ref_args,
                    bci,
                    target,
                    ic,
                    ic_addr,
                    recv_val,
                    Some(actual_tid),
                    &raw_args,
                    miss_done_block,
                    is_miss_cold,
                )?;
                builder.seal_block(miss_done_block);
                builder.switch_to_block(miss_done_block);
                let miss_raw = builder.block_params(miss_done_block)[0];
                jump_with_decoded_raw_ret(
                    builder,
                    ret_kind,
                    emit.ptr_type,
                    miss_raw,
                    inline_done_block,
                );
            }

            let mut emitted_targets = vec![false; targets.len()];
            let mut emitted_count = 0usize;
            let shared_bundled_exc_blk = (non_pure_bundled_count >= 2).then(|| {
                let blk = builder.create_block();
                if let Some(ty) = inline_done_param_ty {
                    builder.append_block_param(blk, ty);
                }
                blk
            });
            for &pos in &active_target_indices {
                if let GuardedTargetBody::BundledCall {
                    wasm_func_idx,
                    pure_gc_free_nothrow,
                } = targets[pos].body
                {
                    let body_blk = body_blocks[pos]
                        .ok_or_else(|| InternalError("missing bundled target block".to_owned()))?;
                    emitted_targets[pos] = true;
                    emitted_count += 1;
                    builder.switch_to_block(body_blk);
                    let arm_fast_leaf = is_fast_leaf_arm(pos);
                    let call_done = if pure_gc_free_nothrow || arm_fast_leaf {
                        inline_done_block
                    } else {
                        shared_bundled_exc_blk.unwrap_or(inline_done_block)
                    };
                    let check_exc = !pure_gc_free_nothrow
                        && (arm_fast_leaf || shared_bundled_exc_blk.is_none());
                    emit_bundled_wasm_call(
                        emit,
                        builder,
                        locals,
                        &remaining_refs,
                        &typed_ref_args,
                        bci,
                        wasm_func_idx,
                        &typed_args,
                        ret_type,
                        call_done,
                        hoisted_bundled_spill,
                        check_exc,
                        pure_gc_free_nothrow,
                        use_cha_dominant.is_some(),
                    )?;
                }
            }
            if let Some(exc_blk) = shared_bundled_exc_blk {
                builder.seal_block(exc_blk);
                builder.switch_to_block(exc_blk);
                let exc_ret = inline_done_param_ty.map(|_| builder.block_params(exc_blk)[0]);
                emit.emit_pending_exception_check(builder, bci);
                if let Some(v) = exc_ret {
                    builder.ins().jump(inline_done_block, &[BlockArg::Value(v)]);
                } else {
                    builder.ins().jump(inline_done_block, &[]);
                }
            }
            if need_shared_coop {
                emit.finish_coop_site(builder, locals, stack, bci);
            }

            let mut local_lazy_dispatch: Option<Block> = None;
            let local_lazy_throws = SharedThrowBlocks::default();
            let (child_lazy_throws, child_lazy_caught) = match &emit.throw_policy {
                ThrowPolicy::LazyDispatch(_) => {
                    (emit.lazy_shared_throws, emit.lazy_caught_builtins)
                }
                ThrowPolicy::Local { .. } if caller_has_handler => {
                    if emit.abi.is_wasm32 && !emit.has_monitors {
                        (Some(&local_lazy_throws), 0u8)
                    } else {
                        (None, 0b111u8)
                    }
                }
                ThrowPolicy::Local { fallback: Some(_) } => (
                    emit.lazy_shared_throws,
                    emit.lazy_caught_builtins | emit.local_caught_builtins_at(bci),
                ),
                ThrowPolicy::Local { fallback: None } | ThrowPolicy::DirectEpilogue => {
                    (None, 0b111u8)
                }
            };
            let mut inline_err: Option<crate::Error> = None;
            let mut guarded_any_had_call = has_miss_block || has_any_bundled;
            let mut guarded_all_cha_ok = !guarded_any_had_call;
            if has_any_inline {
                let child_deopt_chain: &[ActiveDeoptParent] = if track_deopt_chain {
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
                let parent_has_monitors = emit.has_monitors;
                let outer_direct_npe = emit.direct_npe_handler(bci);
                let outer_direct_aioobe = emit.direct_aioobe_handler(bci);
                let child_outer_caught_builtins =
                    emit.outer_caught_builtins | emit.local_caught_builtins_at(bci);
                let fallback_tids: Vec<u32> = if known_set.is_some() {
                    active_target_indices
                        .iter()
                        .filter(|&&pos| {
                            matches!(targets[pos].body, GuardedTargetBody::Inline { .. })
                        })
                        .flat_map(|&pos| effective_tids[pos].iter().copied())
                        .collect()
                } else {
                    Vec::new()
                };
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
                        let GuardedTargetBody::Inline {
                            child_scope_id,
                            child_inline_frame_id,
                        } = targets[pos].body
                        else {
                            return;
                        };
                        let Some(body_blk) = body_blocks[pos] else {
                            return;
                        };
                        emitted_targets[pos] = true;
                        builder.switch_to_block(body_blk);
                        let mut child_elision = emit.barrier_elision.seed_for_inline(&typed_args);
                        if use_cha_dominant.is_some() {
                            child_elision.record_cha_verified(recv);
                            child_elision.record_all_preexisting_cha_verified();
                            child_elision.record_cha_epoch_verified();
                        }
                        if use_cha_dominant.is_none_or(|(dom_idx, _)| pos != dom_idx) {
                            child_elision.record_type_id_set(recv, &effective_tids[pos]);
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
                            ThrowPolicy::Local { fallback: None } | ThrowPolicy::DirectEpilogue => {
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
                            emit.native_sp_countdown,
                            emit.wasm_coop_chunk,
                            emit.satb_active_ptr,
                            emit.card_table_bias,
                            emit.arena_base,
                            emit.arena_len,
                            emit.has_calls,
                            emit.has_allocs,
                            emit.has_hot_allocs,
                            emit.in_init_method,
                            emit.in_synthetic_thunk,
                            parent_has_monitors,
                            outer_direct_npe,
                            outer_direct_aioobe,
                            child_outer_caught_builtins,
                            child_lazy_throws,
                            child_lazy_caught,
                            emit.epilogue_block,
                            emit.epilogue_no_unlock_block,
                            inline_done_block,
                            emit.call_args_slot,
                            emit.deopt_vals_slot,
                            emit.direct_sigs,
                            emit.self_call_ref,
                            emit.bundled_func_refs,
                            emit.fast_leaf_map,
                            emit.bundled_call_sites,
                            emit.pending_dispatches,
                            child_policy,
                            emit.ic_table,
                            emit.cha_valid_ptr,
                            child_scope_id,
                            child_inline_frame_id,
                            emit.cursors,
                            emit.call_site_locations,
                            emit.deopt_sites,
                            child_deopt_chain,
                            inliner,
                            inline_plan,
                            emit.indy_plan,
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
                            Ok(outcome) if outcome.return_emitted => {
                                emitted_count += 1;
                                if outcome.had_call {
                                    guarded_any_had_call = true;
                                }
                                if !outcome.cha_ok {
                                    guarded_all_cha_ok = false;
                                }
                                if fully_covered && active_target_indices.len() == 1 {
                                    inlined_exit_facts = outcome.exit_facts;
                                    inlined_ret_val_fact = outcome.ret_val_fact;
                                }
                            }
                            Ok(_) => {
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
                if !fallback_tids.is_empty() {
                    let _ = inliner.with_tids_callees(
                        caller_class_ptr,
                        kind_code,
                        cp_idx,
                        &fallback_tids,
                        &mut run_spec,
                    );
                }
            }

            if let Some(err) = inline_err {
                return Err(err);
            }
            if emitted_count != active_target_indices.len() {
                return Err(InternalError(
                    "planned speculative inline callee unavailable during codegen".to_owned(),
                ));
            }
            if !guarded_any_had_call {
                preserve_cha_epoch =
                    emit.barrier_elision.is_cha_epoch_verified() || guarded_all_cha_ok;
            }
            let lazy_npe = local_lazy_throws.npe.get();
            let lazy_aioobe = local_lazy_throws.aioobe.get();
            let lazy_arith = local_lazy_throws.arith.get();
            if lazy_npe.is_some() || lazy_aioobe.is_some() || lazy_arith.is_some() {
                let _ = local_lazy_dispatch.get_or_insert_with(|| builder.create_block());
            }
            if let Some(dispatch_block) = local_lazy_dispatch {
                emit.pending_dispatches.push(PendingExceptionDispatch {
                    dispatch_block,
                    bci,
                    matching_entries: None,
                    lazy_npe,
                    lazy_aioobe,
                    lazy_arith,
                });
            }
        }
    }

    builder.seal_block(inline_done_block);
    builder.switch_to_block(inline_done_block);
    if skip_safepoint_clear {
        emit.barrier_elision.invalidate_all_fields();
    } else {
        emit.barrier_elision.on_safepoint_or_call();
        if preserve_cha_epoch {
            emit.barrier_elision.record_cha_epoch_verified();
        }
    }
    let pushed_obj_ret = match ret_kind {
        FastValueKind::Void => None,
        FastValueKind::Int => {
            stack.push_int(builder, builder.block_params(inline_done_block)[0])?;
            None
        }
        FastValueKind::Long => {
            stack.push_long(builder, builder.block_params(inline_done_block)[0])?;
            None
        }
        FastValueKind::Float => {
            stack.push_float(builder, builder.block_params(inline_done_block)[0])?;
            None
        }
        FastValueKind::Double => {
            stack.push_double(builder, builder.block_params(inline_done_block)[0])?;
            None
        }
        FastValueKind::Object => {
            let rv = builder.block_params(inline_done_block)[0];
            stack.push_object(builder, rv)?;
            Some(rv)
        }
    };
    if let Some(exit_facts) = &inlined_exit_facts {
        let ret_pair = pushed_obj_ret.zip(inlined_ret_val_fact);
        emit.barrier_elision
            .merge_inlined_exit_facts(exit_facts, &typed_args, ret_pair);
    } else if let Some((rv, rf)) = pushed_obj_ret.zip(inlined_ret_val_fact) {
        emit.barrier_elision.apply_ref_fact(rv, rf);
    }

    Ok(true)
}
