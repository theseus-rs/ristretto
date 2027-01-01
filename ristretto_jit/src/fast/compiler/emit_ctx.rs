//! Per-scope Cranelift IR emission context ([`EmitCtx`]) shared across instruction emitters.

use super::dispatch::encode_stack_value_to_u64;
use super::ea;
use super::pipeline::BytecodeAnalysis;
use super::{
    ActiveDeoptParent, BarrierElisionState, FastHelpers, IcCursors, ImmutableFacts, IndyPlanEntry,
    InlinePlanEntry, InlineProvider, PendingExceptionDispatch, ShadowState, SharedThrowBlocks,
    TailCallTarget, ThrowPolicy, VirtualObject, VobjRefFact, emit_seqcst_store, ptr_to_i64,
};
use crate::Error::InternalError;
use crate::Result;
use crate::fast::abi::{
    AbiLayout, DeoptFrameDesc, DeoptReason, DeoptSite, FastIcTable, FastJitContext, FastValueKind,
    FlatHeapAbi, MAX_REG_ARGS, header_bits,
};
use crate::fast::wasm_backend::CompileTarget;
use crate::local_variables::LocalVariables;
use ahash::{AHashMap, AHashSet};
use cranelift::codegen::ir::{
    AtomicRmwOp, BlockArg, FuncRef, MemFlagsData, SigRef, StackSlot, StackSlotData, StackSlotKind,
};
use cranelift::prelude::*;
use ristretto_classfile::attributes::ExceptionTableEntry;
use ristretto_classfile::{BaseType, ConstantPool};
use std::sync::atomic::Ordering;

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent per-function codegen flags carried through IR lowering"
)]
pub(super) struct EmitCtx<'a> {
    pub(super) isa: CompileTarget<'a>,
    pub(super) ptr_type: Type,
    pub(super) abi: AbiLayout,
    pub(super) heap: FlatHeapAbi,
    pub(super) constant_pool: &'a ConstantPool<'a>,
    pub(super) exception_table: &'a [ExceptionTableEntry],
    pub(super) helpers: &'a FastHelpers,
    pub(super) shadow: &'a ShadowState,
    pub(super) ctx_ptr: Value,
    pub(super) class_ptr: Value,
    pub(super) method_ptr: Value,
    pub(super) declaring_class_ptr: usize,
    pub(super) declaring_method_ptr: usize,
    pub(super) ic_table_ptr: Value,
    pub(super) safepoint_flag_ptr: Option<Value>,
    pub(super) native_sp_countdown: Option<(Variable, i64)>,
    pub(super) wasm_coop_chunk: Option<(Variable, Variable)>,
    pub(super) satb_active_ptr: Option<Value>,
    pub(super) card_table_bias: Option<Value>,
    pub(super) arena_base: Option<Value>,
    pub(super) arena_len: Option<Value>,
    pub(super) has_calls: bool,
    pub(super) has_allocs: bool,
    pub(super) has_hot_allocs: bool,
    pub(super) has_monitors: bool,
    /// Original receiver object locked by an instance `ACC_SYNCHRONIZED` entry prologue (kept alive
    /// across `CoopYield` / deopt snapshots even after bytecode's last read of local slot 0).
    pub(super) sync_monitor_obj: Option<Value>,
    pub(super) max_locals: usize,
    pub(super) param_slots: Vec<(usize, crate::control_flow_graph::StackType)>,
    pub(super) deopt_local_types: AHashMap<usize, Vec<(u16, FastValueKind)>>,
    pub(super) tail_call: Option<TailCallTarget>,
    pub(super) block_terminated_override: bool,
    pub(super) rce_elided_bcis: AHashSet<usize>,
    pub(super) epilogue_block: Block,
    pub(super) epilogue_no_unlock_block: Block,
    pub(super) return_block: Block,
    pub(super) return_emitted: bool,
    pub(super) call_args_slot: Option<StackSlot>,
    pub(super) deopt_vals_slot: &'a mut Option<StackSlot>,
    pub(super) direct_sigs: [SigRef; MAX_REG_ARGS + 2],
    /// Direct intra-function `FuncRef` for finalized native recursive self-calls (`call rel32`),
    /// bypassing `CallIc` atomic loads and indirect jumps.
    pub(super) self_call_ref: Option<FuncRef>,
    pub(super) bundled_func_refs: &'a mut AHashMap<u32, FuncRef>,
    /// Optional map from bundled callee index (`1..=N`) to `(fast_leaf_idx, return_kind)` for
    /// derived pure fast-leaf companion functions (`H_fast`) executed without shadow-frame linking.
    pub(super) fast_leaf_map: Option<&'a AHashMap<u32, (u32, FastValueKind)>>,
    /// Recorded `(wasm_func_idx, non_null_arg_mask, cha_verified_arg_mask, cha_epoch_verified)`
    /// for every emitted intra-module `BundledCall` (`wasm_func_idx >= 1`), used to soundly
    /// propagate inter-procedural non-null parameter facts, preexisting CHA-verified receivers,
    /// and verified CHA epochs into private bundled callees.
    pub(super) bundled_call_sites: &'a mut Vec<(u32, u64, u64, bool)>,
    pub(super) pending_dispatches: &'a mut Vec<PendingExceptionDispatch>,
    pub(super) shared_dispatch_blocks: AHashMap<Vec<usize>, Block>,
    pub(super) direct_npe_handlers: AHashMap<usize, Block>,
    pub(super) direct_aioobe_handlers: AHashMap<usize, Block>,
    pub(super) outer_direct_npe: Option<Block>,
    pub(super) outer_direct_aioobe: Option<Block>,
    /// Bitmask of JVM builtin exceptions (`1<<0` = NPE, `1<<1` = AIOOBE, `1<<2` = Arithmetic)
    /// potentially caught by an enclosing inline caller's exception handlers.
    pub(super) outer_caught_builtins: u8,
    /// Shared out-of-loop throw blocks owned by the nearest enclosing `LazyDispatch` call site
    /// (`try/catch` or `try/finally`) on `wasm32`, so hundreds of inlined null/bounds/arith checks
    /// share a single out-of-loop spill+throw block jumping into `local_lazy_dispatch`.
    pub(super) lazy_shared_throws: Option<&'a SharedThrowBlocks>,
    /// Bitmask of builtin exceptions potentially caught by an intermediate scope between the
    /// `lazy_shared_throws` owner and the current scope.
    pub(super) lazy_caught_builtins: u8,
    pub(super) throw_policy: ThrowPolicy<'a>,
    pub(super) ic_table: &'a FastIcTable,
    /// Pinned address of the shared CHA validity flag (`1` = valid, `0` = invalidated). For
    /// intra-module Wasm bundles, every bundled callee shares the root `FastIcTable::cha_valid`
    /// flag (invalidated atomically with all bundled sub-tables by `reset_calls()`), keeping CHA
    /// checks on a single L1D cache line and enabling inter-procedural `cha_verified` propagation.
    pub(super) cha_valid_ptr: usize,
    pub(super) method_kind_flags: i32,
    /// `true` when compiling `<init>` or any method inlined inside `<init>`, preventing
    /// `readonly` / `immutable_fields` caching of `final` fields before construction completes.
    pub(super) in_init_method: bool,
    pub(super) emit_final_freeze: bool,
    pub(super) return_base_type: Option<BaseType>,
    pub(super) return_is_raw_i64: bool,
    pub(super) has_return_type: bool,
    pub(super) coop_yield_block: Option<(Block, bool)>,
    pub(super) scope_id: usize,
    /// Bytecode offset where execution enters this scope (`0` for normal/inlined, `osr_bci` for OSR).
    pub(super) entry_bci: usize,
    /// Whether the caller already switched `builder` to `blocks[&0]` before calling `emit_bytecode_loop`.
    pub(super) entry_block_switched: bool,
    pub(super) cursors: &'a mut IcCursors,
    pub(super) call_site_locations: &'a mut Vec<(usize, usize, u32)>,
    pub(super) deopt_sites: &'a mut Vec<DeoptSite>,
    pub(super) deopt_chain: &'a [ActiveDeoptParent],
    pub(super) inliner: &'a dyn InlineProvider,
    pub(super) inline_plan: &'a AHashMap<(usize, usize), InlinePlanEntry>,
    pub(super) indy_plan: &'a AHashMap<(usize, usize), IndyPlanEntry>,
    pub(super) scope_analyses: &'a AHashMap<usize, BytecodeAnalysis>,
    pub(super) ea_plan: &'a ea::EaPlan,
    pub(super) virtual_objs: &'a AHashMap<ea::AllocKey, VirtualObject>,
    pub(super) barrier_elision: BarrierElisionState,
    /// Intersected immutable exit facts captured across all normal return sites of this scope
    /// (propagated back to callers of inlined callees).
    pub(super) return_exit_facts: Option<ImmutableFacts>,
    /// Intersected reference properties of values returned via `areturn` in this scope.
    pub(super) return_val_fact: Option<VobjRefFact>,
    /// `true` while lowering an instruction inside a cold (`catch` or `athrow`-only) region so
    /// internal blocks are marked cold via `set_cold_block`.
    pub(super) in_cold_bytecode: bool,
    /// `true` while lowering an instruction inside an `athrow`-only error tail (`!reaches_return`)
    /// so calls/allocs/ICs emit compact slow-only paths without bloated inline caches.
    pub(super) in_throw_only_bytecode: bool,
    /// Sticky flag: `true` if the current scope or any enclosing scope is an ephemeral synthetic
    /// `MethodHandle`/`LambdaForm` thunk whose frames must never deoptimize into the interpreter.
    pub(super) in_synthetic_thunk: bool,
}

