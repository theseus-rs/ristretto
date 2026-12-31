//! Bytecode dispatch loop, loop versioning, stack/value helpers, and direct exception handlers.

mod byte_array_peephole;
mod if_convert;
mod instructions;
mod loop_opt;
mod versioned_loop;

use byte_array_peephole::try_emit_combined_byte_array_access;
use if_convert::{try_emit_fused_cmp_branch, try_emit_standalone_if_convert};
pub(super) use instructions::const_i64_value;
use instructions::emit_instruction;
use versioned_loop::emit_versioned_fast_loop;

use super::cfg_analysis::{BytecodeCfg, VersionedCountedLoop, detect_versioned_counted_loops};
use super::{
    EmitCtx, ImmutableFacts, PendingSafepoint, ThrowPolicy, TransientFacts, i64_to_ptr, ptr_to_i64,
};
use crate::Error::{InternalError, InvalidBlockAddress};
use crate::Result;
use crate::control_flow_graph::{InstructionControlFlow, StackType};
use crate::fast::abi::{DeoptReason, FastValueKind};
use crate::instruction::FieldKind;
use crate::local_variables::LocalVariables;
use crate::operand_stack::OperandStack;
use ahash::AHashMap;
use cranelift::codegen::ir::{BlockArg, MemFlagsData};
use cranelift::prelude::*;
use ristretto_classfile::attributes::Instruction;
use ristretto_classfile::{BaseType, FieldType};

