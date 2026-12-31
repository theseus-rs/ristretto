//! Inlined callee IR lowering and intra-module bundled WebAssembly direct call emitters.

use super::super::dispatch::{
    emit_bytecode_loop, encode_stack_value_to_u64, field_type_to_stack_type,
    field_type_to_value_kind,
};
use super::super::ea;
use super::super::pipeline::{
    BytecodeAnalysis, emit_exception_dispatches, has_branch_to_zero, written_local_slots,
};
use super::super::{
    ActiveDeoptParent, BarrierElisionState, EmitCtx, FastHelpers, IcCursors, ImmutableFacts,
    IndyPlanEntry, InlinePlanEntry, InlineProvider, PendingExceptionDispatch, ShadowState,
    SharedThrowBlocks, ThrowPolicy, VirtualObject, VobjRefFact, class_has_final_instance_fields,
    emit_inline_thin_monitorenter, emit_inline_thin_monitorexit,
};
use super::{decode_raw_i64_to_native, native_return_param_type};
use crate::Error::{InternalError, InvalidBlockAddress};
use crate::Result;
use crate::control_flow_graph::{self, StackType};
use crate::fast::abi::{
    DeoptFrameDesc, DeoptReason, DeoptSite, FastIcTable, FastJitContext, FastValueKind,
    FlatHeapAbi, MAX_REG_ARGS,
};
use crate::fast::wasm_backend::CompileTarget;
use crate::local_type::LocalType;
use crate::local_variables::LocalVariables;
use crate::operand_stack::OperandStack;
use crate::reference_liveness::ReferenceLiveness;
use ahash::{AHashMap, AHashSet};
use cranelift::codegen::ir::{
    BlockArg, ExtFuncData, ExternalName, FuncRef, MemFlagsData, SigRef, StackSlot, UserExternalName,
};
use cranelift::prelude::*;
use ristretto_classfile::attributes::Attribute;
use ristretto_classfile::{ClassFile, FieldType, Method, MethodAccessFlags};
use std::rc::Rc;

/// Outcome returned from [`emit_inlined_callee`] back to its caller, including sound
/// inter-procedural immutable facts proven across all normal return paths of the callee.
pub(super) struct InlinedCalleeOutcome {
    pub(super) return_emitted: bool,
    pub(super) had_call: bool,
    pub(super) cha_ok: bool,
    pub(super) exit_facts: Option<ImmutableFacts>,
    pub(super) ret_val_fact: Option<VobjRefFact>,
}