impl EmitCtx<'_> {
    /// Captures immutable exit facts at a normal return instruction (`return`/`*return`),
    /// intersecting across multiple return paths inside an inlined callee.
    pub(super) fn record_normal_return_facts(&mut self, ret_ref_val: Option<Value>) {
        if self.scope_id == 0 {
            return;
        }
        let snap = self.barrier_elision.snapshot_immutable();
        if let Some(existing) = &mut self.return_exit_facts {
            existing.intersect_with(&snap);
        } else {
            self.return_exit_facts = Some(snap);
        }
        if let Some(v) = ret_ref_val {
            let rf = self.barrier_elision.ref_fact_for_value(v);
            self.return_val_fact = Some(match self.return_val_fact {
                Some(prev) => prev.intersect(rf),
                None => rf,
            });
        }
    }

    pub(super) fn next_alloc_ic(&mut self, builder: &mut FunctionBuilder<'_>) -> Result<Value> {
        let ptr = self
            .ic_table
            .allocs
            .get(self.cursors.alloc)
            .ok_or_else(|| InternalError("alloc IC index overflow".to_owned()))?;
        self.cursors.alloc += 1;
        Ok(builder
            .ins()
            .iconst(self.ptr_type, std::ptr::from_ref(ptr) as usize as i64))
    }

    pub(super) fn next_field_ic(&mut self, builder: &mut FunctionBuilder<'_>) -> Result<Value> {
        let ptr = self
            .ic_table
            .fields
            .get(self.cursors.field)
            .ok_or_else(|| InternalError("field IC index overflow".to_owned()))?;
        self.cursors.field += 1;
        Ok(builder
            .ins()
            .iconst(self.ptr_type, std::ptr::from_ref(ptr) as usize as i64))
    }

    pub(super) fn next_static_ic(&mut self, builder: &mut FunctionBuilder<'_>) -> Result<Value> {
        let ptr = self
            .ic_table
            .statics
            .get(self.cursors.static_slot)
            .ok_or_else(|| InternalError("static IC index overflow".to_owned()))?;
        self.cursors.static_slot += 1;
        Ok(builder
            .ins()
            .iconst(self.ptr_type, std::ptr::from_ref(ptr) as usize as i64))
    }

    pub(super) fn next_type_check_ic(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
    ) -> Result<Value> {
        let ptr = self
            .ic_table
            .type_checks
            .get(self.cursors.type_check)
            .ok_or_else(|| InternalError("type-check IC index overflow".to_owned()))?;
        self.cursors.type_check += 1;
        Ok(builder
            .ins()
            .iconst(self.ptr_type, std::ptr::from_ref(ptr) as usize as i64))
    }

    pub(super) fn next_aastore_ic(&mut self, builder: &mut FunctionBuilder<'_>) -> Result<Value> {
        let ptr = self
            .ic_table
            .aastores
            .get(self.cursors.aastore)
            .ok_or_else(|| InternalError("aastore IC index overflow".to_owned()))?;
        self.cursors.aastore += 1;
        Ok(builder
            .ins()
            .iconst(self.ptr_type, std::ptr::from_ref(ptr) as usize as i64))
    }

    pub(super) fn next_ldc_ic(&mut self, builder: &mut FunctionBuilder<'_>) -> Result<Value> {
        let ptr = self
            .ic_table
            .ldcs
            .get(self.cursors.ldc)
            .ok_or_else(|| InternalError("ldc IC index overflow".to_owned()))?;
        self.cursors.ldc += 1;
        Ok(builder
            .ins()
            .iconst(self.ptr_type, std::ptr::from_ref(ptr) as usize as i64))
    }

    pub(super) fn next_call_ic_with_addr(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        initial_state: u32,
        bci: usize,
        guarded_miss: bool,
    ) -> Result<(Value, usize)> {
        let ptr = self
            .ic_table
            .calls
            .get(self.cursors.call)
            .ok_or_else(|| InternalError("call IC index overflow".to_owned()))?;
        ptr.state.store(initial_state, Ordering::Relaxed);
        if guarded_miss {
            ptr.mark_guarded_miss();
        }
        self.call_site_locations
            .push((self.scope_id, self.declaring_method_ptr, bci as u32));
        self.cursors.call += 1;
        let addr = std::ptr::from_ref(ptr) as usize;
        Ok((builder.ins().iconst(self.ptr_type, addr as i64), addr))
    }

    pub(super) fn next_call_ic(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        initial_state: u32,
        bci: usize,
        guarded_miss: bool,
    ) -> Result<Value> {
        Ok(self
            .next_call_ic_with_addr(builder, initial_state, bci, guarded_miss)?
            .0)
    }

    /// Consumes and resets `block_terminated_override` (set by tail self-call lowering).
    #[inline]
    pub(super) fn take_terminated(&mut self) -> bool {
        std::mem::take(&mut self.block_terminated_override)
    }

    /// Emits a cold Register-VM deoptimization trap (`DEOPT_TRAP`) serializing the active
    /// outer->inner frame chain (locals + operand stack) and transferring control to
    /// `epilogue_block` with the result returned by the Stage-3 Register VM.
    pub(super) fn emit_deopt_trap(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        cur_class_ptr: usize,
        cur_method_ptr: usize,
        cur_locals: &[(u16, FastValueKind, Value)],
        cur_stack: &[(FastValueKind, Value)],
        bci: usize,
        reason: DeoptReason,
        leaf_prev: Option<Value>,
    ) {
        let mut frames = Vec::with_capacity(self.deopt_chain.len() + 1);
        let mut flat_vals: Vec<Value> = Vec::new();
        let mut zero_i64: Option<Value> = None;
        for parent in self.deopt_chain {
            let mut local_descs = Vec::with_capacity(parent.locals.len());
            for &(idx, kind, opt_v) in &parent.locals {
                local_descs.push((idx, kind));
                let encoded = match opt_v {
                    Some(raw_v) => encode_stack_value_to_u64(builder, kind, raw_v),
                    None => *zero_i64.get_or_insert_with(|| builder.ins().iconst(types::I64, 0)),
                };
                flat_vals.push(encoded);
            }
            let mut stack_descs = Vec::with_capacity(parent.stack.len());
            for &(kind, raw_v) in &parent.stack {
                stack_descs.push(kind);
                flat_vals.push(encode_stack_value_to_u64(builder, kind, raw_v));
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
        let mut cur_local_descs = Vec::with_capacity(cur_locals.len());
        for &(idx, kind, v) in cur_locals {
            cur_local_descs.push((idx, kind));
            flat_vals.push(v);
        }
        let mut cur_stack_descs = Vec::with_capacity(cur_stack.len());
        for &(kind, v) in cur_stack {
            cur_stack_descs.push(kind);
            flat_vals.push(v);
        }
        frames.push(DeoptFrameDesc {
            class_ptr: cur_class_ptr,
            method_ptr: cur_method_ptr,
            bci: bci as u32,
            locals: cur_local_descs.into_boxed_slice(),
            stack: cur_stack_descs.into_boxed_slice(),
            has_return_type: self.has_return_type,
        });
        let site_id = self.deopt_sites.len() as i64;
        self.deopt_sites.push(DeoptSite {
            frames: frames.into_boxed_slice(),
            reason,
        });

        let ptr_type = builder.func.dfg.value_type(self.ctx_ptr);
        let vals_ptr = if flat_vals.is_empty() {
            builder.ins().iconst(ptr_type, 0)
        } else {
            let need_bytes = (flat_vals.len() * 8) as u32;
            let slot = if let Some(existing) = *self.deopt_vals_slot {
                let data = &mut builder.func.sized_stack_slots[existing];
                if data.size < need_bytes {
                    data.size = need_bytes;
                }
                existing
            } else {
                let fresh = builder.create_sized_stack_slot(StackSlotData::new(
                    StackSlotKind::ExplicitSlot,
                    need_bytes,
                    3,
                ));
                *self.deopt_vals_slot = Some(fresh);
                fresh
            };
            for (i, &val) in flat_vals.iter().enumerate() {
                builder
                    .ins()
                    .stack_store(ptr_type, val, slot, (i * 8) as i32);
            }
            builder.ins().stack_addr(ptr_type, slot, 0)
        };
        let desc_addr = self
            .ic_table
            .alloc_deopt_trap_site(crate::fast::abi::DeoptTrapSite {
                site_id: site_id as i32,
                nvals: flat_vals.len() as i32,
                ic_table_ptr: std::ptr::from_ref(self.ic_table) as usize,
            });
        let desc_ptr = builder.ins().iconst(ptr_type, desc_addr as i64);
        let call = builder
            .ins()
            .call(self.helpers.deopt_trap, &[self.ctx_ptr, desc_ptr, vals_ptr]);
        let ret = builder.inst_results(call)[0];
        self.shadow.unlink_if_leaf(builder, leaf_prev);
        let exit_blk = if reason == DeoptReason::CoopYield {
            self.epilogue_no_unlock_block
        } else {
            self.epilogue_block
        };
        builder.ins().jump(exit_blk, &[BlockArg::Value(ret)]);
    }

    /// Captures raw (un-encoded) live local SSA values at `resume_bci` without emitting any
    /// conversion or constant instructions on the hot path. Encoding is deferred into cold
    /// `emit_deopt_trap` blocks.
    pub(super) fn snapshot_deopt_locals_raw(
        &self,
        builder: &mut FunctionBuilder<'_>,
        locals: &LocalVariables,
        resume_bci: usize,
        fallback_bci: usize,
    ) -> Vec<(u16, FastValueKind, Option<Value>)> {
        let Some(slot_kinds) = self
            .deopt_local_types
            .get(&resume_bci)
            .or_else(|| self.deopt_local_types.get(&fallback_bci))
        else {
            return self.sync_monitor_obj.map_or_else(Vec::new, |mon| {
                vec![(u16::MAX, FastValueKind::Object, Some(mon))]
            });
        };
        let live_refs: AHashSet<usize> = self
            .shadow
            .liveness
            .at(resume_bci)
            .or_else(|_| self.shadow.liveness.at(fallback_bci))
            .map_or_else(|_| AHashSet::default(), Iterator::collect);
        let mut raw_locals =
            Vec::with_capacity(slot_kinds.len() + usize::from(self.sync_monitor_obj.is_some()));
        let mut saved_sync_monitor = false;
        for &(slot, slot_kind) in slot_kinds {
            let val = if slot == 0
                && slot_kind == FastValueKind::Object
                && !live_refs.contains(&0)
                && let Some(mon) = self.sync_monitor_obj
            {
                // Preserve the original `ACC_SYNCHRONIZED` receiver in dead slot 0 so cooperative
                // resume re-attaches `sync_monitor` instead of leaking the monitor lock.
                saved_sync_monitor = true;
                Some(mon)
            } else if slot_kind == FastValueKind::Object && !live_refs.contains(&usize::from(slot))
            {
                None
            } else {
                locals.get_by_kind(builder, usize::from(slot), slot_kind)
            };
            raw_locals.push((slot, slot_kind, val));
        }
        if !saved_sync_monitor && let Some(mon) = self.sync_monitor_obj {
            raw_locals.push((u16::MAX, FastValueKind::Object, Some(mon)));
        }
        raw_locals
    }

    /// Captures all live locals at `resume_bci` (zeroing dead reference slots) for cooperative
    /// continuation or deoptimization frame reconstruction.
    pub(super) fn snapshot_deopt_locals(
        &self,
        builder: &mut FunctionBuilder<'_>,
        locals: &LocalVariables,
        resume_bci: usize,
        fallback_bci: usize,
    ) -> Vec<(u16, FastValueKind, Value)> {
        let Some(slot_kinds) = self
            .deopt_local_types
            .get(&resume_bci)
            .or_else(|| self.deopt_local_types.get(&fallback_bci))
        else {
            return self.sync_monitor_obj.map_or_else(Vec::new, |mon| {
                vec![(
                    u16::MAX,
                    FastValueKind::Object,
                    encode_stack_value_to_u64(builder, FastValueKind::Object, mon),
                )]
            });
        };
        let live_refs: AHashSet<usize> = self
            .shadow
            .liveness
            .at(resume_bci)
            .or_else(|_| self.shadow.liveness.at(fallback_bci))
            .map_or_else(|_| AHashSet::default(), Iterator::collect);
        let zero_i64 = builder.ins().iconst(types::I64, 0);
        let mut encoded_locals =
            Vec::with_capacity(slot_kinds.len() + usize::from(self.sync_monitor_obj.is_some()));
        let mut saved_sync_monitor = false;
        for &(slot, slot_kind) in slot_kinds {
            let encoded = if slot == 0
                && slot_kind == FastValueKind::Object
                && !live_refs.contains(&0)
                && let Some(mon) = self.sync_monitor_obj
            {
                saved_sync_monitor = true;
                encode_stack_value_to_u64(builder, FastValueKind::Object, mon)
            } else if slot_kind == FastValueKind::Object && !live_refs.contains(&usize::from(slot))
            {
                zero_i64
            } else if let Some(val) = locals.get_by_kind(builder, usize::from(slot), slot_kind) {
                encode_stack_value_to_u64(builder, slot_kind, val)
            } else {
                zero_i64
            };
            encoded_locals.push((slot, slot_kind, encoded));
        }
        if !saved_sync_monitor && let Some(mon) = self.sync_monitor_obj {
            encoded_locals.push((
                u16::MAX,
                FastValueKind::Object,
                encode_stack_value_to_u64(builder, FastValueKind::Object, mon),
            ));
        }
        encoded_locals
    }

    /// Opens a shared cooperative-yield capture target block for multi-path instructions (such as
    /// `CallIc` or `IndyIc` dispatch) on `wasm32`. No-op on native 64-bit targets.
    pub(super) fn begin_coop_site(&mut self, builder: &mut FunctionBuilder<'_>) {
        if self.abi.is_wasm32 {
            let blk = builder.create_block();
            builder.set_cold_block(blk);
            self.coop_yield_block = Some((blk, false));
        }
    }

    /// Emits the deferred cooperative-yield capture block opened by [`Self::begin_coop_site`]
    /// using the post-pop, pre-push `stack` state at `bci`.
    pub(super) fn finish_coop_site(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        locals: &LocalVariables,
        stack: &crate::operand_stack::OperandStack,
        bci: usize,
    ) {
        let Some((coop_blk, used)) = self.coop_yield_block.take() else {
            return;
        };
        builder.seal_block(coop_blk);
        if !used {
            return;
        }
        builder.switch_to_block(coop_blk);
        let encoded_locals = self.snapshot_deopt_locals(builder, locals, bci, bci);
        let encoded_stack: Vec<(FastValueKind, Value)> = stack
            .snapshot_typed(builder)
            .into_iter()
            .map(|(sk, sv)| (sk, encode_stack_value_to_u64(builder, sk, sv)))
            .collect();
        self.emit_deopt_trap(
            builder,
            self.declaring_class_ptr,
            self.declaring_method_ptr,
            &encoded_locals,
            &encoded_stack,
            bci,
            DeoptReason::CoopYield,
            None,
        );
    }

    /// Emits a cooperative-yield capture right at a `wasm32` backedge safepoint (`target_pc`) when
    /// `ctx.pending_exception != 0`.
    pub(super) fn emit_coop_backedge_capture(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        locals: &LocalVariables,
        stack_snapshot: &[(FastValueKind, Value)],
        target_pc: usize,
    ) {
        let pend = builder.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            self.ctx_ptr,
            self.abi.ctx_pending_exception,
        );
        let is_coop = builder.ins().icmp_imm_u(
            IntCC::Equal,
            pend,
            i64::try_from(FastJitContext::COOP_YIELD_SENTINEL).unwrap_or(2),
        );
        let coop_blk = builder.create_block();
        let host_blk = builder.create_block();
        builder.set_cold_block(coop_blk);
        builder.set_cold_block(host_blk);
        builder.ins().brif(is_coop, coop_blk, &[], host_blk, &[]);
        builder.seal_block(coop_blk);
        builder.seal_block(host_blk);

        builder.switch_to_block(coop_blk);
        let encoded_locals = self.snapshot_deopt_locals(builder, locals, target_pc, target_pc);
        self.emit_deopt_trap(
            builder,
            self.declaring_class_ptr,
            self.declaring_method_ptr,
            &encoded_locals,
            stack_snapshot,
            target_pc,
            DeoptReason::CoopYield,
            None,
        );

        builder.switch_to_block(host_blk);
        let zero = builder.ins().iconst(types::I64, 0);
        builder
            .ins()
            .jump(self.epilogue_block, &[BlockArg::Value(zero)]);
    }

    pub(super) fn next_indy_ic(&mut self, builder: &mut FunctionBuilder<'_>) -> Result<Value> {
        let ptr = self
            .ic_table
            .indys
            .get(self.cursors.indy)
            .ok_or_else(|| InternalError("indy IC index overflow".to_owned()))?;
        self.cursors.indy += 1;
        Ok(builder
            .ins()
            .iconst(self.ptr_type, std::ptr::from_ref(ptr) as usize as i64))
    }

    pub(super) fn throw_target(&mut self, builder: &mut FunctionBuilder<'_>, bci: usize) -> Block {
        match &mut self.throw_policy {
            ThrowPolicy::Local { fallback } => {
                let pc_u16 = u16::try_from(bci).unwrap_or(u16::MAX);
                let matching: Vec<usize> = self
                    .exception_table
                    .iter()
                    .enumerate()
                    .filter_map(|(i, e)| e.range_pc.contains(&pc_u16).then_some(i))
                    .collect();
                if !matching.is_empty() {
                    if let Some(&existing) = self.shared_dispatch_blocks.get(&matching) {
                        return existing;
                    }
                    let dispatch = builder.create_block();
                    self.shared_dispatch_blocks
                        .insert(matching.clone(), dispatch);
                    self.pending_dispatches.push(PendingExceptionDispatch {
                        dispatch_block: dispatch,
                        bci,
                        matching_entries: Some(matching),
                        lazy_npe: None,
                        lazy_aioobe: None,
                        lazy_arith: None,
                    });
                    dispatch
                } else if let Some(slot) = fallback {
                    *slot.get_or_insert_with(|| builder.create_block())
                } else {
                    self.epilogue_block
                }
            }
            ThrowPolicy::DirectEpilogue => self.epilogue_block,
            ThrowPolicy::LazyDispatch(slot) => *slot.get_or_insert_with(|| builder.create_block()),
        }
    }

    /// Returns a direct dead-exception handler block for a local `NullPointerException` at `bci`
    /// (zero FFI calls, zero shadow-frame spills) when provably caught with an unused exception ref.
    pub(super) fn direct_npe_handler(&self, bci: usize) -> Option<Block> {
        if let Some(&blk) = self.direct_npe_handlers.get(&bci) {
            return Some(blk);
        }
        let pc_u16 = u16::try_from(bci).unwrap_or(u16::MAX);
        if !self
            .exception_table
            .iter()
            .any(|e| e.range_pc.contains(&pc_u16))
        {
            return self.outer_direct_npe;
        }
        None
    }

    /// Returns a direct dead-exception handler block for a local `ArrayIndexOutOfBoundsException`
    /// at `bci` (zero FFI calls, zero shadow-frame spills) when provably caught with an unused ref.
    pub(super) fn direct_aioobe_handler(&self, bci: usize) -> Option<Block> {
        if let Some(&blk) = self.direct_aioobe_handlers.get(&bci) {
            return Some(blk);
        }
        let pc_u16 = u16::try_from(bci).unwrap_or(u16::MAX);
        if self.exception_table.is_empty() {
            return self.outer_direct_aioobe;
        }
        // Even if this scope catches unrelated exceptions (e.g. `NullPointerException` in
        // `LazyCodeBlockMemory`), an `AIOOBE` still propagates directly to the outer handler if no
        // local covering entry can match `ArrayIndexOutOfBoundsException`.
        let local_may_catch = self.exception_table.iter().any(|e| {
            if !e.range_pc.contains(&pc_u16) {
                return false;
            }
            if e.catch_type == 0 {
                return true;
            }
            let Ok(name) = self.constant_pool.try_get_class(e.catch_type) else {
                return true;
            };
            !matches!(
                name.as_bytes(),
                b"java/lang/NullPointerException"
                    | b"java/lang/ArithmeticException"
                    | b"java/lang/ClassCastException"
                    | b"java/lang/IllegalArgumentException"
                    | b"java/lang/IllegalStateException"
            )
        });
        if !local_may_catch {
            return self.outer_direct_aioobe;
        }
        None
    }

    /// Returns a bitmask of builtin JVM exceptions (`1<<0` = NPE, `1<<1` = AIOOBE, `1<<2` = Arith)
    /// potentially caught by any handler in `self.exception_table` covering `bci`.
    pub(super) fn local_caught_builtins_at(&self, bci: usize) -> u8 {
        if self.exception_table.is_empty() {
            return 0;
        }
        let pc_u16 = u16::try_from(bci).unwrap_or(u16::MAX);
        let mut mask = 0u8;
        for e in self.exception_table {
            if !e.range_pc.contains(&pc_u16) {
                continue;
            }
            if e.catch_type == 0 {
                return 0b111;
            }
            let Ok(name) = self.constant_pool.try_get_class(e.catch_type) else {
                return 0b111;
            };
            match name.as_bytes() {
                b"java/lang/Object"
                | b"java/lang/Throwable"
                | b"java/lang/Exception"
                | b"java/lang/RuntimeException" => return 0b111,
                b"java/lang/NullPointerException" => mask |= 1 << 0,
                b"java/lang/ArrayIndexOutOfBoundsException"
                | b"java/lang/IndexOutOfBoundsException" => mask |= 1 << 1,
                b"java/lang/ArithmeticException" => mask |= 1 << 2,
                _ => {}
            }
        }
        mask
    }

    pub(super) fn throws_uncaught_builtin_to_epilogue(
        &self,
        bci: usize,
        builtin_class: &[u8],
    ) -> bool {
        let bit = match builtin_class {
            b"java/lang/NullPointerException" => 1 << 0,
            b"java/lang/ArrayIndexOutOfBoundsException" => 1 << 1,
            b"java/lang/ArithmeticException" => 1 << 2,
            _ => return false,
        };
        (self.outer_caught_builtins & bit) == 0 && (self.local_caught_builtins_at(bci) & bit) == 0
    }

    /// Returns a shared out-of-loop `throw_npe` block on `wasm32` when `!has_monitors` and either
    /// NPE unwinds directly to `epilogue_block` or directly to the enclosing `LazyDispatch`.
    pub(super) fn shared_npe_block(
        &self,
        builder: &mut FunctionBuilder<'_>,
        bci: usize,
    ) -> Option<Block> {
        if !self.abi.is_wasm32 || self.has_monitors {
            return None;
        }
        let target_throws =
            if self.throws_uncaught_builtin_to_epilogue(bci, b"java/lang/NullPointerException") {
                &*self.shadow.shared_throws
            } else if (self.lazy_caught_builtins & (1 << 0)) == 0
                && (self.local_caught_builtins_at(bci) & (1 << 0)) == 0
                && let Some(lazy) = self.lazy_shared_throws
            {
                lazy
            } else {
                return None;
            };
        let blk = target_throws.npe.get().unwrap_or_else(|| {
            let blk = builder.create_block();
            builder.set_cold_block(blk);
            target_throws.npe.set(Some(blk));
            blk
        });
        Some(blk)
    }

    /// Returns a shared out-of-loop `throw_aioobe(idx, len)` block on `wasm32`.
    pub(super) fn shared_aioobe_block(
        &self,
        builder: &mut FunctionBuilder<'_>,
        bci: usize,
    ) -> Option<Block> {
        if !self.abi.is_wasm32 || self.has_monitors {
            return None;
        }
        let target_throws = if self
            .throws_uncaught_builtin_to_epilogue(bci, b"java/lang/ArrayIndexOutOfBoundsException")
        {
            &*self.shadow.shared_throws
        } else if (self.lazy_caught_builtins & (1 << 1)) == 0
            && (self.local_caught_builtins_at(bci) & (1 << 1)) == 0
            && let Some(lazy) = self.lazy_shared_throws
        {
            lazy
        } else {
            return None;
        };
        let blk = target_throws.aioobe.get().unwrap_or_else(|| {
            let blk = builder.create_block();
            builder.set_cold_block(blk);
            builder.append_block_param(blk, types::I32);
            builder.append_block_param(blk, types::I32);
            target_throws.aioobe.set(Some(blk));
            blk
        });
        Some(blk)
    }

    /// Returns a shared out-of-loop `throw_arith` block on `wasm32`.
    pub(super) fn shared_arith_block(
        &self,
        builder: &mut FunctionBuilder<'_>,
        bci: usize,
    ) -> Option<Block> {
        if !self.abi.is_wasm32 || self.has_monitors {
            return None;
        }
        let target_throws =
            if self.throws_uncaught_builtin_to_epilogue(bci, b"java/lang/ArithmeticException") {
                &*self.shadow.shared_throws
            } else if (self.lazy_caught_builtins & (1 << 2)) == 0
                && (self.local_caught_builtins_at(bci) & (1 << 2)) == 0
                && let Some(lazy) = self.lazy_shared_throws
            {
                lazy
            } else {
                return None;
            };
        let blk = target_throws.arith.get().unwrap_or_else(|| {
            let blk = builder.create_block();
            builder.set_cold_block(blk);
            target_throws.arith.set(Some(blk));
            blk
        });
        Some(blk)
    }

    pub(super) fn jump_to_throw(&mut self, builder: &mut FunctionBuilder<'_>, bci: usize) {
        let target = self.throw_target(builder, bci);
        if target == self.epilogue_block {
            let zero = builder.ins().iconst(types::I64, 0);
            builder.ins().jump(target, &[BlockArg::Value(zero)]);
        } else {
            builder.ins().jump(target, &[]);
        }
    }

    pub(super) fn spill_and_link_for_call(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        locals: &LocalVariables,
        stack_refs: &[Value],
        extra_refs: &[Value],
        bci: usize,
    ) -> Result<Option<(Value, Value)>> {
        let overflow_target = self.throw_target(builder, bci);
        let is_epilogue = overflow_target == self.epilogue_block;
        self.shadow.spill_and_link_for_call(
            builder,
            locals,
            stack_refs,
            extra_refs,
            bci,
            self.helpers.throw_stack_overflow,
            overflow_target,
            is_epilogue,
        )
    }

    pub(super) fn emit_pending_exception_check(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        bci: usize,
    ) {
        let exc = builder.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            self.ctx_ptr,
            self.abi.ctx_pending_exception,
        );
        let cont = builder.create_block();
        if self.in_cold_bytecode {
            builder.set_cold_block(cont);
        }
        if let Some((coop_blk, ref mut used)) = self.coop_yield_block {
            *used = true;
            let exc_check = builder.create_block();
            builder.set_cold_block(exc_check);
            builder.ins().brif(exc, exc_check, &[], cont, &[]);
            builder.seal_block(exc_check);
            builder.switch_to_block(exc_check);
            let is_coop = builder.ins().icmp_imm_u(
                IntCC::Equal,
                exc,
                i64::try_from(FastJitContext::COOP_YIELD_SENTINEL).unwrap_or(2),
            );
            let target = self.throw_target(builder, bci);
            if target == self.epilogue_block {
                let zero = builder.ins().iconst(types::I64, 0);
                builder
                    .ins()
                    .brif(is_coop, coop_blk, &[], target, &[BlockArg::Value(zero)]);
            } else {
                builder.ins().brif(is_coop, coop_blk, &[], target, &[]);
            }
        } else {
            let target = self.throw_target(builder, bci);
            if target == self.epilogue_block {
                let zero = builder.ins().iconst(types::I64, 0);
                builder
                    .ins()
                    .brif(exc, target, &[BlockArg::Value(zero)], cont, &[]);
            } else {
                builder.ins().brif(exc, target, &[], cont, &[]);
            }
        }
        builder.seal_block(cont);
        builder.switch_to_block(cont);
    }

    /// Emits a pending-exception check with inline cooperative-yield continuation capture on
    /// `wasm32` (for single-site helpers like `getfield_slow`/`alloc_object_slow`/`monitorenter`).
    /// On native 64-bit targets this is identical to [`Self::emit_pending_exception_check`].
    pub(super) fn emit_pending_exception_check_coop(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        locals: &LocalVariables,
        stack: &crate::operand_stack::OperandStack,
        bci: usize,
    ) {
        if !self.abi.is_wasm32 {
            self.emit_pending_exception_check(builder, bci);
            return;
        }
        let exc = builder.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            self.ctx_ptr,
            self.abi.ctx_pending_exception,
        );
        let cont = builder.create_block();
        if self.in_cold_bytecode {
            builder.set_cold_block(cont);
        }
        let exc_check = builder.create_block();
        let coop_blk = builder.create_block();
        builder.set_cold_block(exc_check);
        builder.set_cold_block(coop_blk);
        builder.ins().brif(exc, exc_check, &[], cont, &[]);
        builder.seal_block(exc_check);

        builder.switch_to_block(exc_check);
        let is_coop = builder.ins().icmp_imm_u(
            IntCC::Equal,
            exc,
            i64::try_from(FastJitContext::COOP_YIELD_SENTINEL).unwrap_or(2),
        );
        let target = self.throw_target(builder, bci);
        if target == self.epilogue_block {
            let zero = builder.ins().iconst(types::I64, 0);
            builder
                .ins()
                .brif(is_coop, coop_blk, &[], target, &[BlockArg::Value(zero)]);
        } else {
            builder.ins().brif(is_coop, coop_blk, &[], target, &[]);
        }
        builder.seal_block(coop_blk);

        builder.switch_to_block(coop_blk);
        let encoded_locals = self.snapshot_deopt_locals(builder, locals, bci, bci);
        let encoded_stack: Vec<(FastValueKind, Value)> = stack
            .snapshot_typed(builder)
            .into_iter()
            .map(|(sk, sv)| (sk, encode_stack_value_to_u64(builder, sk, sv)))
            .collect();
        self.emit_deopt_trap(
            builder,
            self.declaring_class_ptr,
            self.declaring_method_ptr,
            &encoded_locals,
            &encoded_stack,
            bci,
            DeoptReason::CoopYield,
            None,
        );

        builder.seal_block(cont);
        builder.switch_to_block(cont);
    }

    /// Emits a cold null check on `obj`; on null, spills shadow roots, calls `throw_npe`, and
    /// dispatches to exception handler / epilogue. Elided when `obj` is provably non-null.
    pub(super) fn emit_null_check(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        locals: &LocalVariables,
        stack_refs: &[Value],
        obj: Value,
        bci: usize,
    ) -> Result<()> {
        if self.barrier_elision.is_known_non_null(obj) {
            return Ok(());
        }
        if let Some(handler_blk) = self.direct_npe_handler(bci) {
            let ok_block = builder.create_block();
            if self.in_cold_bytecode {
                builder.set_cold_block(ok_block);
            }
            let null_exc = builder.ins().iconst(self.ptr_type, 0);
            builder.ins().brif(
                obj,
                ok_block,
                &[],
                handler_blk,
                &[BlockArg::Value(null_exc)],
            );
            builder.seal_block(ok_block);
            builder.switch_to_block(ok_block);
            return Ok(());
        }
        if let Some(shared) = self.shared_npe_block(builder, bci) {
            let ok_block = builder.create_block();
            if self.in_cold_bytecode {
                builder.set_cold_block(ok_block);
            }
            builder.ins().brif(obj, ok_block, &[], shared, &[]);
            builder.seal_block(ok_block);
            builder.switch_to_block(ok_block);
            return Ok(());
        }
        let ok_block = builder.create_block();
        let null_block = builder.create_block();
        if self.in_cold_bytecode {
            builder.set_cold_block(ok_block);
        }
        builder.set_cold_block(null_block);
        builder.ins().brif(obj, ok_block, &[], null_block, &[]);
        builder.seal_block(ok_block);
        builder.seal_block(null_block);
        builder.switch_to_block(null_block);
        let leaf_prev = self
            .shadow
            .spill_and_link(builder, locals, stack_refs, &[], bci)?;
        let bci_v = builder
            .ins()
            .iconst(types::I32, if self.abi.is_wasm32 { 0 } else { bci as i64 });
        builder
            .ins()
            .call(self.helpers.throw_npe, &[self.ctx_ptr, bci_v]);
        self.shadow.unlink_if_leaf(builder, leaf_prev);
        self.jump_to_throw(builder, bci);
        builder.switch_to_block(ok_block);
        Ok(())
    }

    /// Emits an inline reference write barrier (SATB pre-write check + relaxed flat card mark
    /// with non-arena / External LOS fallback) surrounding `new_val` into `slot_addr` of
    /// `owner_obj`, applying fresh-young, known-null, and same-slot card-coalescing elision.
    /// Emits the inline SATB barrier for an already-loaded overwritten reference `old_val`
    /// (used after `atomic_cas` / `atomic_rmw(Xchg)` where the previous value is returned by the
    /// atomic instruction with zero extra load and zero TOCTOU window).
    pub(super) fn emit_satb_barrier_for_old_val(
        &self,
        builder: &mut FunctionBuilder<'_>,
        old_val: Value,
    ) {
        const _: () = assert!(header_bits::OLD_BIT == (2 << 1));
        let ptr_type = self.ptr_type;
        let satb_active_ptr = self.satb_active_ptr.unwrap_or_else(|| {
            builder.ins().load(
                ptr_type,
                MemFlagsData::trusted().with_readonly(true),
                self.ctx_ptr,
                self.abi.ctx_satb_active,
            )
        });
        let satb_flag = builder.ins().load(
            types::I8,
            MemFlagsData::trusted().with_volatile(true),
            satb_active_ptr,
            0,
        );
        let satb_cold = builder.create_block();
        let after_satb = builder.create_block();
        builder.set_cold_block(satb_cold);
        builder
            .ins()
            .brif(satb_flag, satb_cold, &[], after_satb, &[]);

        builder.switch_to_block(satb_cold);
        self.emit_satb_filter_and_call(builder, satb_active_ptr, old_val, after_satb);
        builder.switch_to_block(after_satb);
    }

    /// Emits the inline SATB pre-write check that loads `old_val` from `slot_addr` ONLY on the
    /// cold path when `*satb_active != 0`.
    pub(super) fn emit_satb_pre_write_slot(
        &self,
        builder: &mut FunctionBuilder<'_>,
        slot_addr: Value,
    ) {
        const _: () = assert!(header_bits::OLD_BIT == (2 << 1));
        let ptr_type = self.ptr_type;
        let satb_active_ptr = self.satb_active_ptr.unwrap_or_else(|| {
            builder.ins().load(
                ptr_type,
                MemFlagsData::trusted().with_readonly(true),
                self.ctx_ptr,
                self.abi.ctx_satb_active,
            )
        });
        let satb_flag = builder.ins().load(
            types::I8,
            MemFlagsData::trusted().with_volatile(true),
            satb_active_ptr,
            0,
        );
        let satb_cold = builder.create_block();
        let after_satb = builder.create_block();
        builder.set_cold_block(satb_cold);
        builder
            .ins()
            .brif(satb_flag, satb_cold, &[], after_satb, &[]);

        builder.switch_to_block(satb_cold);
        let old_val = builder
            .ins()
            .load(ptr_type, MemFlagsData::trusted(), slot_addr, 0);
        self.emit_satb_filter_and_call(builder, satb_active_ptr, old_val, after_satb);
        builder.switch_to_block(after_satb);
    }

    /// Emits a TOCTOU-free reference store into `slot_addr`: on the hot path (`*satb_active == 0`),
    /// invokes `emit_plain_store`; on the cold path (`*satb_active != 0`), performs an atomic
    /// `Xchg` to capture the exact overwritten reference for the inline SATB barrier without a
    /// concurrent load/store window.
    pub(super) fn emit_satb_atomic_or_plain_ref_store(
        &self,
        builder: &mut FunctionBuilder<'_>,
        slot_addr: Value,
        new_val: Value,
        emit_plain_store: impl FnOnce(&mut FunctionBuilder<'_>),
    ) {
        const _: () = assert!(header_bits::OLD_BIT == (2 << 1));
        let ptr_type = self.ptr_type;
        let satb_active_ptr = self.satb_active_ptr.unwrap_or_else(|| {
            builder.ins().load(
                ptr_type,
                MemFlagsData::trusted().with_readonly(true),
                self.ctx_ptr,
                self.abi.ctx_satb_active,
            )
        });
        let satb_flag = builder.ins().load(
            types::I8,
            MemFlagsData::trusted().with_volatile(true),
            satb_active_ptr,
            0,
        );
        let satb_cold = builder.create_block();
        let plain_store = builder.create_block();
        let after_store = builder.create_block();
        builder.set_cold_block(satb_cold);
        builder
            .ins()
            .brif(satb_flag, satb_cold, &[], plain_store, &[]);

        builder.switch_to_block(plain_store);
        emit_plain_store(builder);
        builder.ins().jump(after_store, &[]);

        builder.switch_to_block(satb_cold);
        let old_val = builder.ins().atomic_rmw(
            ptr_type,
            MemFlagsData::trusted(),
            AtomicRmwOp::Xchg,
            slot_addr,
            new_val,
        );
        self.emit_satb_filter_and_call(builder, satb_active_ptr, old_val, after_store);
        builder.switch_to_block(after_store);
    }

    /// Filters null and Young-GC old-gen references inline before calling `jit_fast_satb_barrier`.
    fn emit_satb_filter_and_call(
        &self,
        builder: &mut FunctionBuilder<'_>,
        satb_active_ptr: Value,
        old_val: Value,
        after_satb: Block,
    ) {
        let satb_check_old = builder.create_block();
        builder.set_cold_block(satb_check_old);
        builder
            .ins()
            .brif(old_val, satb_check_old, &[], after_satb, &[]);

        builder.switch_to_block(satb_check_old);
        // Acquire-reload `satb_active` on the cold path so weak-memory-model targets (AArch64,
        // PowerPC64) synchronize with `finish_preparing_locked`'s `satb_active.store(..., SeqCst)`
        // before inspecting `mark_lo` or `BlockHeader::mark_bitmap` (zeroed with `Relaxed`).
        let satb_flag = builder.ins().atomic_load(
            types::I8,
            MemFlagsData::trusted().with_volatile(true),
            satb_active_ptr,
        );
        let satb_active_now = builder.create_block();
        builder.set_cold_block(satb_active_now);
        builder
            .ins()
            .brif(satb_flag, satb_active_now, &[], after_satb, &[]);

        builder.switch_to_block(satb_active_now);
        // `satb_active` encodes `1` (Full GC) and `2` (Young GC). During Young GC, old-gen
        // objects (`OLD_BIT == 1 << 2`) are implicitly live and never need SATB recording;
        // filter them inline (`((satb_flag & 2) << 1) & mark_lo != 0`) without crossing FFI.
        let mark_lo_offset =
            self.heap.mark_word_offset as i32 + if self.isa.is_big_endian() { 4 } else { 0 };
        let mark_lo =
            builder
                .ins()
                .load(types::I32, MemFlagsData::trusted(), old_val, mark_lo_offset);
        let satb_i32 = builder.ins().uextend(types::I32, satb_flag);
        let young_bit = builder.ins().band_imm_s(satb_i32, 2);
        let young_old_mask = builder.ins().ishl_imm_s(young_bit, 1);
        let skip_old = builder.ins().band(mark_lo, young_old_mask);
        let satb_call_block = builder.create_block();
        builder.set_cold_block(satb_call_block);
        if self.heap.mark_bitmap_offset != 0 {
            let satb_check_los = builder.create_block();
            let satb_check_mark = builder.create_block();
            builder.set_cold_block(satb_check_los);
            builder.set_cold_block(satb_check_mark);
            builder
                .ins()
                .brif(skip_old, after_satb, &[], satb_check_los, &[]);

            // Non-LOS Immix objects live inside 64 KiB-aligned blocks whose `mark_bitmap` was
            // zeroed before `satb_active` became non-zero; skip already-marked objects inline
            // without crossing FFI into `jit_fast_satb_barrier`.
            builder.switch_to_block(satb_check_los);
            let is_los = builder
                .ins()
                .band_imm_s(mark_lo, header_bits::LOS_BIT as i64);
            builder
                .ins()
                .brif(is_los, satb_call_block, &[], satb_check_mark, &[]);

            builder.switch_to_block(satb_check_mark);
            let blk = builder
                .ins()
                .band_imm_s(old_val, !(self.heap.block_mask as i64));
            let word_bits = builder
                .ins()
                .band_imm_s(old_val, (self.heap.block_mask & !0x3FF) as i64);
            let word_byte_off = builder.ins().ushr_imm_s(word_bits, 7);
            let word_base = builder.ins().iadd(blk, word_byte_off);
            let mark_word_bits = builder.ins().load(
                types::I64,
                MemFlagsData::trusted(),
                word_base,
                self.heap.mark_bitmap_offset as i32,
            );
            let bit_idx_raw = builder.ins().ushr_imm_s(old_val, 4);
            let bit_idx = ptr_to_i64(builder, self.ptr_type, bit_idx_raw);
            let shifted = builder.ins().ushr(mark_word_bits, bit_idx);
            let is_marked = builder.ins().band_imm_u(shifted, 1);
            builder
                .ins()
                .brif(is_marked, after_satb, &[], satb_call_block, &[]);
        } else {
            builder
                .ins()
                .brif(skip_old, after_satb, &[], satb_call_block, &[]);
        }

        builder.switch_to_block(satb_call_block);
        // `jit_fast_satb_barrier` only marks/enqueues `old_val` and never allocates, throws,
        // or safepoints, so no `FastShadowFrame` spill/link is required around the call.
        let old_val64 = ptr_to_i64(builder, self.ptr_type, old_val);
        builder
            .ins()
            .call(self.helpers.satb_barrier, &[self.ctx_ptr, old_val64]);
        builder.ins().jump(after_satb, &[]);
    }

    /// Emits the generational card-table write barrier for storing `new_val` into `slot_addr`
    /// within `owner_obj` without mutating `barrier_elision` state (safe inside conditional IR).
    pub(super) fn emit_card_mark_only(
        &self,
        builder: &mut FunctionBuilder<'_>,
        owner_obj: Value,
        slot_addr: Value,
        new_val: Value,
        slot_in_arena: bool,
    ) {
        let ptr_type = self.ptr_type;
        if self.heap.inline_cards_offset != 0 {
            debug_assert!(!self.heap.arena_always_contiguous);
            // Pure slab target (e.g. wasm32, 32-bit, Windows, Miri): every non-external-LOS
            // object resides inside a single 64 KiB-aligned `BlockHeader` with inline per-block
            // cards at `block_base + inline_cards_offset + ((slot_addr & block_mask) >> card_shift)`.
            let emit_inline_block_card = |b: &mut FunctionBuilder<'_>, slot: Value| {
                let not_mask = !(self.heap.block_mask as i64);
                let block_base = b.ins().band_imm_s(slot, not_mask);
                let in_block = b.ins().band_imm_s(slot, self.heap.block_mask as i64);
                let card_idx = b
                    .ins()
                    .ushr_imm_s(in_block, i64::from(self.heap.card_shift));
                let card_addr = b.ins().iadd(block_base, card_idx);
                let dirty = b.ins().iconst(types::I8, i64::from(self.heap.card_dirty));
                b.ins().store(
                    MemFlagsData::trusted(),
                    dirty,
                    card_addr,
                    self.heap.inline_cards_offset as i32,
                );
            };
            if slot_in_arena {
                emit_inline_block_card(builder, slot_addr);
            } else {
                let card_check = builder.create_block();
                let after_card = builder.create_block();
                builder
                    .ins()
                    .brif(new_val, card_check, &[], after_card, &[]);
                builder.seal_block(card_check);

                builder.switch_to_block(card_check);
                // `EXTERNAL_LOS_BIT` (`1 << 15`) lies in the low 32 bits of `ObjectHeader::mark_word`.
                let mark_lo_offset = self.heap.mark_word_offset as i32
                    + if self.isa.is_big_endian() { 4 } else { 0 };
                let mark_lo = builder.ins().load(
                    types::I32,
                    MemFlagsData::trusted(),
                    owner_obj,
                    mark_lo_offset,
                );
                let is_ext_los = builder
                    .ins()
                    .band_imm_s(mark_lo, header_bits::EXTERNAL_LOS_BIT as i64);
                let mark_block = builder.create_block();
                let ext_los_block = builder.create_block();
                builder.set_cold_block(ext_los_block);
                builder
                    .ins()
                    .brif(is_ext_los, ext_los_block, &[], mark_block, &[]);
                builder.seal_block(mark_block);
                builder.seal_block(ext_los_block);

                builder.switch_to_block(mark_block);
                emit_inline_block_card(builder, slot_addr);
                builder.ins().jump(after_card, &[]);

                builder.switch_to_block(ext_los_block);
                if self.abi.is_wasm32 {
                    let already_dirty = builder
                        .ins()
                        .band_imm_s(mark_lo, header_bits::EXTERNAL_LOS_DIRTY_BIT as i64);
                    let card_slow_block = builder.create_block();
                    builder.set_cold_block(card_slow_block);
                    builder
                        .ins()
                        .brif(already_dirty, after_card, &[], card_slow_block, &[]);
                    builder.seal_block(card_slow_block);
                    builder.switch_to_block(card_slow_block);
                }
                let owner_obj64 = ptr_to_i64(builder, ptr_type, owner_obj);
                let slot_addr64 = ptr_to_i64(builder, ptr_type, slot_addr);
                builder.ins().call(
                    self.helpers.card_mark_slow,
                    &[self.ctx_ptr, owner_obj64, slot_addr64],
                );
                builder.ins().jump(after_card, &[]);

                builder.seal_block(after_card);
                builder.switch_to_block(after_card);
            }
            return;
        }
        let card_table_bias = self.card_table_bias.unwrap_or_else(|| {
            builder.ins().load(
                ptr_type,
                MemFlagsData::trusted().with_readonly(true),
                self.ctx_ptr,
                self.abi.ctx_card_table_bias,
            )
        });
        if slot_in_arena && self.heap.arena_always_contiguous {
            let shifted = builder
                .ins()
                .ushr_imm_s(slot_addr, i64::from(self.heap.card_shift));
            let card_addr = builder.ins().iadd(card_table_bias, shifted);
            let dirty = builder
                .ins()
                .iconst(types::I8, i64::from(self.heap.card_dirty));
            builder
                .ins()
                .store(MemFlagsData::trusted(), dirty, card_addr, 0);
        } else {
            let arena_base = self.arena_base.unwrap_or_else(|| {
                builder.ins().load(
                    ptr_type,
                    MemFlagsData::trusted().with_readonly(true),
                    self.ctx_ptr,
                    self.abi.ctx_arena_base,
                )
            });
            let arena_len = self.arena_len.unwrap_or_else(|| {
                builder.ins().load(
                    ptr_type,
                    MemFlagsData::trusted().with_readonly(true),
                    self.ctx_ptr,
                    self.abi.ctx_arena_len,
                )
            });
            let card_check = builder.create_block();
            let after_card = builder.create_block();
            builder
                .ins()
                .brif(new_val, card_check, &[], after_card, &[]);

            builder.switch_to_block(card_check);
            let rel = builder.ins().isub(slot_addr, arena_base);
            let in_arena = builder.ins().icmp(IntCC::UnsignedLessThan, rel, arena_len);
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
            let card_addr = builder.ins().iadd(card_table_bias, shifted);
            let dirty = builder
                .ins()
                .iconst(types::I8, i64::from(self.heap.card_dirty));
            builder
                .ins()
                .store(MemFlagsData::trusted(), dirty, card_addr, 0);
            builder.ins().jump(after_card, &[]);

            builder.switch_to_block(card_slow_block);
            let owner_obj64 = ptr_to_i64(builder, ptr_type, owner_obj);
            let slot_addr64 = ptr_to_i64(builder, ptr_type, slot_addr);
            builder.ins().call(
                self.helpers.card_mark_slow,
                &[self.ctx_ptr, owner_obj64, slot_addr64],
            );
            builder.ins().jump(after_card, &[]);

            builder.switch_to_block(after_card);
        }
    }

    pub(super) fn emit_ref_store_with_barrier(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        _locals: &LocalVariables,
        _stack_refs: &[Value],
        _extra_refs: &[Value],
        owner_obj: Value,
        slot_addr: Value,
        const_offset: Option<u32>,
        new_val: Value,
        _bci: usize,
        volatile: bool,
        slot_in_arena: bool,
    ) {
        let elide_satb =
            self.barrier_elision
                .can_elide_satb_and_record_write(owner_obj, const_offset, new_val);
        let elide_card =
            self.barrier_elision
                .can_elide_card_mark_and_record(owner_obj, const_offset, new_val);

        // 1. SATB pre-write check (1-byte Acquire load, predicted-not-taken when marking is inactive).
        if !elide_satb {
            self.emit_satb_pre_write_slot(builder, slot_addr);
        }

        // 2. Actual store: on x86-64, Cranelift's `atomic_store` lowers to `mov + mfence` (~45-50
        //    cycles), whereas `atomic_rmw(Xchg)` lowers to a single `xchg` (~15-18 cycles) with
        //    identical SeqCst JMM semantics. Keep `atomic_store` on AArch64 (`stlr`) and Wasm32.
        if volatile {
            emit_seqcst_store(builder, self.isa, new_val, slot_addr);
        } else {
            builder
                .ins()
                .store(MemFlagsData::trusted(), new_val, slot_addr, 0);
        }

        // 3. Generational card mark.
        //    Plain 1-byte store (`mov byte [card_addr], 0` on x86-64, `strb` on AArch64,
        //    `i32.store8` on wasm32): the collector clears dirty cards *before* initiating the
        //    SeqCst mutator handshake and scans them *after* the handshake, and no safepoint
        //    exists between (2) and (3).
        if !elide_card {
            self.emit_card_mark_only(builder, owner_obj, slot_addr, new_val, slot_in_arena);
        }
    }

    /// Emits inline TLAB bump + payload zeroing + header init + atomic `obj_start_bitmap` publish.
    /// Jumps to `slow_block` on refill/overflow; jumps to `done_block(obj_ptr)` on success.
    pub(super) fn emit_inline_tlab_alloc(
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
        let ptr_type = self.ptr_type;
        let cur = builder.ins().load(
            ptr_type,
            MemFlagsData::trusted(),
            self.ctx_ptr,
            self.abi.ctx_tlab_cursor,
        );
        let lim = builder.ins().load(
            ptr_type,
            MemFlagsData::trusted(),
            self.ctx_ptr,
            self.abi.ctx_tlab_limit,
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
            self.abi.ctx_tlab_cursor,
        );
        let objs = builder.ins().load(
            ptr_type,
            MemFlagsData::trusted(),
            self.ctx_ptr,
            self.abi.ctx_local_alloc_objects,
        );
        let objs_next = builder.ins().iadd_imm_s(objs, 1);
        builder.ins().store(
            MemFlagsData::trusted(),
            objs_next,
            self.ctx_ptr,
            self.abi.ctx_local_alloc_objects,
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
            builder.append_block_param(loop32_check, ptr_type);
            builder.append_block_param(tail16_check, ptr_type);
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
            self.abi.ctx_alloc_mark_word,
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

        self.emit_publish_object_start(builder, cur);
        builder.ins().jump(done_block, &[BlockArg::Value(cur)]);
    }

    /// Publishes valid object start in `BlockHeader::obj_start_bitmap` with release semantics
    /// (matching `BlockHeader::set_object_start`), ordering preceding payload zeroing and
    /// `ObjectHeader` stores before visibility to concurrent card/root scanners.
    pub(super) fn emit_publish_object_start(&self, builder: &mut FunctionBuilder<'_>, cur: Value) {
        let ptr_type = self.ptr_type;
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
        let bit_idx_raw = builder.ins().ushr_imm_s(cur, 4);
        let bit_idx = ptr_to_i64(builder, ptr_type, bit_idx_raw);
        let one = builder.ins().iconst(types::I64, 1);
        let bit_mask = builder.ins().ishl(one, bit_idx);
        if self.isa.name() == "x64" || self.abi.is_wasm32 {
            let prev = builder
                .ins()
                .load(types::I64, MemFlagsData::trusted(), word_addr, 0);
            let updated = builder.ins().bor(prev, bit_mask);
            builder
                .ins()
                .store(MemFlagsData::trusted(), updated, word_addr, 0);
        } else {
            // `with_volatile(true)` tags this VM-internal TLAB bitmap publish as Release-only
            // (`lwsync; ldarx/stdcx.` on PPC64, matching `BlockHeader::set_object_start`).
            builder.ins().atomic_rmw(
                types::I64,
                MemFlagsData::trusted().with_volatile(true),
                AtomicRmwOp::Or,
                word_addr,
                bit_mask,
            );
        }
    }
}