pub(super) fn emit_bytecode_loop(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    blocks: &AHashMap<usize, Block>,
    block_stack_params: &AHashMap<usize, Vec<(Type, bool)>>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    instructions: &[Instruction],
) -> Result<()> {
    let cfg = BytecodeCfg::analyze(instructions, blocks, emit.exception_table, emit.entry_bci)?;
    let catch_reachable = cfg.catch_reachable_pcs();
    let entry_facts = emit.barrier_elision.snapshot_immutable();
    let mut block_exit_facts: AHashMap<usize, ImmutableFacts> = AHashMap::default();
    let mut block_try_entry_facts: AHashMap<usize, ImmutableFacts> = AHashMap::default();
    let mut block_exit_transient: AHashMap<usize, TransientFacts> = AHashMap::default();
    let mut edge_non_null: AHashMap<usize, Value> = AHashMap::default();

    let analysis = emit.scope_analyses.get(&emit.scope_id);

    // Detect pure counted inner loops eligible for pre-loop range-check versioning (`header_pc > 0`).
    let versioned_loops: Vec<VersionedCountedLoop> = detect_versioned_counted_loops(
        &cfg,
        instructions,
        emit.exception_table,
        block_stack_params,
        emit.constant_pool,
        emit.inliner,
        emit.declaring_class_ptr,
        emit.method_kind_flags,
        emit.in_init_method,
        emit.scope_id,
        emit.inline_plan,
        emit.scope_analyses,
        emit.ea_plan,
    )
    .into_iter()
    .filter(|vl| {
        vl.header_pc > 0
            && vl.header_pc != emit.entry_bci
            && analysis.is_none_or(|a| {
                a.is_pc_reachable(vl.header_pc)
                    && vl.loop_block_pcs.iter().all(|&pc| a.is_pc_reachable(pc))
                    && vl.loop_block_pcs.iter().all(|&pc| {
                        cfg.leader_index.get(&pc).is_none_or(|&bi| {
                            let (bs, be) = cfg.block_ranges[bi];
                            !(bs..be).any(|i| a.folded_branch[i].is_some())
                        })
                    })
            })
    })
    .collect();

    let mut header_guards: AHashMap<usize, Block> = AHashMap::default();
    let mut block_to_loop_idx: AHashMap<usize, usize> = AHashMap::default();
    let mut fast_loop_blocks: Vec<(AHashMap<usize, Block>, Vec<Value>)> =
        Vec::with_capacity(versioned_loops.len());
    for (idx, vl) in versioned_loops.iter().enumerate() {
        let guard_block = builder.create_block();
        header_guards.insert(vl.header_pc, guard_block);
        let mut cloned = AHashMap::default();
        let mut cloned_refs = Vec::new();
        for &pc in &vl.loop_block_pcs {
            block_to_loop_idx.insert(pc, idx);
            let blk = builder.create_block();
            if let Some(sig) = block_stack_params.get(&pc) {
                for &(ty, is_ref) in sig {
                    let param = builder.append_block_param(blk, ty);
                    if is_ref {
                        cloned_refs.push(param);
                    }
                }
            }
            cloned.insert(pc, blk);
        }
        fast_loop_blocks.push((cloned, cloned_refs));
    }

    // Outside any versioned loop, every entry edge targeting a versioned loop header routes
    // through its pre-loop range-check `guard_block`. Inside the checked version of a loop,
    // backedges stay on the checked header `blocks[header_pc]`.
    let mut outside_blocks = blocks.clone();
    for (&header_pc, &guard_block) in &header_guards {
        outside_blocks.insert(header_pc, guard_block);
    }

    let mut pending_safepoints: Vec<PendingSafepoint> = Vec::new();
    let mut working_blocks = outside_blocks.clone();
    let mut has_active_block = emit.entry_block_switched;
    let mut block_is_terminated = !emit.entry_block_switched;
    let mut cur_block_pc = emit.entry_bci;
    let mut active_checked_loop: Option<usize> = None;

    let can_deopt_here =
        !emit.has_monitors && emit.ea_plan.scalar_allocs.is_empty() && !emit.in_synthetic_thunk;
    let pc_of_ins: Vec<usize> = Instruction::with_offsets(instructions)
        .map(|(pc, _)| pc)
        .collect();
    if matches!(emit.throw_policy, ThrowPolicy::Local { .. }) && !emit.exception_table.is_empty() {
        populate_direct_exception_handlers(
            emit,
            &cfg,
            analysis,
            can_deopt_here,
            blocks,
            instructions,
            &pc_of_ins,
        );
    }

    // Offload heavy cold tails — both `athrow`-only error tails (`!reaches_return`) and heavy
    // catch-handler-only subgraphs (`!is_hot` at `is_handler_pc`) — to compact non-invalidating
    // `DeoptReason::ColdThrow` traps so hot compiled native and Wasm functions stay small and
    // L1i-resident (matching HotSpot C2's uncommon-trap treatment of cold exception paths).
    // Keep fast-path dead-exception `NPE`/`AIOOBE` handlers (`direct_npe_handlers` /
    // `direct_aioobe_handlers`) compiled inline since Java code frequently uses them for hot
    // control flow (e.g. TLB/bounds misses) with zero exception allocation overhead.
    let direct_handler_blocks: ahash::AHashSet<Block> = emit
        .direct_npe_handlers
        .values()
        .chain(emit.direct_aioobe_handlers.values())
        .copied()
        .collect();
    let candidate_cut_pcs: ahash::AHashSet<usize> = if can_deopt_here
        && !emit.inliner.is_cold_throw_hot(emit.declaring_method_ptr)
        && let Some(a) = analysis
    {
        let mut cut: ahash::AHashSet<usize> = ahash::AHashSet::default();
        let mut idx = 0usize;
        while idx < instructions.len() {
            let leader_pc = pc_of_ins[idx];
            let mut end = idx + 1;
            while end < instructions.len() && !blocks.contains_key(&pc_of_ins[end]) {
                end += 1;
            }
            if leader_pc > 0
                && leader_pc != emit.entry_bci
                && blocks.contains_key(&leader_pc)
                && !block_to_loop_idx.contains_key(&leader_pc)
                && a.reachable[idx]
                && !a.is_hot[idx]
            {
                if !cfg.is_handler_pc(leader_pc) {
                    if a.has_reachable_return && !a.reaches_return[idx] {
                        let is_heavy = instructions[idx..end].iter().any(|ins| {
                            matches!(
                                ins,
                                Instruction::New(_)
                                    | Instruction::Newarray(_)
                                    | Instruction::Anewarray(_)
                                    | Instruction::Multianewarray(_, _)
                                    | Instruction::Invokevirtual(_)
                                    | Instruction::Invokespecial(_)
                                    | Instruction::Invokestatic(_)
                                    | Instruction::Invokeinterface(_, _)
                                    | Instruction::Invokedynamic(_)
                                    | Instruction::Goto(_)
                                    | Instruction::Goto_w(_)
                                    | Instruction::Ifeq(_)
                                    | Instruction::Ifne(_)
                                    | Instruction::Iflt(_)
                                    | Instruction::Ifge(_)
                                    | Instruction::Ifgt(_)
                                    | Instruction::Ifle(_)
                                    | Instruction::If_icmpeq(_)
                                    | Instruction::If_icmpne(_)
                                    | Instruction::If_icmplt(_)
                                    | Instruction::If_icmpge(_)
                                    | Instruction::If_icmpgt(_)
                                    | Instruction::If_icmple(_)
                                    | Instruction::If_acmpeq(_)
                                    | Instruction::If_acmpne(_)
                                    | Instruction::Ifnull(_)
                                    | Instruction::Ifnonnull(_)
                                    | Instruction::Tableswitch(_)
                                    | Instruction::Lookupswitch(_)
                            )
                        });
                        if is_heavy {
                            cut.insert(leader_pc);
                        }
                    }
                } else if emit.abi.is_wasm32
                    && !direct_handler_blocks.contains(&blocks[&leader_pc])
                    && let Some(&h_bi) = cfg.leader_index.get(&leader_pc)
                {
                    // Inspect the cold subgraph reachable from this exception handler without
                    // entering hot code: keep tiny pure catch handlers (e.g. `pop; iconst_0;
                    // ireturn`) inline, and offload heavy recovery/logging/allocation handlers.
                    let mut seen_bi: ahash::AHashSet<usize> = ahash::AHashSet::default();
                    let mut work: Vec<usize> = vec![h_bi];
                    seen_bi.insert(h_bi);
                    let mut cold_insns = 0usize;
                    let mut heavy = false;
                    while let Some(bi) = work.pop() {
                        let (b_start, b_end) = cfg.block_ranges[bi];
                        if b_start >= b_end || !a.reachable[b_start] || a.is_hot[b_start] {
                            continue;
                        }
                        cold_insns += b_end - b_start;
                        if cold_insns >= 12
                            || instructions[b_start..b_end].iter().any(|ins| {
                                matches!(
                                    ins,
                                    Instruction::New(_)
                                        | Instruction::Newarray(_)
                                        | Instruction::Anewarray(_)
                                        | Instruction::Multianewarray(_, _)
                                        | Instruction::Invokevirtual(_)
                                        | Instruction::Invokespecial(_)
                                        | Instruction::Invokestatic(_)
                                        | Instruction::Invokeinterface(_, _)
                                        | Instruction::Invokedynamic(_)
                                        | Instruction::Athrow
                                )
                            })
                        {
                            heavy = true;
                            break;
                        }
                        for &succ in &cfg.succs[bi] {
                            if seen_bi.insert(succ) {
                                work.push(succ);
                            }
                        }
                    }
                    if heavy {
                        cut.insert(leader_pc);
                    }
                }
            }
            idx = end;
        }
        cut
    } else {
        ahash::AHashSet::default()
    };

    if emit.abi.is_wasm32 {
        let mut needed_bcis = candidate_cut_pcs.clone();
        needed_bcis.insert(emit.entry_bci);
        for &(sid, bci) in emit.inline_plan.keys() {
            if sid == emit.scope_id {
                needed_bcis.insert(bci);
            }
        }
        for (ins_idx, ins) in instructions.iter().enumerate() {
            if let Some(a) = analysis
                && !a.reachable[ins_idx]
            {
                continue;
            }
            let pc = pc_of_ins[ins_idx];
            for off in ins.branch_offsets() {
                if off <= 0
                    && let Ok(target_pc) = usize::try_from(pc as i64 + i64::from(off))
                {
                    needed_bcis.insert(target_pc);
                }
            }
            if matches!(
                ins,
                Instruction::Invokevirtual(_)
                    | Instruction::Invokespecial(_)
                    | Instruction::Invokestatic(_)
                    | Instruction::Invokeinterface(_, _)
                    | Instruction::Invokedynamic(_)
                    | Instruction::Monitorenter
                    | Instruction::New(_)
                    | Instruction::Newarray(_)
                    | Instruction::Anewarray(_)
                    | Instruction::Multianewarray(_, _)
                    | Instruction::Getfield(_)
                    | Instruction::Putfield(_)
                    | Instruction::Getstatic(_)
                    | Instruction::Putstatic(_)
                    | Instruction::Checkcast(_)
                    | Instruction::Instanceof(_)
                    | Instruction::Aastore
                    | Instruction::Ldc(_)
                    | Instruction::Ldc_w(_)
                    | Instruction::Ldc2_w(_)
            ) {
                needed_bcis.insert(pc);
            }
        }
        if !needed_bcis.is_empty() {
            emit.deopt_local_types = cfg.compute_local_types_for_bcis(
                instructions,
                emit.exception_table,
                emit.max_locals,
                &emit.param_slots,
                &needed_bcis,
                emit.entry_bci,
            );
        }
    } else if can_deopt_here {
        let mut needed_bcis = candidate_cut_pcs.clone();
        for &(sid, bci) in emit.inline_plan.keys() {
            if sid == emit.scope_id {
                needed_bcis.insert(bci);
            }
        }
        if !needed_bcis.is_empty() {
            emit.deopt_local_types = cfg.compute_local_types_for_bcis(
                instructions,
                emit.exception_table,
                emit.max_locals,
                &emit.param_slots,
                &needed_bcis,
                emit.entry_bci,
            );
        }
    }

    let (cold_throw_cut_pcs, dead_after_cut_pcs): (ahash::AHashSet<usize>, ahash::AHashSet<usize>) =
        if let Some(a) = analysis {
            let cut: ahash::AHashSet<usize> = candidate_cut_pcs
                .into_iter()
                .filter(|pc| emit.deopt_local_types.contains_key(pc))
                .collect();
            if cut.is_empty() {
                (cut, ahash::AHashSet::default())
            } else {
                // Compute the exact set of blocks still reachable (via normal edges or covering
                // exception handlers) once cut blocks terminate in `emit_deopt_trap` instead of
                // executing their bodies. Any block outside `live_bi` is dead and emitted as a
                // 1-instruction `trap` for Cranelift DCE.
                let mut live_bi: ahash::AHashSet<usize> = ahash::AHashSet::default();
                let mut work: Vec<usize> = Vec::new();
                if let Some(&entry_bi) = cfg.leader_index.get(&emit.entry_bci) {
                    live_bi.insert(entry_bi);
                    work.push(entry_bi);
                }
                while let Some(bi) = work.pop() {
                    let b_pc = cfg.leaders[bi];
                    if cut.contains(&b_pc) {
                        continue;
                    }
                    let (b_start, b_end) = cfg.block_ranges[bi];
                    for &succ in &cfg.succs[bi] {
                        let (s_start, s_end) = cfg.block_ranges[succ];
                        if s_start < s_end && a.reachable[s_start] && live_bi.insert(succ) {
                            work.push(succ);
                        }
                    }
                    if !emit.exception_table.is_empty() && b_start < b_end {
                        for &ins_pc in &pc_of_ins[b_start..b_end] {
                            let Ok(pc_u16) = u16::try_from(ins_pc) else {
                                continue;
                            };
                            for entry in emit.exception_table {
                                if entry.range_pc.contains(&pc_u16)
                                    && let Some(&h_bi) =
                                        cfg.leader_index.get(&usize::from(entry.handler_pc))
                                    && live_bi.insert(h_bi)
                                {
                                    work.push(h_bi);
                                }
                            }
                        }
                    }
                }
                let mut dead: ahash::AHashSet<usize> = ahash::AHashSet::default();
                for (bi, &leader_pc) in cfg.leaders.iter().enumerate() {
                    if !live_bi.contains(&bi) {
                        dead.insert(leader_pc);
                    }
                }
                (cut, dead)
            }
        } else {
            (ahash::AHashSet::default(), ahash::AHashSet::default())
        };
    let mut skip_until_ins_idx = 0usize;
    let mut cur_block_entry_facts = entry_facts.clone();
    let mut cur_block_in_try = false;
    let resolve_dom_facts =
        |target_pc: usize, block_exit_facts: &AHashMap<usize, ImmutableFacts>| -> Option<usize> {
            let target_loop = block_to_loop_idx.get(&target_pc).copied();
            let mut cur = cfg.idom_pc(target_pc);
            while let Some(dom_pc) = cur {
                let dom_loop = block_to_loop_idx.get(&dom_pc).copied();
                if dom_loop.is_some() && dom_loop != target_loop {
                    // Checked blocks inside an RCE-versioned loop do NOT dominate exits outside that
                    // loop because the parallel fast loop version bypasses them; walk up to the
                    // pre-loop dominator.
                    cur = cfg.idom_pc(dom_pc);
                    continue;
                }
                if block_exit_facts.contains_key(&dom_pc) {
                    return Some(dom_pc);
                }
                cur = cfg.idom_pc(dom_pc);
            }
            None
        };

    for (ins_idx, (bci, instruction)) in Instruction::with_offsets(instructions).enumerate() {
        if ins_idx < skip_until_ins_idx {
            continue;
        }
        if let Some(a) = analysis
            && !a.reachable[ins_idx]
        {
            block_is_terminated = true;
            continue;
        }
        if let Some(&block) = blocks.get(&bci) {
            if !(bci == 0 && emit.entry_block_switched) {
                if has_active_block {
                    // Always record full normal-exit facts for blocks unreachable from any catch
                    // handler (every path from this block to them exits normally). For blocks
                    // reachable from a catch handler, separately keep entry-time facts whenever
                    // this block overlaps a `try` range so mid-block exception edges stay sound.
                    block_exit_facts
                        .insert(cur_block_pc, emit.barrier_elision.snapshot_immutable());
                    if cur_block_in_try {
                        block_try_entry_facts.insert(cur_block_pc, cur_block_entry_facts.clone());
                    }
                    block_exit_transient
                        .insert(cur_block_pc, emit.barrier_elision.snapshot_transient());
                    if !block_is_terminated {
                        let args = stack.as_block_arguments();
                        let target = match header_guards.get(&bci) {
                            Some(&guard)
                                if active_checked_loop != block_to_loop_idx.get(&bci).copied() =>
                            {
                                guard
                            }
                            _ => block,
                        };
                        builder.ins().jump(target, &args);
                    }
                }
                builder.switch_to_block(block);
                has_active_block = true;
                if analysis.is_some_and(|a| !a.is_hot[ins_idx]) {
                    builder.set_cold_block(block);
                }
                stack.reset(builder)?;
                let in_catch_region = catch_reachable.contains(&bci);
                let dom_facts = resolve_dom_facts(bci, &block_exit_facts)
                    .and_then(|dom_pc| {
                        if in_catch_region {
                            block_try_entry_facts
                                .get(&dom_pc)
                                .or_else(|| block_exit_facts.get(&dom_pc))
                        } else {
                            block_exit_facts.get(&dom_pc)
                        }
                    })
                    .unwrap_or(&entry_facts);
                emit.barrier_elision.restore_from_dominator(dom_facts);
                let is_exc_handler = emit
                    .exception_table
                    .iter()
                    .any(|e| usize::from(e.handler_pc) == bci);
                if !is_exc_handler
                    && let Some(live_preds) =
                        cfg.live_preds_pc(bci, instructions, &pc_of_ins, analysis)
                    && live_preds.iter().all(|&pred_pc| {
                        !cfg.dominates_pc(bci, pred_pc)
                            && block_exit_transient.contains_key(&pred_pc)
                            && block_exit_facts.contains_key(&pred_pc)
                            && (block_to_loop_idx.get(&pred_pc).is_none()
                                || block_to_loop_idx.get(&pred_pc) == block_to_loop_idx.get(&bci))
                            && (!in_catch_region || !block_try_entry_facts.contains_key(&pred_pc))
                    })
                {
                    if live_preds.len() >= 2 && !in_catch_region {
                        let mut merged_imm = block_exit_facts[&live_preds[0]].clone();
                        for &pred_pc in &live_preds[1..] {
                            merged_imm.intersect_with(&block_exit_facts[&pred_pc]);
                        }
                        emit.barrier_elision.restore_from_dominator(&merged_imm);
                    }
                    let mut merged_trans = block_exit_transient[&live_preds[0]].clone();
                    for &pred_pc in &live_preds[1..] {
                        merged_trans.intersect_with(&block_exit_transient[&pred_pc]);
                    }
                    emit.barrier_elision.restore_transient(&merged_trans);
                }
                if let Some(&nn) = edge_non_null.get(&bci) {
                    emit.barrier_elision.record_non_null(nn);
                }
                cur_block_entry_facts = emit.barrier_elision.snapshot_immutable();
                cur_block_in_try = false;
                cur_block_pc = bci;
            } else if cfg
                .leader_index
                .get(&0)
                .is_some_and(|&bi| !cfg.preds[bi].is_empty() || cfg.handler_blocks.contains(&bi))
            {
                // BCI 0 is a loop header or exception-handler target (e.g. an inlined callee
                // looping back to BCI 0): drop entry-time transient facts (`cached_fields`,
                // `fresh_young`, `dirty_slots`, `cha_epoch_verified`) so back-edges never reuse
                // stale pre-loop loads or barriers.
                emit.barrier_elision.restore_from_dominator(&entry_facts);
            }
            // Keep `working_blocks` pointing directly at `blocks[header_pc]` while inside that
            // loop's checked body so backedges remain on the checked loop.
            let next_loop = block_to_loop_idx.get(&bci).copied();
            if next_loop != active_checked_loop {
                if let Some(prev_idx) = active_checked_loop {
                    let prev_hdr = versioned_loops[prev_idx].header_pc;
                    if let Some(&g) = header_guards.get(&prev_hdr) {
                        working_blocks.insert(prev_hdr, g);
                    }
                }
                if let Some(cur_idx) = next_loop {
                    let cur_hdr = versioned_loops[cur_idx].header_pc;
                    if let Some(&b) = blocks.get(&cur_hdr) {
                        working_blocks.insert(cur_hdr, b);
                    }
                }
                active_checked_loop = next_loop;
            }
            block_is_terminated = false;
            if dead_after_cut_pcs.contains(&bci) {
                builder.ins().trap(TrapCode::unwrap_user(1));
                block_is_terminated = true;
                continue;
            }
            if cold_throw_cut_pcs.contains(&bci) {
                let refs = stack_live_refs(stack);
                let leaf_prev = emit
                    .shadow
                    .spill_and_link(builder, locals, &refs, &[], bci)?;
                let encoded_locals = emit.snapshot_deopt_locals(builder, locals, bci, bci);
                let encoded_stack: Vec<(FastValueKind, Value)> = stack
                    .snapshot_typed(builder)
                    .into_iter()
                    .map(|(sk, sv)| (sk, encode_stack_value_to_u64(builder, sk, sv)))
                    .collect();
                emit.emit_deopt_trap(
                    builder,
                    emit.declaring_class_ptr,
                    emit.declaring_method_ptr,
                    &encoded_locals,
                    &encoded_stack,
                    bci,
                    DeoptReason::ColdThrow,
                    leaf_prev,
                );
                block_is_terminated = true;
                continue;
            }
        } else if block_is_terminated {
            continue;
        }

        let folded_taken = analysis.and_then(|a| a.folded_branch[ins_idx]);
        emit.in_cold_bytecode = analysis.is_some_and(|a| !a.is_hot[ins_idx]);
        emit.in_throw_only_bytecode = analysis.is_some_and(|a| !a.reaches_return[ins_idx]);

        // Propagate single-predecessor `ifnull` / `ifnonnull` non-null edge facts.
        match instruction {
            Instruction::Ifnull(_) => {
                if let Some(&val) = stack.as_slice().last() {
                    let next_pc = bci + instruction.byte_len(bci);
                    if cfg.single_pred_pc(next_pc) == Some(cur_block_pc)
                        && (block_to_loop_idx.get(&cur_block_pc).is_none()
                            || block_to_loop_idx.get(&next_pc)
                                == block_to_loop_idx.get(&cur_block_pc))
                    {
                        edge_non_null.insert(next_pc, val);
                    }
                }
            }
            Instruction::Ifnonnull(off) => {
                if let Some(&val) = stack.as_slice().last()
                    && let Ok(target_pc) = usize::try_from(i64::try_from(bci)? + i64::from(*off))
                    && cfg.single_pred_pc(target_pc) == Some(cur_block_pc)
                    && (block_to_loop_idx.get(&cur_block_pc).is_none()
                        || block_to_loop_idx.get(&target_pc)
                            == block_to_loop_idx.get(&cur_block_pc))
                {
                    edge_non_null.insert(target_pc, val);
                }
            }
            _ => {}
        }

        // Redirect any reachable backward branches (loops!) through a strip-mined safepoint trampoline.
        let mut redirected: Vec<(usize, Block)> = Vec::new();
        if folded_taken != Some(false) {
            for offset in instruction.branch_offsets() {
                if offset <= 0 {
                    let target_pc = usize::try_from(i64::try_from(bci)? + i64::from(offset))?;
                    if redirected.iter().any(|(pc, _)| *pc == target_pc) {
                        continue;
                    }
                    let Some(&real_block) = working_blocks.get(&target_pc) else {
                        return Err(InvalidBlockAddress(target_pc));
                    };
                    let trampoline = builder.create_block();
                    let Some(stack_sig) = block_stack_params.get(&target_pc) else {
                        return Err(InvalidBlockAddress(target_pc));
                    };
                    let mut ref_param_indices = Vec::new();
                    for (idx, &(ty, is_ref)) in stack_sig.iter().enumerate() {
                        builder.append_block_param(trampoline, ty);
                        if is_ref {
                            ref_param_indices.push(idx);
                        }
                    }
                    working_blocks.insert(target_pc, trampoline);
                    redirected.push((target_pc, real_block));
                    pending_safepoints.push(PendingSafepoint {
                        trampoline,
                        target_pc,
                        real_block,
                        stack_param_count: stack_sig.len(),
                        ref_param_indices,
                    });
                }
            }
        }

        if let Some(taken) = folded_taken {
            let _ = stack.pop_int(builder)?;
            let target_pc = if taken {
                let off = instruction.branch_offsets().next().ok_or_else(|| {
                    InternalError("folded branch missing target offset".to_owned())
                })?;
                usize::try_from(i64::try_from(bci)? + i64::from(off))?
            } else {
                bci + instruction.byte_len(bci)
            };
            if let Some(&target_block) = working_blocks.get(&target_pc) {
                let args = stack.as_block_arguments();
                builder.ins().jump(target_block, &args);
                block_is_terminated = true;
            }
            for (pc, real_block) in redirected {
                working_blocks.insert(pc, real_block);
            }
            continue;
        }

        if redirected.is_empty()
            && let Some(next_ins_idx) = try_emit_fused_cmp_branch(
                emit,
                builder,
                &cfg,
                analysis,
                blocks,
                block_stack_params,
                &header_guards,
                &block_to_loop_idx,
                &dead_after_cut_pcs,
                &cold_throw_cut_pcs,
                &working_blocks,
                &mut pending_safepoints,
                locals,
                stack,
                instructions,
                &pc_of_ins,
                cur_block_pc,
                ins_idx,
            )?
        {
            skip_until_ins_idx = next_ins_idx;
            block_is_terminated = true;
            continue;
        }

        if redirected.is_empty()
            && let Some(next_ins_idx) = try_emit_standalone_if_convert(
                emit,
                builder,
                &cfg,
                analysis,
                block_stack_params,
                &header_guards,
                &block_to_loop_idx,
                &dead_after_cut_pcs,
                &cold_throw_cut_pcs,
                &working_blocks,
                locals,
                stack,
                instructions,
                &pc_of_ins,
                cur_block_pc,
                ins_idx,
            )?
        {
            skip_until_ins_idx = next_ins_idx;
            block_is_terminated = true;
            continue;
        }

        if !emit.in_cold_bytecode
            && stack.as_slice().is_empty()
            && redirected.is_empty()
            && let Some(end_ins_idx) = try_emit_combined_byte_array_access(
                emit,
                builder,
                blocks,
                &working_blocks,
                locals,
                instructions,
                &pc_of_ins,
                ins_idx,
            )?
        {
            skip_until_ins_idx = end_ins_idx;
            continue;
        }

        // Strength-reduce `x % (2^k) == 0` / `!= 0` (`irem; ifeq/ifne`) to `(x & (2^k - 1)) == 0`:
        // exact for every signed `i32` including negative values and `i32::MIN`, turning a 7-op
        // signed remainder sequence into a single bitmask test.
        if matches!(instruction, Instruction::Irem)
            && ins_idx + 1 < instructions.len()
            && matches!(
                instructions[ins_idx + 1],
                Instruction::Ifeq(_) | Instruction::Ifne(_)
            )
            && !blocks.contains_key(&pc_of_ins[ins_idx + 1])
            && let Some(&rhs_val) = stack.as_slice().last()
            && let Some(c64) = const_i64_value(builder.func, rhs_val)
        {
            let c = c64 as i32;
            if c > 0 && (c as u32).is_power_of_two() {
                let _ = stack.pop_int(builder)?;
                let lhs = stack.pop_int(builder)?;
                let masked = if c == 1 {
                    builder.ins().iconst(types::I32, 0)
                } else {
                    builder.ins().band_imm_s(lhs, i64::from(c - 1))
                };
                stack.push_int(builder, masked)?;
                continue;
            }
        }

        if !cur_block_in_try
            && !emit.exception_table.is_empty()
            && let Ok(pc_u16) = u16::try_from(bci)
            && emit
                .exception_table
                .iter()
                .any(|e| e.range_pc.contains(&pc_u16))
        {
            cur_block_in_try = true;
        }

        emit_instruction(
            emit,
            builder,
            &working_blocks,
            locals,
            stack,
            bci,
            instruction,
        )?;

        for (target_pc, real_block) in redirected {
            working_blocks.insert(target_pc, real_block);
        }

        if instruction.changes_control_flow() || emit.take_terminated() {
            block_is_terminated = true;
        }
    }

    // Emit pre-loop range-check guards and unchecked fast loop versions for all versioned loops.
    for (vl, (fast_blocks, fast_ref_params)) in versioned_loops.into_iter().zip(fast_loop_blocks) {
        let in_catch_region = catch_reachable.contains(&vl.header_pc);
        let dom_facts = resolve_dom_facts(vl.header_pc, &block_exit_facts)
            .and_then(|dom_pc| {
                if in_catch_region {
                    block_try_entry_facts
                        .get(&dom_pc)
                        .or_else(|| block_exit_facts.get(&dom_pc))
                } else {
                    block_exit_facts.get(&dom_pc)
                }
            })
            .unwrap_or(&entry_facts);
        emit_versioned_fast_loop(
            emit,
            builder,
            &cfg,
            analysis,
            blocks,
            &outside_blocks,
            block_stack_params,
            &header_guards,
            &block_to_loop_idx,
            &dead_after_cut_pcs,
            &cold_throw_cut_pcs,
            &mut pending_safepoints,
            locals,
            stack.capacity(),
            instructions,
            &pc_of_ins,
            vl,
            &fast_blocks,
            fast_ref_params,
            dom_facts,
        )?;
    }

    // Emit all backedge safepoint poll trampolines using strip-mined 1,024-iteration countdowns
    // (hot path: single `dec + jnz` register op with zero memory loads or atomic barriers; cold
    // path reloads `safepoint_flag_ptr` with `readonly` and polls via Acquire load).
    for sp in pending_safepoints {
        builder.switch_to_block(sp.trampoline);
        let params: Vec<Value> = builder
            .block_params(sp.trampoline)
            .iter()
            .take(sp.stack_param_count)
            .copied()
            .collect();
        let block_args: Vec<BlockArg> = params.iter().copied().map(BlockArg::Value).collect();

        let cold_poll = builder.create_block();
        builder.set_cold_block(cold_poll);
        if emit.abi.is_wasm32
            && cfg!(target_family = "wasm")
            && !emit.inliner.is_tier2()
            && emit.scope_id == 0
        {
            // Tier-1 loop backedge counter on `wasm32`: count backedges alongside method entries
            // so high-trip loops promote to Tier-2 on their very first few calls while cold,
            // low-trip UI loops never trigger synchronous mid-session Tier-2 compile stalls.
            let inv_ptr = builder.ins().iconst(
                emit.ptr_type,
                emit.ic_table.t1_invocations_ptr() as usize as i64,
            );
            let inv = builder
                .ins()
                .load(types::I32, MemFlagsData::trusted(), inv_ptr, 0);
            let next_inv = builder.ins().iadd_imm_s(inv, 1);
            builder
                .ins()
                .store(MemFlagsData::trusted(), next_inv, inv_ptr, 0);
            let reached = builder.ins().icmp_imm_s(
                IntCC::Equal,
                next_inv,
                i64::from(crate::fast::abi::FastIcTable::T1_PROMOTE_LOOP_BACKEDGE_THRESHOLD),
            );
            let t1_mark = builder.create_block();
            let t1_cont = builder.create_block();
            builder.set_cold_block(t1_mark);
            builder.ins().brif(reached, t1_mark, &[], t1_cont, &[]);
            builder.seal_block(t1_mark);
            builder.switch_to_block(t1_mark);
            let ready_ptr = builder.ins().iconst(
                emit.ptr_type,
                emit.ic_table.t1_promote_ready_ptr() as usize as i64,
            );
            let one = builder.ins().iconst(types::I32, 1);
            builder
                .ins()
                .store(MemFlagsData::trusted(), one, ready_ptr, 0);
            let zero = builder.ins().iconst(types::I32, 0);
            builder.ins().store(
                MemFlagsData::trusted(),
                zero,
                emit.ctx_ptr,
                emit.abi.ctx_coop_budget,
            );
            if let Some((chunk_var, init_var)) = emit.wasm_coop_chunk {
                builder.def_var(chunk_var, zero);
                builder.def_var(init_var, zero);
            }
            builder.ins().jump(t1_cont, &[]);
            builder.seal_block(t1_cont);
            builder.switch_to_block(t1_cont);
        }
        if emit.abi.is_wasm32 {
            if let Some((chunk_var, init_var)) = emit.wasm_coop_chunk {
                // Strip-mined register countdown: 1,023 of 1,024 iterations touch ZERO linear memory!
                let cur = builder.use_var(chunk_var);
                let next = builder.ins().iadd_imm_s(cur, -1);
                builder.def_var(chunk_var, next);
                let chunk_expired = builder
                    .ins()
                    .icmp_imm_s(IntCC::SignedLessThanOrEqual, next, 0);
                let chunk_refill = builder.create_block();
                builder.set_cold_block(chunk_refill);
                builder
                    .ins()
                    .brif(chunk_expired, chunk_refill, &[], sp.real_block, &block_args);
                builder.seal_block(chunk_refill);

                builder.switch_to_block(chunk_refill);
                let taken = builder.use_var(init_var);
                let global_b = builder.ins().load(
                    types::I32,
                    MemFlagsData::trusted(),
                    emit.ctx_ptr,
                    emit.abi.ctx_coop_budget,
                );
                let rem = builder.ins().isub(global_b, taken);
                let budget_expired = builder
                    .ins()
                    .icmp_imm_s(IntCC::SignedLessThanOrEqual, rem, 0);
                let fast_refill = builder.create_block();
                builder.set_cold_block(fast_refill);
                builder
                    .ins()
                    .brif(budget_expired, cold_poll, &[], fast_refill, &[]);
                builder.seal_block(fast_refill);

                builder.switch_to_block(fast_refill);
                builder.ins().store(
                    MemFlagsData::trusted(),
                    rem,
                    emit.ctx_ptr,
                    emit.abi.ctx_coop_budget,
                );
                let cap = builder.ins().iconst(types::I32, 1024);
                let next_chunk = builder.ins().smin(rem, cap);
                builder.def_var(chunk_var, next_chunk);
                builder.def_var(init_var, next_chunk);
                builder.ins().jump(sp.real_block, &block_args);
            } else {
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
                let expired =
                    builder
                        .ins()
                        .icmp_imm_s(IntCC::SignedLessThanOrEqual, next_budget, 0);
                builder
                    .ins()
                    .brif(expired, cold_poll, &[], sp.real_block, &block_args);
            }
        } else if let Some((sp_var, stride)) = emit.native_sp_countdown {
            let cur = builder.use_var(sp_var);
            let next = builder.ins().iadd_imm_s(cur, -1);
            builder.def_var(sp_var, next);
            let expired = builder
                .ins()
                .icmp_imm_s(IntCC::SignedLessThanOrEqual, next, 0);
            let check_flag = builder.create_block();
            builder.set_cold_block(check_flag);
            builder
                .ins()
                .brif(expired, check_flag, &[], sp.real_block, &block_args);
            builder.seal_block(check_flag);

            builder.switch_to_block(check_flag);
            let reset = builder.ins().iconst(types::I32, stride);
            builder.def_var(sp_var, reset);
            if !emit.inliner.is_tier2() && emit.scope_id == 0 && emit.ic_table.needs_t1_promotion()
            {
                let inv_ptr = builder.ins().iconst(
                    emit.ptr_type,
                    emit.ic_table.t1_invocations_ptr() as usize as i64,
                );
                let prev_inv = builder
                    .ins()
                    .load(types::I32, MemFlagsData::trusted(), inv_ptr, 0);
                let next_inv = builder.ins().iadd_imm_s(prev_inv, stride);
                builder
                    .ins()
                    .store(MemFlagsData::trusted(), next_inv, inv_ptr, 0);
                let thresh = i64::from(
                    crate::fast::abi::FastIcTable::T1_PROMOTE_NATIVE_LOOP_BACKEDGE_THRESHOLD,
                );
                let was_below = builder
                    .ins()
                    .icmp_imm_u(IntCC::UnsignedLessThan, prev_inv, thresh);
                let now_reached =
                    builder
                        .ins()
                        .icmp_imm_u(IntCC::UnsignedGreaterThanOrEqual, next_inv, thresh);
                let crossed = builder.ins().band(was_below, now_reached);
                let t1_mark = builder.create_block();
                let t1_cont = builder.create_block();
                builder.set_cold_block(t1_mark);
                builder.ins().brif(crossed, t1_mark, &[], t1_cont, &[]);
                builder.seal_block(t1_mark);
                builder.switch_to_block(t1_mark);
                let ready_ptr = builder.ins().iconst(
                    emit.ptr_type,
                    emit.ic_table.t1_promote_ready_ptr() as usize as i64,
                );
                let one = builder.ins().iconst(types::I32, 1);
                builder
                    .ins()
                    .store(MemFlagsData::trusted(), one, ready_ptr, 0);
                builder.ins().jump(cold_poll, &[]);
                builder.seal_block(t1_cont);
                builder.switch_to_block(t1_cont);
            }
            let sp_flag_ptr = emit.safepoint_flag_ptr.unwrap_or_else(|| {
                builder.ins().load(
                    emit.ptr_type,
                    MemFlagsData::trusted().with_readonly(true),
                    emit.ctx_ptr,
                    emit.abi.ctx_safepoint_flag,
                )
            });
            let flag = builder.ins().load(
                types::I8,
                MemFlagsData::trusted().with_volatile(true),
                sp_flag_ptr,
                0,
            );
            builder
                .ins()
                .brif(flag, cold_poll, &[], sp.real_block, &block_args);
        } else {
            let sp_flag_ptr = emit.safepoint_flag_ptr.unwrap_or_else(|| {
                builder.ins().load(
                    emit.ptr_type,
                    MemFlagsData::trusted().with_readonly(true),
                    emit.ctx_ptr,
                    emit.abi.ctx_safepoint_flag,
                )
            });
            let flag = builder.ins().load(
                types::I8,
                MemFlagsData::trusted().with_volatile(true),
                sp_flag_ptr,
                0,
            );
            builder
                .ins()
                .brif(flag, cold_poll, &[], sp.real_block, &block_args);
        }

        builder.switch_to_block(cold_poll);
        if emit.abi.is_wasm32 && emit.wasm_coop_chunk.is_some() {
            let zero = builder.ins().iconst(types::I32, 0);
            builder.ins().store(
                MemFlagsData::trusted(),
                zero,
                emit.ctx_ptr,
                emit.abi.ctx_coop_budget,
            );
        }
        let ref_params: Vec<Value> = sp
            .ref_param_indices
            .iter()
            .filter_map(|&idx| params.get(idx).copied())
            .collect();
        emit.shadow
            .spill(builder, locals, &ref_params, &[], sp.target_pc)?;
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
            if let Some((chunk_var, init_var)) = emit.wasm_coop_chunk {
                let reload_blk = builder.create_block();
                builder.set_cold_block(reload_blk);
                builder.ins().brif(pend, unwind_blk, &[], reload_blk, &[]);
                builder.seal_block(reload_blk);
                builder.switch_to_block(reload_blk);
                let refilled = builder.ins().load(
                    types::I32,
                    MemFlagsData::trusted(),
                    emit.ctx_ptr,
                    emit.abi.ctx_coop_budget,
                );
                let cap = builder.ins().iconst(types::I32, 1024);
                let next_chunk = builder.ins().smin(refilled, cap);
                builder.def_var(chunk_var, next_chunk);
                builder.def_var(init_var, next_chunk);
                builder.ins().jump(sp.real_block, &block_args);
            } else {
                builder
                    .ins()
                    .brif(pend, unwind_blk, &[], sp.real_block, &block_args);
            }
            builder.seal_block(unwind_blk);
            builder.switch_to_block(unwind_blk);
            let mut stack_snapshot: Vec<(FastValueKind, Value)> = Vec::new();
            if let Some(stack_sig) = block_stack_params.get(&sp.target_pc) {
                for (idx, &(ty, is_ref)) in stack_sig.iter().enumerate() {
                    if let Some(&v) = params.get(idx) {
                        let kind = if is_ref {
                            FastValueKind::Object
                        } else if ty == types::I64 {
                            FastValueKind::Long
                        } else if ty == types::F32 {
                            FastValueKind::Float
                        } else if ty == types::F64 {
                            FastValueKind::Double
                        } else {
                            FastValueKind::Int
                        };
                        let encoded = encode_stack_value_to_u64(builder, kind, v);
                        stack_snapshot.push((kind, encoded));
                    }
                }
            }
            emit.emit_coop_backedge_capture(builder, locals, &stack_snapshot, sp.target_pc);
        } else {
            builder.ins().jump(sp.real_block, &block_args);
        }
    }

    Ok(())
}