#[expect(
    clippy::fn_params_excessive_bools,
    reason = "inlined callee emitter threads independent caller and parent analysis flags"
)]
pub(super) fn emit_inlined_callee<'a>(
    isa: CompileTarget<'a>,
    heap: FlatHeapAbi,
    helpers: &'a FastHelpers,
    parent_shadow: &ShadowState,
    ctx_ptr: Value,
    ic_table_ptr: Value,
    safepoint_flag_ptr: Option<Value>,
    native_sp_countdown: Option<(Variable, i64)>,
    wasm_coop_chunk: Option<(Variable, Variable)>,
    satb_active_ptr: Option<Value>,
    card_table_bias: Option<Value>,
    arena_base: Option<Value>,
    arena_len: Option<Value>,
    has_calls: bool,
    has_allocs: bool,
    has_hot_allocs: bool,
    parent_in_init: bool,
    parent_in_synthetic_thunk: bool,
    parent_has_monitors: bool,
    outer_direct_npe: Option<Block>,
    outer_direct_aioobe: Option<Block>,
    outer_caught_builtins: u8,
    lazy_shared_throws: Option<&'a SharedThrowBlocks>,
    lazy_caught_builtins: u8,
    epilogue_block: Block,
    epilogue_no_unlock_block: Block,
    inline_done_block: Block,
    call_args_slot: Option<StackSlot>,
    deopt_vals_slot: &'a mut Option<StackSlot>,
    direct_sigs: [SigRef; MAX_REG_ARGS + 2],
    self_call_ref: Option<FuncRef>,
    bundled_func_refs: &'a mut AHashMap<u32, FuncRef>,
    fast_leaf_map: Option<&'a AHashMap<u32, (u32, FastValueKind)>>,
    bundled_call_sites: &'a mut Vec<(u32, u64, u64, bool)>,
    pending_dispatches: &'a mut Vec<PendingExceptionDispatch>,
    throw_policy: ThrowPolicy<'a>,
    ic_table: &'a FastIcTable,
    cha_valid_ptr: usize,
    child_scope_id: usize,
    child_inline_frame_id: u32,
    cursors: &'a mut IcCursors,
    call_site_locations: &'a mut Vec<(usize, usize, u32)>,
    deopt_sites: &'a mut Vec<DeoptSite>,
    deopt_chain: &'a [ActiveDeoptParent],
    inliner: &'a dyn InlineProvider,
    inline_plan: &'a AHashMap<(usize, usize), InlinePlanEntry>,
    indy_plan: &'a AHashMap<(usize, usize), IndyPlanEntry>,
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
) -> Result<InlinedCalleeOutcome> {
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
    let abi = isa.abi_layout();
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
        is_big_endian: parent_shadow.is_big_endian,
        liveness: callee_liveness,
        frame_slot: Rc::clone(&parent_shadow.frame_slot),
        roots_slot: Rc::clone(&parent_shadow.roots_slot),
        shared_throws: Rc::clone(&parent_shadow.shared_throws),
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
            abi,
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
                    let desc_addr =
                        ic_table.alloc_deopt_trap_site(crate::fast::abi::DeoptTrapSite {
                            site_id: site_id as i32,
                            nvals: flat_vals.len() as i32,
                            ic_table_ptr: std::ptr::from_ref(ic_table) as usize,
                        });
                    let desc_ptr = b.ins().iconst(ptr_type, desc_addr as i64);
                    let call = b
                        .ins()
                        .call(helpers.deopt_trap, &[ctx_ptr, desc_ptr, vals_ptr]);
                    let ret = b.inst_results(call)[0];
                    b.ins()
                        .jump(epilogue_no_unlock_block, &[BlockArg::Value(ret)]);

                    b.switch_to_block(java_exc_blk);
                }
                jump_outer_throw(b, &mut outer_throw_policy);
            },
        )?;
        let ret_blk = builder.create_block();
        let callee_ret_kind = callee_ret_type
            .as_ref()
            .map_or(FastValueKind::Void, field_type_to_value_kind);
        if let Some(ty) = native_return_param_type(callee_ret_kind, ptr_type) {
            builder.append_block_param(ret_blk, ty);
        }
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

    let (child_return_emitted, child_had_call, child_cha_ok, child_exit_facts, child_ret_val_fact) = {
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
            native_sp_countdown,
            wasm_coop_chunk,
            satb_active_ptr,
            card_table_bias,
            arena_base,
            arena_len,
            has_calls,
            has_allocs,
            has_hot_allocs,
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
            self_call_ref,
            bundled_func_refs,
            fast_leaf_map,
            bundled_call_sites,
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
            outer_caught_builtins: if sync_monitor_obj.is_some() {
                0b111
            } else {
                outer_caught_builtins
            },
            lazy_shared_throws: if sync_monitor_obj.is_some() {
                None
            } else {
                lazy_shared_throws
            },
            lazy_caught_builtins: if sync_monitor_obj.is_some() {
                0b111
            } else {
                lazy_caught_builtins
            },
            throw_policy: child_throw_policy,
            ic_table,
            cha_valid_ptr,
            method_kind_flags: callee_method_kind_flags,
            in_init_method: parent_in_init || callee_method_kind_flags == (1 << 30),
            emit_final_freeze: callee_emit_final_freeze,
            return_base_type: callee_return_base_type,
            return_is_raw_i64: false,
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
            indy_plan,
            scope_analyses,
            ea_plan,
            virtual_objs,
            barrier_elision,
            return_exit_facts: None,
            return_val_fact: None,
            in_cold_bytecode: false,
            in_throw_only_bytecode: false,
            in_synthetic_thunk: parent_in_synthetic_thunk
                || inliner.is_synthetic_thunk(callee_class_ptr),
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
            child_emit.return_exit_facts,
            child_emit.return_val_fact,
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
            let ret_val = builder.block_params(body_return_block).first().copied();
            emit_inline_thin_monitorexit(
                builder,
                abi,
                ctx_ptr,
                heap,
                sync_obj,
                0,
                helpers.monitorexit,
                |b| {
                    if callee_returns_object && let Some(ret_ptr) = ret_val {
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
            if let Some(v) = ret_val {
                builder.ins().jump(inline_done_block, &[BlockArg::Value(v)]);
            } else {
                builder.ins().jump(inline_done_block, &[]);
            }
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
                abi,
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

    Ok(InlinedCalleeOutcome {
        return_emitted: child_return_emitted,
        had_call: child_had_call,
        cha_ok: child_cha_ok,
        exit_facts: child_exit_facts,
        ret_val_fact: child_ret_val_fact,
    })
}

#[expect(
    clippy::too_many_arguments,
    clippy::fn_params_excessive_bools,
    reason = "bundled Wasm call emitter threads shadow-frame state, args, return type, and purity flags"
)]
pub(super) fn emit_bundled_wasm_call(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    refs: &[Value],
    ref_args: &[Value],
    bci: usize,
    wasm_func_idx: u32,
    typed_args: &[(StackType, Value)],
    ret_type: Option<&FieldType>,
    done_block: Block,
    already_spilled: bool,
    check_pending_exc: bool,
    pure_gc_free_nothrow: bool,
    cha_verified_override: bool,
) -> Result<()> {
    let use_native_abi = wasm_func_idx != 0;
    let ret_kind = ret_type.map_or(FastValueKind::Void, field_type_to_value_kind);
    let fast_leaf_idx = if use_native_abi && !pure_gc_free_nothrow {
        emit.fast_leaf_map
            .and_then(|m| m.get(&wasm_func_idx).copied())
            .and_then(|(fidx, rk)| (rk == ret_kind).then_some(fidx))
    } else {
        None
    };
    if let Some(fast_idx) = fast_leaf_idx {
        let fast_func_ref = if let Some(&cached) = emit.bundled_func_refs.get(&fast_idx) {
            cached
        } else {
            let mut sig = Signature::new(emit.isa.default_call_conv());
            sig.params.push(AbiParam::new(emit.ptr_type));
            for &(st, _) in typed_args {
                let ty = match st {
                    StackType::Reference => emit.ptr_type,
                    StackType::Primitive(t) => t,
                };
                sig.params.push(AbiParam::new(ty));
            }
            let packed_ret_ty = if ret_kind == FastValueKind::Void {
                types::I32
            } else {
                types::I64
            };
            sig.returns.push(AbiParam::new(packed_ret_ty));
            let sig_ref = builder.import_signature(sig);
            let user_name_ref = builder
                .func
                .declare_imported_user_function(UserExternalName {
                    namespace: crate::fast::wasm_backend::lower::BUNDLED_FUNC_NAMESPACE,
                    index: fast_idx,
                });
            let fref = builder.func.import_function(ExtFuncData {
                name: ExternalName::user(user_name_ref),
                signature: sig_ref,
                colocated: true,
                patchable: false,
            });
            emit.bundled_func_refs.insert(fast_idx, fref);
            fref
        };
        let mut fast_call_args = Vec::with_capacity(typed_args.len() + 1);
        fast_call_args.push(emit.ctx_ptr);
        for &(_, v) in typed_args {
            fast_call_args.push(v);
        }
        let fast_call = builder.ins().call(fast_func_ref, &fast_call_args);
        let packed = builder.inst_results(fast_call)[0];
        let bailed = if ret_kind == FastValueKind::Void {
            packed
        } else {
            builder.ins().icmp_imm_s(IntCC::SignedLessThan, packed, 0)
        };
        let fast_ok_blk = builder.create_block();
        let slow_blk = builder.create_block();
        builder.set_cold_block(slow_blk);
        builder.ins().brif(bailed, slow_blk, &[], fast_ok_blk, &[]);
        builder.seal_block(fast_ok_blk);
        builder.seal_block(slow_blk);

        builder.switch_to_block(fast_ok_blk);
        if ret_kind == FastValueKind::Void {
            builder.ins().jump(done_block, &[]);
        } else {
            let v = builder.ins().ireduce(types::I32, packed);
            builder.ins().jump(done_block, &[BlockArg::Value(v)]);
        }

        builder.switch_to_block(slow_blk);
    }
    // Direct native-ABI bundled calls pass reference arguments directly in Wasm parameters, where
    // the callee roots them whenever live across its own safepoints; any reference still live in
    // the caller after the call is already captured by `locals`/`refs`, so avoid spilling dead
    // call-only reference arguments into the caller's shadow frame.
    let spill_extra_refs: &[Value] = if use_native_abi { &[] } else { ref_args };
    let leaf_state = if pure_gc_free_nothrow {
        None
    } else if emit.shadow.leaf_meta.is_some() {
        emit.spill_and_link_for_call(builder, locals, refs, spill_extra_refs, bci)?
    } else if !already_spilled {
        emit.shadow
            .spill(builder, locals, refs, spill_extra_refs, bci)?;
        None
    } else {
        None
    };
    if wasm_func_idx >= 1 {
        let mut non_null_mask = 0u64;
        let mut cha_verified_mask = 0u64;
        let cha_epoch = cha_verified_override || emit.barrier_elision.is_cha_epoch_verified();
        for (i, &(st, v)) in typed_args.iter().enumerate().take(64) {
            if matches!(st, StackType::Reference) {
                if emit.barrier_elision.is_known_non_null(v) {
                    non_null_mask |= 1u64 << i;
                }
                if (cha_verified_override && i == 0)
                    || emit.barrier_elision.is_cha_verified(v)
                    || (cha_epoch && emit.barrier_elision.is_preexisting(v))
                {
                    cha_verified_mask |= 1u64 << i;
                }
            }
        }
        emit.bundled_call_sites
            .push((wasm_func_idx, non_null_mask, cha_verified_mask, cha_epoch));
    }
    let func_ref = if let Some(&cached) = emit.bundled_func_refs.get(&wasm_func_idx) {
        cached
    } else {
        let sig_ref = if use_native_abi {
            let mut sig = Signature::new(emit.isa.default_call_conv());
            sig.params.push(AbiParam::new(emit.ptr_type));
            for &(st, _) in typed_args {
                let ty = match st {
                    StackType::Reference => emit.ptr_type,
                    StackType::Primitive(t) => t,
                };
                sig.params.push(AbiParam::new(ty));
            }
            match ret_kind {
                FastValueKind::Void => {}
                FastValueKind::Int => sig.returns.push(AbiParam::new(types::I32)),
                FastValueKind::Long => sig.returns.push(AbiParam::new(types::I64)),
                FastValueKind::Float => sig.returns.push(AbiParam::new(types::F32)),
                FastValueKind::Double => sig.returns.push(AbiParam::new(types::F64)),
                FastValueKind::Object => sig.returns.push(AbiParam::new(emit.ptr_type)),
            }
            builder.import_signature(sig)
        } else if typed_args.len() <= MAX_REG_ARGS {
            *emit
                .direct_sigs
                .get(typed_args.len())
                .ok_or_else(|| InternalError("invalid register arity".to_owned()))?
        } else {
            emit.direct_sigs[MAX_REG_ARGS + 1]
        };
        let user_name_ref = builder
            .func
            .declare_imported_user_function(UserExternalName {
                namespace: crate::fast::wasm_backend::lower::BUNDLED_FUNC_NAMESPACE,
                index: wasm_func_idx,
            });
        let fref = builder.func.import_function(ExtFuncData {
            name: ExternalName::user(user_name_ref),
            signature: sig_ref,
            colocated: true,
            patchable: false,
        });
        emit.bundled_func_refs.insert(wasm_func_idx, fref);
        fref
    };
    let ret = if use_native_abi {
        let mut call_args = Vec::with_capacity(typed_args.len() + 1);
        call_args.push(emit.ctx_ptr);
        for &(_, v) in typed_args {
            call_args.push(v);
        }
        let call = builder.ins().call(func_ref, &call_args);
        if ret_kind == FastValueKind::Void {
            None
        } else {
            Some(builder.inst_results(call)[0])
        }
    } else {
        let raw_args: Vec<Value> = typed_args
            .iter()
            .map(|&(st, v)| {
                let vk = match st {
                    StackType::Reference => FastValueKind::Object,
                    StackType::Primitive(t) if t == types::I64 => FastValueKind::Long,
                    StackType::Primitive(t) if t == types::F32 => FastValueKind::Float,
                    StackType::Primitive(t) if t == types::F64 => FastValueKind::Double,
                    StackType::Primitive(_) => FastValueKind::Int,
                };
                encode_stack_value_to_u64(builder, vk, v)
            })
            .collect();
        let raw_ret = if raw_args.len() <= MAX_REG_ARGS {
            let mut call_args = Vec::with_capacity(raw_args.len() + 1);
            call_args.push(emit.ctx_ptr);
            call_args.extend_from_slice(&raw_args);
            let call = builder.ins().call(func_ref, &call_args);
            builder.inst_results(call)[0]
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
            let call = builder.ins().call(func_ref, &[emit.ctx_ptr, args_ptr]);
            builder.inst_results(call)[0]
        };
        decode_raw_i64_to_native(builder, ret_kind, emit.ptr_type, raw_ret)
    };
    emit.shadow.unlink_for_call(builder, leaf_state);
    if check_pending_exc || fast_leaf_idx.is_some() {
        emit.emit_pending_exception_check(builder, bci);
    }
    if let Some(v) = ret {
        builder.ins().jump(done_block, &[BlockArg::Value(v)]);
    } else {
        builder.ins().jump(done_block, &[]);
    }
    Ok(())
}