pub(super) fn field_type_to_value_kind(ft: &FieldType) -> FastValueKind {
    match ft {
        FieldType::Base(
            BaseType::Boolean | BaseType::Byte | BaseType::Char | BaseType::Short | BaseType::Int,
        ) => FastValueKind::Int,
        FieldType::Base(BaseType::Long) => FastValueKind::Long,
        FieldType::Base(BaseType::Float) => FastValueKind::Float,
        FieldType::Base(BaseType::Double) => FastValueKind::Double,
        FieldType::Object(_) | FieldType::Array(_) => FastValueKind::Object,
    }
}

pub(super) fn field_type_to_stack_type(ft: &FieldType) -> StackType {
    match ft {
        FieldType::Base(
            BaseType::Boolean | BaseType::Byte | BaseType::Char | BaseType::Short | BaseType::Int,
        ) => StackType::Primitive(types::I32),
        FieldType::Base(BaseType::Long) => StackType::Primitive(types::I64),
        FieldType::Base(BaseType::Float) => StackType::Primitive(types::F32),
        FieldType::Base(BaseType::Double) => StackType::Primitive(types::F64),
        FieldType::Object(_) | FieldType::Array(_) => StackType::Reference,
    }
}

pub(super) fn decode_raw_to_stack_type(
    builder: &mut FunctionBuilder<'_>,
    ptr_type: Type,
    kind: StackType,
    raw: Value,
) -> Value {
    match kind {
        StackType::Primitive(types::I32) => builder.ins().ireduce(types::I32, raw),
        StackType::Primitive(types::F32) => {
            let bits = builder.ins().ireduce(types::I32, raw);
            builder.ins().bitcast(types::F32, MemFlagsData::new(), bits)
        }
        StackType::Primitive(types::F64) => {
            builder.ins().bitcast(types::F64, MemFlagsData::new(), raw)
        }
        StackType::Reference => i64_to_ptr(builder, ptr_type, raw),
        StackType::Primitive(_) => raw,
    }
}

pub(super) fn encode_stack_value_to_u64(
    builder: &mut FunctionBuilder<'_>,
    kind: FastValueKind,
    val: Value,
) -> Value {
    match kind {
        FastValueKind::Int => builder.ins().sextend(types::I64, val),
        FastValueKind::Float => {
            let bits = builder.ins().bitcast(types::I32, MemFlagsData::new(), val);
            builder.ins().uextend(types::I64, bits)
        }
        FastValueKind::Double => builder.ins().bitcast(types::I64, MemFlagsData::new(), val),
        FastValueKind::Long => val,
        FastValueKind::Object => {
            let ty = builder.func.dfg.value_type(val);
            ptr_to_i64(builder, ty, val)
        }
        FastValueKind::Void => builder.ins().iconst(types::I64, 0),
    }
}

pub(super) fn stack_live_refs(stack: &OperandStack) -> Vec<Value> {
    stack
        .as_slice()
        .iter()
        .copied()
        .filter(|v| stack.is_reference(*v))
        .collect()
}

pub(super) fn pop_field_value(
    builder: &FunctionBuilder<'_>,
    stack: &mut OperandStack,
    kind: FieldKind,
) -> Result<Value> {
    match kind {
        FieldKind::Int => stack.pop_int(builder),
        FieldKind::Long => stack.pop_long(builder),
        FieldKind::Float => stack.pop_float(builder),
        FieldKind::Double => stack.pop_double(builder),
        FieldKind::Object => stack.pop_object(builder),
    }
}

pub(super) fn push_field_bits(
    builder: &mut FunctionBuilder<'_>,
    stack: &mut OperandStack,
    kind: FieldKind,
    bits: Value,
) -> Result<Value> {
    let v = kind.value(builder, stack.ptr_type(), bits);
    match kind {
        FieldKind::Int => stack.push_int(builder, v)?,
        FieldKind::Long => stack.push_long(builder, v)?,
        FieldKind::Float => stack.push_float(builder, v)?,
        FieldKind::Double => stack.push_double(builder, v)?,
        FieldKind::Object => stack.push_object(builder, v)?,
    }
    Ok(v)
}

pub(super) fn pop_value_by_kind(
    builder: &FunctionBuilder<'_>,
    stack: &mut OperandStack,
    kind: FastValueKind,
) -> Result<Value> {
    match kind {
        FastValueKind::Int => stack.pop_int(builder),
        FastValueKind::Long => stack.pop_long(builder),
        FastValueKind::Float => stack.pop_float(builder),
        FastValueKind::Double => stack.pop_double(builder),
        FastValueKind::Object => stack.pop_object(builder),
        FastValueKind::Void => Err(InternalError("cannot pop Void value".to_owned())),
    }
}

pub(super) fn push_value_by_kind(
    builder: &mut FunctionBuilder<'_>,
    stack: &mut OperandStack,
    kind: FastValueKind,
    bits: Value,
) -> Result<()> {
    match kind {
        FastValueKind::Void => Ok(()),
        FastValueKind::Int => {
            let v = builder.ins().ireduce(types::I32, bits);
            stack.push_int(builder, v)
        }
        FastValueKind::Long => stack.push_long(builder, bits),
        FastValueKind::Float => {
            let i = builder.ins().ireduce(types::I32, bits);
            let f = builder.ins().bitcast(types::F32, MemFlagsData::new(), i);
            stack.push_float(builder, f)
        }
        FastValueKind::Double => {
            let d = builder.ins().bitcast(types::F64, MemFlagsData::new(), bits);
            stack.push_double(builder, d)
        }
        FastValueKind::Object => {
            let p = i64_to_ptr(builder, stack.ptr_type(), bits);
            stack.push_object(builder, p)
        }
    }
}

/// Returns `true` if `handler_pc` immediately discards the caught Throwable reference (`pop` or
/// `astore` into a local slot provably dead across all paths from the next instruction).
fn is_handler_exc_unused(
    instructions: &[Instruction],
    pc_of_ins: &[usize],
    liveness: &crate::reference_liveness::ReferenceLiveness,
    handler_pc: usize,
) -> bool {
    let Ok(handler_idx) = pc_of_ins.binary_search(&handler_pc) else {
        return false;
    };
    match instructions.get(handler_idx) {
        Some(Instruction::Pop) => true,
        Some(
            Instruction::Astore_0
            | Instruction::Astore_1
            | Instruction::Astore_2
            | Instruction::Astore_3
            | Instruction::Astore(_)
            | Instruction::Astore_w(_),
        ) => {
            let slot = match instructions[handler_idx] {
                Instruction::Astore_0 => 0,
                Instruction::Astore_1 => 1,
                Instruction::Astore_2 => 2,
                Instruction::Astore_3 => 3,
                Instruction::Astore(i) => usize::from(i),
                Instruction::Astore_w(i) => usize::from(i),
                _ => return false,
            };
            let Some(&next_pc) = pc_of_ins.get(handler_idx + 1) else {
                return true;
            };
            liveness
                .at(next_pc)
                .is_ok_and(|mut live| !live.any(|l| l == slot))
        }
        _ => false,
    }
}

/// Precomputes direct local dead-exception handler blocks for `NullPointerException` and
/// `ArrayIndexOutOfBoundsException` so implicit null/bounds checks caught locally with an unused
/// exception variable jump straight to the handler block with zero FFI overhead.
///
/// When `can_deopt_here` is enabled, giant cold recovery handlers (e.g. >24 cold instructions or
/// allocating/throwing subgraphs) are intentionally skipped so `ColdThrow` deopt cutting keeps
/// the compiled hot function compact and L1i-resident, while tiny fast-path catch handlers (such
/// as TLB/bounds misses) stay compiled inline.
fn populate_direct_exception_handlers(
    emit: &mut EmitCtx<'_>,
    cfg: &BytecodeCfg,
    analysis: Option<&super::pipeline::BytecodeAnalysis>,
    can_deopt_here: bool,
    blocks: &AHashMap<usize, Block>,
    instructions: &[Instruction],
    pc_of_ins: &[usize],
) {
    let mut unused_cache: AHashMap<usize, bool> = AHashMap::default();
    let mut is_eligible = |handler_pc: usize| -> bool {
        *unused_cache.entry(handler_pc).or_insert_with(|| {
            if !is_handler_exc_unused(instructions, pc_of_ins, &emit.shadow.liveness, handler_pc) {
                return false;
            }
            if !can_deopt_here {
                return true;
            }
            let (Some(a), Some(&h_bi)) = (analysis, cfg.leader_index.get(&handler_pc)) else {
                return true;
            };
            let mut seen_bi: ahash::AHashSet<usize> = ahash::AHashSet::default();
            let mut work: Vec<usize> = vec![h_bi];
            seen_bi.insert(h_bi);
            while let Some(bi) = work.pop() {
                let (b_start, b_end) = cfg.block_ranges[bi];
                if b_start >= b_end || !a.reachable[b_start] || a.is_hot[b_start] {
                    continue;
                }
                if instructions[b_start..b_end]
                    .iter()
                    .any(|ins| matches!(ins, Instruction::Athrow))
                {
                    return false;
                }
                for &succ in &cfg.succs[bi] {
                    if seen_bi.insert(succ) {
                        work.push(succ);
                    }
                }
            }
            true
        })
    };

    for &bci in pc_of_ins {
        let Ok(pc_u16) = u16::try_from(bci) else {
            continue;
        };
        // 1. Resolve first covering handler for `java/lang/NullPointerException`.
        for entry in emit.exception_table {
            if !entry.range_pc.contains(&pc_u16) {
                continue;
            }
            let matches_npe = if entry.catch_type == 0 {
                true
            } else if let Ok(cls) = emit.constant_pool.try_get_class(entry.catch_type) {
                match cls.as_bytes() {
                    b"java/lang/NullPointerException"
                    | b"java/lang/RuntimeException"
                    | b"java/lang/Exception"
                    | b"java/lang/Throwable"
                    | b"java/lang/Object" => true,
                    b"java/lang/ArrayIndexOutOfBoundsException"
                    | b"java/lang/IndexOutOfBoundsException"
                    | b"java/lang/ArithmeticException"
                    | b"java/lang/ClassCastException"
                    | b"java/lang/IllegalArgumentException"
                    | b"java/lang/IllegalStateException" => continue,
                    _ => break,
                }
            } else {
                break;
            };
            if matches_npe {
                let hpc = usize::from(entry.handler_pc);
                if is_eligible(hpc)
                    && let Some(&blk) = blocks.get(&hpc)
                {
                    emit.direct_npe_handlers.insert(bci, blk);
                }
                break;
            }
        }
        // 2. Resolve first covering handler for `java/lang/ArrayIndexOutOfBoundsException`.
        for entry in emit.exception_table {
            if !entry.range_pc.contains(&pc_u16) {
                continue;
            }
            let matches_aioobe = if entry.catch_type == 0 {
                true
            } else if let Ok(cls) = emit.constant_pool.try_get_class(entry.catch_type) {
                match cls.as_bytes() {
                    b"java/lang/ArrayIndexOutOfBoundsException"
                    | b"java/lang/IndexOutOfBoundsException"
                    | b"java/lang/RuntimeException"
                    | b"java/lang/Exception"
                    | b"java/lang/Throwable"
                    | b"java/lang/Object" => true,
                    b"java/lang/NullPointerException"
                    | b"java/lang/ArithmeticException"
                    | b"java/lang/ClassCastException"
                    | b"java/lang/IllegalArgumentException"
                    | b"java/lang/IllegalStateException" => continue,
                    _ => break,
                }
            } else {
                break;
            };
            if matches_aioobe {
                let hpc = usize::from(entry.handler_pc);
                if is_eligible(hpc)
                    && let Some(&blk) = blocks.get(&hpc)
                {
                    emit.direct_aioobe_handlers.insert(bci, blk);
                }
                break;
            }
        }
    }
}
