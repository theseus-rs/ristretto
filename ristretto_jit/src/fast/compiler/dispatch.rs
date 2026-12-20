//! Bytecode dispatch loop, instruction lowering, stack helpers, and integer division.

use super::array_alloc::{
    ArrayElemKind, emit_aastore, emit_anewarray, emit_array_load, emit_arraylength,
    emit_multianewarray, emit_new, emit_newarray, emit_prim_array_store,
};
use super::calls::{emit_invoke, emit_invokedynamic};
use super::cfg_analysis::{
    BytecodeCfg, LoopBound, LoopStep, VersionedCountedLoop, detect_versioned_counted_loops,
};
use super::fields::{
    emit_checkcast, emit_getfield, emit_getstatic, emit_instanceof, emit_ldc, emit_putfield,
    emit_putstatic,
};
use super::{
    EmitCtx, ImmutableFacts, PendingSafepoint, ThrowPolicy, TransientFacts,
    emit_inline_thin_monitorenter, emit_inline_thin_monitorexit, i32_to_ptr_unsigned, i64_to_ptr,
    ptr_to_i64,
};
use crate::Error::{InternalError, InvalidBlockAddress, UnsupportedInstruction};
use crate::Result;
use crate::control_flow_graph::{InstructionControlFlow, StackType};
use crate::fast::abi::{DeoptReason, FastValueKind};
use crate::instruction::{
    CallTarget, FieldKind, aconst_null, aload_ref, aload_ref_0, aload_ref_1, aload_ref_2,
    aload_ref_3, aload_ref_w, astore_ref, astore_ref_0, astore_ref_1, astore_ref_2, astore_ref_3,
    astore_ref_w, bipush, breakpoint, d2f, d2i, d2l, dadd, dcmpg, dcmpl, dconst_0, dconst_1, ddiv,
    dload, dload_0, dload_1, dload_2, dload_3, dload_w, dmul, dneg, dstore, dstore_0, dstore_1,
    dstore_2, dstore_3, dstore_w, dsub, dup, dup_x1, dup_x2, dup2, dup2_x1, dup2_x2, f2d, f2i, f2l,
    fadd, fcmpg, fcmpl, fconst_0, fconst_1, fconst_2, fdiv, fload, fload_0, fload_1, fload_2,
    fload_3, fload_w, fmul, fneg, fstore, fstore_0, fstore_1, fstore_2, fstore_3, fstore_w, fsub,
    goto, goto_w, i2b, i2c, i2d, i2f, i2l, i2s, iadd, iand, iconst_0, iconst_1, iconst_2, iconst_3,
    iconst_4, iconst_5, iconst_m1, if_acmpeq, if_acmpne, if_icmpeq, if_icmpge, if_icmpgt,
    if_icmple, if_icmplt, if_icmpne, ifeq, ifge, ifgt, ifle, iflt, ifne, ifnonnull, ifnull, iinc,
    iinc_w, iload, iload_0, iload_1, iload_2, iload_3, iload_w, impdep1, impdep2, imul, ineg, ior,
    ishl, ishr, istore, istore_0, istore_1, istore_2, istore_3, istore_w, isub, iushr, ixor, l2d,
    l2f, l2i, ladd, land, lcmp, lconst_0, lconst_1, lload, lload_0, lload_1, lload_2, lload_3,
    lload_w, lmul, lneg, lookupswitch, lor, lshl, lshr, lstore, lstore_0, lstore_1, lstore_2,
    lstore_3, lstore_w, lsub, lushr, lxor, nop, pop, pop2, sipush, swap, tableswitch, wide,
};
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
    if emit.abi.is_wasm32 {
        let all_bcis: ahash::AHashSet<usize> = Instruction::with_offsets(instructions)
            .map(|(pc, _)| pc)
            .collect();
        if !all_bcis.is_empty() {
            emit.deopt_local_types = cfg.compute_local_types_for_bcis(
                instructions,
                emit.exception_table,
                emit.max_locals,
                &emit.param_slots,
                &all_bcis,
                emit.entry_bci,
            );
        }
    } else if emit.scope_id == 0 && !emit.has_monitors && emit.ea_plan.scalar_allocs.is_empty() {
        let cha_bcis: ahash::AHashSet<usize> = emit
            .inline_plan
            .iter()
            .filter_map(|(&(sid, bci), entry)| {
                (sid == 0
                    && matches!(
                        entry,
                        super::InlinePlanEntry::Unconditional {
                            kind: super::InlineCalleeKind::ChaSpeculative,
                            ..
                        }
                    ))
                .then_some(bci)
            })
            .collect();
        if !cha_bcis.is_empty() {
            emit.deopt_local_types = cfg.compute_local_types_for_bcis(
                instructions,
                emit.exception_table,
                emit.max_locals,
                &emit.param_slots,
                &cha_bcis,
                emit.entry_bci,
            );
        }
    }
    let entry_facts = emit.barrier_elision.snapshot_immutable();
    let mut block_exit_facts: AHashMap<usize, ImmutableFacts> = AHashMap::default();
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
    )
    .into_iter()
    .filter(|vl| {
        vl.header_pc > 0
            && vl.header_pc != emit.entry_bci
            && analysis.is_none_or(|a| {
                a.is_pc_reachable(vl.header_pc)
                    && vl.loop_block_pcs.iter().all(|&pc| a.is_pc_reachable(pc))
                    && !(vl.start_ins_idx..vl.end_ins_idx).any(|i| a.folded_branch[i].is_some())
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

    let pc_of_ins: Vec<usize> = Instruction::with_offsets(instructions)
        .map(|(pc, _)| pc)
        .collect();
    if matches!(emit.throw_policy, ThrowPolicy::Local { .. }) && !emit.exception_table.is_empty() {
        populate_direct_exception_handlers(emit, blocks, instructions, &pc_of_ins);
    }

    // On `wasm32`, offload heavy cold tails — both `athrow`-only error tails (`!reaches_return`)
    // and heavy catch-handler-only subgraphs (`!is_hot` at `is_handler_pc`) — to compact
    // non-invalidating `DeoptReason::ColdThrow` traps so hot compiled Wasm functions stay small
    // and L1i-resident (matching HotSpot C2's uncommon-trap treatment of cold exception paths).
    // Keep fast-path dead-exception `NPE`/`AIOOBE` handlers (`direct_npe_handlers` /
    // `direct_aioobe_handlers`) compiled inline since Java code frequently uses them for hot
    // control flow (e.g. TLB/bounds misses) with zero exception allocation overhead.
    let direct_handler_blocks: ahash::AHashSet<Block> = emit
        .direct_npe_handlers
        .values()
        .chain(emit.direct_aioobe_handlers.values())
        .copied()
        .collect();
    let (cold_throw_cut_pcs, dead_after_cut_pcs): (ahash::AHashSet<usize>, ahash::AHashSet<usize>) =
        if emit.abi.is_wasm32
            && !emit.has_monitors
            && emit.ea_plan.scalar_allocs.is_empty()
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
                    && emit.deopt_local_types.contains_key(&leader_pc)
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
                    } else if !direct_handler_blocks.contains(&blocks[&leader_pc])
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
                    block_exit_facts
                        .insert(cur_block_pc, emit.barrier_elision.snapshot_immutable());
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
                let bci_loop = block_to_loop_idx.get(&bci).copied();
                let mut dom_cursor = cfg.idom_pc(bci);
                while let Some(dom_pc) = dom_cursor {
                    let dom_loop = block_to_loop_idx.get(&dom_pc).copied();
                    if dom_loop.is_none() || dom_loop == bci_loop {
                        break;
                    }
                    dom_cursor = cfg.idom_pc(dom_pc);
                }
                let dom_facts = dom_cursor
                    .and_then(|dom_pc| block_exit_facts.get(&dom_pc))
                    .unwrap_or(&entry_facts);
                emit.barrier_elision.restore_from_dominator(dom_facts);
                if let Some(pred_pc) =
                    cfg.single_live_pred_pc(bci, instructions, &pc_of_ins, analysis)
                    && (block_to_loop_idx.get(&pred_pc).is_none()
                        || block_to_loop_idx.get(&pred_pc).copied() == bci_loop)
                    && let Some(trans) = block_exit_transient.get(&pred_pc)
                {
                    emit.barrier_elision.restore_transient(trans);
                }
                if let Some(&nn) = edge_non_null.get(&bci) {
                    emit.barrier_elision.record_non_null(nn);
                }
                cur_block_pc = bci;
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
        let guard_block = header_guards[&vl.header_pc];
        let checked_header = blocks[&vl.header_pc];
        let fast_header = fast_blocks[&vl.header_pc];
        emit_versioned_loop_guard(
            emit,
            builder,
            locals,
            &vl,
            guard_block,
            checked_header,
            fast_header,
        )?;

        let mut dom_cursor = cfg.idom_pc(vl.header_pc);
        while let Some(dom_pc) = dom_cursor {
            if !block_to_loop_idx.contains_key(&dom_pc) {
                break;
            }
            dom_cursor = cfg.idom_pc(dom_pc);
        }
        let dom_facts = dom_cursor
            .and_then(|dom_pc| block_exit_facts.get(&dom_pc))
            .unwrap_or(&entry_facts);
        let mut fast_working_blocks = outside_blocks.clone();
        for (&pc, &blk) in &fast_blocks {
            fast_working_blocks.insert(pc, blk);
        }

        let mut fast_stack = OperandStack::with_capacity_and_ptr(stack.capacity(), emit.ptr_type);
        fast_stack.mark_references(fast_ref_params);
        let mut fast_terminated = false;
        emit.in_cold_bytecode = false;
        emit.in_throw_only_bytecode = false;
        emit.rce_elided_bcis = vl.elided_bcis;

        for ins_idx in vl.start_ins_idx..vl.end_ins_idx {
            let bci = pc_of_ins[ins_idx];
            let instruction = &instructions[ins_idx];
            if let Some(&fblk) = fast_blocks.get(&bci) {
                if ins_idx != vl.start_ins_idx && !fast_terminated {
                    let args = fast_stack.as_block_arguments();
                    builder.ins().jump(fblk, &args);
                }
                builder.switch_to_block(fblk);
                fast_stack.reset(builder)?;
                emit.barrier_elision.restore_from_dominator(dom_facts);
                fast_terminated = false;
            } else if fast_terminated {
                continue;
            }

            let mut redirected: Vec<(usize, Block)> = Vec::new();
            for offset in instruction.branch_offsets() {
                if offset <= 0 {
                    let target_pc = usize::try_from(i64::try_from(bci)? + i64::from(offset))?;
                    if redirected.iter().any(|(pc, _)| *pc == target_pc) {
                        continue;
                    }
                    let real_block = *fast_working_blocks
                        .get(&target_pc)
                        .ok_or(InvalidBlockAddress(target_pc))?;
                    let trampoline = builder.create_block();
                    let stack_sig = block_stack_params
                        .get(&target_pc)
                        .ok_or(InvalidBlockAddress(target_pc))?;
                    let mut ref_param_indices = Vec::new();
                    for (idx, &(ty, is_ref)) in stack_sig.iter().enumerate() {
                        builder.append_block_param(trampoline, ty);
                        if is_ref {
                            ref_param_indices.push(idx);
                        }
                    }
                    fast_working_blocks.insert(target_pc, trampoline);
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

            emit_instruction(
                emit,
                builder,
                &fast_working_blocks,
                locals,
                &mut fast_stack,
                bci,
                instruction,
            )?;

            for (target_pc, real_block) in redirected {
                fast_working_blocks.insert(target_pc, real_block);
            }
            if instruction.changes_control_flow() {
                fast_terminated = true;
            }
        }
        if !fast_terminated && vl.end_ins_idx < instructions.len() {
            let next_pc = pc_of_ins[vl.end_ins_idx];
            if let Some(&next_blk) = outside_blocks.get(&next_pc) {
                let args = fast_stack.as_block_arguments();
                builder.ins().jump(next_blk, &args);
            }
        }
        emit.rce_elided_bcis.clear();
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
                let next_chunk = builder.ins().umin(rem, cap);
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
        } else {
            let sp_flag_ptr = emit.safepoint_flag_ptr.unwrap_or_else(|| {
                builder.ins().load(
                    emit.ptr_type,
                    MemFlagsData::trusted().with_readonly(true),
                    emit.ctx_ptr,
                    emit.abi.ctx_safepoint_flag,
                )
            });
            let flag = builder
                .ins()
                .atomic_load(types::I8, MemFlagsData::trusted(), sp_flag_ptr);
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
                let next_chunk = builder.ins().umin(refilled, cap);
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

fn emit_versioned_loop_guard(
    emit: &EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    vl: &VersionedCountedLoop,
    guard_block: Block,
    checked_header: Block,
    fast_header: Block,
) -> Result<()> {
    builder.switch_to_block(guard_block);
    let init = locals.get_int(builder, vl.iv_local)?;
    let limit = match vl.bound {
        LoopBound::Local(l) => locals.get_int(builder, l)?,
        LoopBound::Const(c) => builder.ins().iconst(types::I32, i64::from(c)),
        LoopBound::ArrayLength(arr_l) => {
            let arr = locals.get_object(builder, arr_l)?;
            let non_null_blk = builder.create_block();
            builder
                .ins()
                .brif(arr, non_null_blk, &[], checked_header, &[]);
            builder.switch_to_block(non_null_blk);
            builder.ins().load(
                types::I32,
                MemFlagsData::trusted().with_readonly(true),
                arr,
                emit.heap.aux_offset as i32,
            )
        }
    };

    // Empty loop executes 0 iterations: jump straight to `checked_header` which exits immediately.
    let non_empty = builder.ins().icmp(
        if vl.strict_lt {
            IntCC::SignedLessThan
        } else {
            IntCC::SignedLessThanOrEqual
        },
        init,
        limit,
    );
    let check_step_blk = builder.create_block();
    builder
        .ins()
        .brif(non_empty, check_step_blk, &[], checked_header, &[]);

    builder.switch_to_block(check_step_blk);
    let init64 = builder.ins().sextend(types::I64, init);
    let limit64 = builder.ins().sextend(types::I64, limit);
    let max_iv64 = if vl.strict_lt {
        builder.ins().iadd_imm_s(limit64, -1)
    } else {
        limit64
    };

    // Guard against signed `i32` overflow on `iv + step` (guaranteed impossible for `iv < limit`
    // with `step == 1`, since `limit <= i32::MAX` => `max_iv + 1 <= i32::MAX`).
    match vl.step {
        LoopStep::Const(1) if vl.strict_lt => {}
        LoopStep::Const(s) => {
            let max_next = builder.ins().iadd_imm_s(max_iv64, i64::from(s));
            let no_ovf = builder.ins().icmp_imm_s(
                IntCC::SignedLessThanOrEqual,
                max_next,
                i64::from(i32::MAX),
            );
            let next_blk = builder.create_block();
            builder
                .ins()
                .brif(no_ovf, next_blk, &[], checked_header, &[]);
            builder.switch_to_block(next_blk);
        }
        LoopStep::Local(step_l) => {
            let step_val = locals.get_int(builder, step_l)?;
            let step_pos = builder
                .ins()
                .icmp_imm_s(IntCC::SignedGreaterThan, step_val, 0);
            let step64 = builder.ins().sextend(types::I64, step_val);
            let max_next = builder.ins().iadd(max_iv64, step64);
            let no_ovf = builder.ins().icmp_imm_s(
                IntCC::SignedLessThanOrEqual,
                max_next,
                i64::from(i32::MAX),
            );
            let step_ok = builder.ins().band(step_pos, no_ovf);
            let next_blk = builder.create_block();
            builder
                .ins()
                .brif(step_ok, next_blk, &[], checked_header, &[]);
            builder.switch_to_block(next_blk);
        }
    }

    for g in &vl.guarded_arrays {
        let arr = locals.get_object(builder, g.arr_local)?;
        let arr_non_null = builder.create_block();
        builder
            .ins()
            .brif(arr, arr_non_null, &[], checked_header, &[]);
        builder.switch_to_block(arr_non_null);

        let len32 = builder.ins().load(
            types::I32,
            MemFlagsData::trusted().with_readonly(true),
            arr,
            emit.heap.aux_offset as i32,
        );
        let len64 = builder.ins().uextend(types::I64, len32);
        let min_idx = if g.min_off == 0 {
            init64
        } else {
            builder.ins().iadd_imm_s(init64, i64::from(g.min_off))
        };
        let min_ok = builder
            .ins()
            .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, min_idx, 0);
        let max_idx = if g.max_off == 0 {
            max_iv64
        } else {
            builder.ins().iadd_imm_s(max_iv64, i64::from(g.max_off))
        };
        let max_ok = builder.ins().icmp(IntCC::SignedLessThan, max_idx, len64);
        let in_bounds = builder.ins().band(min_ok, max_ok);
        let next_arr = builder.create_block();
        builder
            .ins()
            .brif(in_bounds, next_arr, &[], checked_header, &[]);
        builder.switch_to_block(next_arr);
    }

    builder.ins().jump(fast_header, &[]);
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

fn emit_instruction(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    blocks: &AHashMap<usize, Block>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    instruction: &Instruction,
) -> Result<()> {
    match instruction {
        Instruction::Nop => nop(),
        Instruction::Aconst_null => {
            aconst_null(builder, stack)?;
            if let Some(&null_val) = stack.as_slice().last() {
                emit.barrier_elision.record_known_null(null_val);
            }
        }
        Instruction::Iconst_m1 => iconst_m1(builder, stack)?,
        Instruction::Iconst_0 => iconst_0(builder, stack)?,
        Instruction::Iconst_1 => iconst_1(builder, stack)?,
        Instruction::Iconst_2 => iconst_2(builder, stack)?,
        Instruction::Iconst_3 => iconst_3(builder, stack)?,
        Instruction::Iconst_4 => iconst_4(builder, stack)?,
        Instruction::Iconst_5 => iconst_5(builder, stack)?,
        Instruction::Lconst_0 => lconst_0(builder, stack)?,
        Instruction::Lconst_1 => lconst_1(builder, stack)?,
        Instruction::Fconst_0 => fconst_0(builder, stack)?,
        Instruction::Fconst_1 => fconst_1(builder, stack)?,
        Instruction::Fconst_2 => fconst_2(builder, stack)?,
        Instruction::Dconst_0 => dconst_0(builder, stack)?,
        Instruction::Dconst_1 => dconst_1(builder, stack)?,
        Instruction::Bipush(v) => bipush(builder, stack, *v)?,
        Instruction::Sipush(v) => sipush(builder, stack, *v)?,
        Instruction::Ldc(idx) => emit_ldc(emit, builder, locals, stack, bci, u16::from(*idx))?,
        Instruction::Ldc_w(idx) | Instruction::Ldc2_w(idx) => {
            emit_ldc(emit, builder, locals, stack, bci, *idx)?;
        }
        Instruction::Iload(i) => iload(builder, locals, stack, *i)?,
        Instruction::Lload(i) => lload(builder, locals, stack, *i)?,
        Instruction::Fload(i) => fload(builder, locals, stack, *i)?,
        Instruction::Dload(i) => dload(builder, locals, stack, *i)?,
        Instruction::Aload(i) => {
            aload_ref(builder, locals, stack, *i)?;
            if let Some(&v) = stack.as_slice().last() {
                emit.barrier_elision.record_aload(usize::from(*i), v);
            }
        }
        Instruction::Iload_0 => iload_0(builder, locals, stack)?,
        Instruction::Iload_1 => iload_1(builder, locals, stack)?,
        Instruction::Iload_2 => iload_2(builder, locals, stack)?,
        Instruction::Iload_3 => iload_3(builder, locals, stack)?,
        Instruction::Lload_0 => lload_0(builder, locals, stack)?,
        Instruction::Lload_1 => lload_1(builder, locals, stack)?,
        Instruction::Lload_2 => lload_2(builder, locals, stack)?,
        Instruction::Lload_3 => lload_3(builder, locals, stack)?,
        Instruction::Fload_0 => fload_0(builder, locals, stack)?,
        Instruction::Fload_1 => fload_1(builder, locals, stack)?,
        Instruction::Fload_2 => fload_2(builder, locals, stack)?,
        Instruction::Fload_3 => fload_3(builder, locals, stack)?,
        Instruction::Dload_0 => dload_0(builder, locals, stack)?,
        Instruction::Dload_1 => dload_1(builder, locals, stack)?,
        Instruction::Dload_2 => dload_2(builder, locals, stack)?,
        Instruction::Dload_3 => dload_3(builder, locals, stack)?,
        Instruction::Aload_0 => {
            aload_ref_0(builder, locals, stack)?;
            if let Some(&v) = stack.as_slice().last() {
                emit.barrier_elision.record_aload(0, v);
            }
        }
        Instruction::Aload_1 => {
            aload_ref_1(builder, locals, stack)?;
            if let Some(&v) = stack.as_slice().last() {
                emit.barrier_elision.record_aload(1, v);
            }
        }
        Instruction::Aload_2 => {
            aload_ref_2(builder, locals, stack)?;
            if let Some(&v) = stack.as_slice().last() {
                emit.barrier_elision.record_aload(2, v);
            }
        }
        Instruction::Aload_3 => {
            aload_ref_3(builder, locals, stack)?;
            if let Some(&v) = stack.as_slice().last() {
                emit.barrier_elision.record_aload(3, v);
            }
        }
        Instruction::Iload_w(i) => iload_w(builder, locals, stack, *i)?,
        Instruction::Lload_w(i) => lload_w(builder, locals, stack, *i)?,
        Instruction::Fload_w(i) => fload_w(builder, locals, stack, *i)?,
        Instruction::Dload_w(i) => dload_w(builder, locals, stack, *i)?,
        Instruction::Aload_w(i) => {
            aload_ref_w(builder, locals, stack, *i)?;
            if let Some(&v) = stack.as_slice().last() {
                emit.barrier_elision.record_aload(usize::from(*i), v);
            }
        }

        // Inline flat array loads
        Instruction::Iaload => {
            emit_array_load(emit, builder, locals, stack, bci, ArrayElemKind::Int)?;
        }
        Instruction::Laload => {
            emit_array_load(emit, builder, locals, stack, bci, ArrayElemKind::Long)?;
        }
        Instruction::Faload => {
            emit_array_load(emit, builder, locals, stack, bci, ArrayElemKind::Float)?;
        }
        Instruction::Daload => {
            emit_array_load(emit, builder, locals, stack, bci, ArrayElemKind::Double)?;
        }
        Instruction::Aaload => {
            emit_array_load(emit, builder, locals, stack, bci, ArrayElemKind::Object)?;
        }
        Instruction::Baload => {
            emit_array_load(emit, builder, locals, stack, bci, ArrayElemKind::Byte)?;
        }
        Instruction::Caload => {
            emit_array_load(emit, builder, locals, stack, bci, ArrayElemKind::Char)?;
        }
        Instruction::Saload => {
            emit_array_load(emit, builder, locals, stack, bci, ArrayElemKind::Short)?;
        }

        Instruction::Istore(i) => istore(builder, locals, stack, *i)?,
        Instruction::Lstore(i) => lstore(builder, locals, stack, *i)?,
        Instruction::Fstore(i) => fstore(builder, locals, stack, *i)?,
        Instruction::Dstore(i) => dstore(builder, locals, stack, *i)?,
        Instruction::Astore(i) => {
            if let Some(&v) = stack.as_slice().last() {
                emit.barrier_elision.record_astore(usize::from(*i), v);
            }
            astore_ref(builder, locals, stack, *i)?;
        }
        Instruction::Istore_0 => istore_0(builder, locals, stack)?,
        Instruction::Istore_1 => istore_1(builder, locals, stack)?,
        Instruction::Istore_2 => istore_2(builder, locals, stack)?,
        Instruction::Istore_3 => istore_3(builder, locals, stack)?,
        Instruction::Lstore_0 => lstore_0(builder, locals, stack)?,
        Instruction::Lstore_1 => lstore_1(builder, locals, stack)?,
        Instruction::Lstore_2 => lstore_2(builder, locals, stack)?,
        Instruction::Lstore_3 => lstore_3(builder, locals, stack)?,
        Instruction::Fstore_0 => fstore_0(builder, locals, stack)?,
        Instruction::Fstore_1 => fstore_1(builder, locals, stack)?,
        Instruction::Fstore_2 => fstore_2(builder, locals, stack)?,
        Instruction::Fstore_3 => fstore_3(builder, locals, stack)?,
        Instruction::Dstore_0 => dstore_0(builder, locals, stack)?,
        Instruction::Dstore_1 => dstore_1(builder, locals, stack)?,
        Instruction::Dstore_2 => dstore_2(builder, locals, stack)?,
        Instruction::Dstore_3 => dstore_3(builder, locals, stack)?,
        Instruction::Astore_0 => {
            if let Some(&v) = stack.as_slice().last() {
                emit.barrier_elision.record_astore(0, v);
            }
            astore_ref_0(builder, locals, stack)?;
        }
        Instruction::Astore_1 => {
            if let Some(&v) = stack.as_slice().last() {
                emit.barrier_elision.record_astore(1, v);
            }
            astore_ref_1(builder, locals, stack)?;
        }
        Instruction::Astore_2 => {
            if let Some(&v) = stack.as_slice().last() {
                emit.barrier_elision.record_astore(2, v);
            }
            astore_ref_2(builder, locals, stack)?;
        }
        Instruction::Astore_3 => {
            if let Some(&v) = stack.as_slice().last() {
                emit.barrier_elision.record_astore(3, v);
            }
            astore_ref_3(builder, locals, stack)?;
        }
        Instruction::Istore_w(i) => istore_w(builder, locals, stack, *i)?,
        Instruction::Lstore_w(i) => lstore_w(builder, locals, stack, *i)?,
        Instruction::Fstore_w(i) => fstore_w(builder, locals, stack, *i)?,
        Instruction::Dstore_w(i) => dstore_w(builder, locals, stack, *i)?,
        Instruction::Astore_w(i) => {
            if let Some(&v) = stack.as_slice().last() {
                emit.barrier_elision.record_astore(usize::from(*i), v);
            }
            astore_ref_w(builder, locals, stack, *i)?;
        }

        // Inline flat array stores
        Instruction::Iastore => {
            emit_prim_array_store(emit, builder, locals, stack, bci, ArrayElemKind::Int)?;
        }
        Instruction::Lastore => {
            emit_prim_array_store(emit, builder, locals, stack, bci, ArrayElemKind::Long)?;
        }
        Instruction::Fastore => {
            emit_prim_array_store(emit, builder, locals, stack, bci, ArrayElemKind::Float)?;
        }
        Instruction::Dastore => {
            emit_prim_array_store(emit, builder, locals, stack, bci, ArrayElemKind::Double)?;
        }
        Instruction::Bastore => {
            emit_prim_array_store(emit, builder, locals, stack, bci, ArrayElemKind::Byte)?;
        }
        Instruction::Castore => {
            emit_prim_array_store(emit, builder, locals, stack, bci, ArrayElemKind::Char)?;
        }
        Instruction::Sastore => {
            emit_prim_array_store(emit, builder, locals, stack, bci, ArrayElemKind::Short)?;
        }
        Instruction::Aastore => emit_aastore(emit, builder, locals, stack, bci)?,

        Instruction::Pop => pop(stack)?,
        Instruction::Pop2 => pop2(builder, stack)?,
        Instruction::Dup => dup(stack)?,
        Instruction::Dup_x1 => dup_x1(stack)?,
        Instruction::Dup_x2 => dup_x2(builder, stack)?,
        Instruction::Dup2 => dup2(builder, stack)?,
        Instruction::Dup2_x1 => dup2_x1(builder, stack)?,
        Instruction::Dup2_x2 => dup2_x2(builder, stack)?,
        Instruction::Swap => swap(stack)?,

        Instruction::Iadd => iadd(builder, stack)?,
        Instruction::Ladd => ladd(builder, stack)?,
        Instruction::Fadd => fadd(builder, stack)?,
        Instruction::Dadd => dadd(builder, stack)?,
        Instruction::Isub => isub(builder, stack)?,
        Instruction::Lsub => lsub(builder, stack)?,
        Instruction::Fsub => fsub(builder, stack)?,
        Instruction::Dsub => dsub(builder, stack)?,
        Instruction::Imul => imul(builder, stack)?,
        Instruction::Lmul => lmul(builder, stack)?,
        Instruction::Fmul => fmul(builder, stack)?,
        Instruction::Dmul => dmul(builder, stack)?,
        Instruction::Idiv => emit_int_div_rem(emit, builder, locals, stack, bci, false)?,
        Instruction::Irem => emit_int_div_rem(emit, builder, locals, stack, bci, true)?,
        Instruction::Ldiv => emit_long_div_rem(emit, builder, locals, stack, bci, false)?,
        Instruction::Lrem => emit_long_div_rem(emit, builder, locals, stack, bci, true)?,
        Instruction::Fdiv => fdiv(builder, stack)?,
        Instruction::Ddiv => ddiv(builder, stack)?,
        Instruction::Frem => {
            let rhs = stack.pop_float(builder)?;
            let lhs = stack.pop_float(builder)?;
            let call = builder.ins().call(emit.helpers.frem, &[lhs, rhs]);
            let res = builder.inst_results(call)[0];
            stack.push_float(builder, res)?;
        }
        Instruction::Drem => {
            let rhs = stack.pop_double(builder)?;
            let lhs = stack.pop_double(builder)?;
            let call = builder.ins().call(emit.helpers.drem, &[lhs, rhs]);
            let res = builder.inst_results(call)[0];
            stack.push_double(builder, res)?;
        }
        Instruction::Ineg => ineg(builder, stack)?,
        Instruction::Lneg => lneg(builder, stack)?,
        Instruction::Fneg => fneg(builder, stack)?,
        Instruction::Dneg => dneg(builder, stack)?,
        Instruction::Ishl => ishl(builder, stack)?,
        Instruction::Lshl => lshl(builder, stack)?,
        Instruction::Ishr => ishr(builder, stack)?,
        Instruction::Lshr => lshr(builder, stack)?,
        Instruction::Iushr => iushr(builder, stack)?,
        Instruction::Lushr => lushr(builder, stack)?,
        Instruction::Iand => iand(builder, stack)?,
        Instruction::Land => land(builder, stack)?,
        Instruction::Ior => ior(builder, stack)?,
        Instruction::Lor => lor(builder, stack)?,
        Instruction::Ixor => ixor(builder, stack)?,
        Instruction::Lxor => lxor(builder, stack)?,
        Instruction::Iinc(idx, c) => iinc(builder, locals, *idx, *c)?,
        Instruction::Iinc_w(idx, c) => iinc_w(builder, locals, *idx, *c)?,

        Instruction::I2l => i2l(builder, stack)?,
        Instruction::I2f => i2f(builder, stack)?,
        Instruction::I2d => i2d(builder, stack)?,
        Instruction::L2i => l2i(builder, stack)?,
        Instruction::L2f => l2f(builder, stack)?,
        Instruction::L2d => l2d(builder, stack)?,
        Instruction::F2i => f2i(builder, stack)?,
        Instruction::F2l => f2l(builder, stack)?,
        Instruction::F2d => f2d(builder, stack)?,
        Instruction::D2i => d2i(builder, stack)?,
        Instruction::D2l => d2l(builder, stack)?,
        Instruction::D2f => d2f(builder, stack)?,
        Instruction::I2b => i2b(builder, stack)?,
        Instruction::I2c => i2c(builder, stack)?,
        Instruction::I2s => i2s(builder, stack)?,

        Instruction::Lcmp => lcmp(builder, stack)?,
        Instruction::Fcmpl => fcmpl(builder, stack)?,
        Instruction::Fcmpg => fcmpg(builder, stack)?,
        Instruction::Dcmpl => dcmpl(builder, stack)?,
        Instruction::Dcmpg => dcmpg(builder, stack)?,

        Instruction::Ifeq(a) => ifeq(builder, blocks, stack, bci, *a)?,
        Instruction::Ifne(a) => ifne(builder, blocks, stack, bci, *a)?,
        Instruction::Iflt(a) => iflt(builder, blocks, stack, bci, *a)?,
        Instruction::Ifge(a) => ifge(builder, blocks, stack, bci, *a)?,
        Instruction::Ifgt(a) => ifgt(builder, blocks, stack, bci, *a)?,
        Instruction::Ifle(a) => ifle(builder, blocks, stack, bci, *a)?,
        Instruction::If_icmpeq(a) => if_icmpeq(builder, blocks, stack, bci, *a)?,
        Instruction::If_icmpne(a) => if_icmpne(builder, blocks, stack, bci, *a)?,
        Instruction::If_icmplt(a) => if_icmplt(builder, blocks, stack, bci, *a)?,
        Instruction::If_icmpge(a) => if_icmpge(builder, blocks, stack, bci, *a)?,
        Instruction::If_icmpgt(a) => if_icmpgt(builder, blocks, stack, bci, *a)?,
        Instruction::If_icmple(a) => if_icmple(builder, blocks, stack, bci, *a)?,
        Instruction::If_acmpeq(a) => if_acmpeq(builder, blocks, stack, bci, *a)?,
        Instruction::If_acmpne(a) => if_acmpne(builder, blocks, stack, bci, *a)?,
        Instruction::Goto(a) => goto(builder, blocks, stack, bci, *a)?,
        Instruction::Goto_w(a) => goto_w(builder, blocks, stack, bci, *a)?,
        Instruction::Ifnull(a) => {
            if emit
                .ea_plan
                .scalar_non_null_branches
                .contains(&(emit.scope_id, bci))
            {
                let _ = stack.pop_object(builder)?;
                // Scalar-replaced object is provably non-null; `ifnull` is never taken.
                let next_pc = bci + instruction.byte_len(bci);
                if let Some(&fallthrough_block) = blocks.get(&next_pc) {
                    let args = stack.as_block_arguments();
                    builder.ins().jump(fallthrough_block, &args);
                }
            } else {
                ifnull(builder, blocks, stack, bci, *a)?;
            }
        }
        Instruction::Ifnonnull(a) => {
            if emit
                .ea_plan
                .scalar_non_null_branches
                .contains(&(emit.scope_id, bci))
            {
                let _ = stack.pop_object(builder)?;
                // Scalar-replaced object is provably non-null; `ifnonnull` is always taken.
                let target_pc = usize::try_from(i64::try_from(bci)? + i64::from(*a))?;
                let target_block = *blocks
                    .get(&target_pc)
                    .ok_or(InvalidBlockAddress(target_pc))?;
                let args = stack.as_block_arguments();
                builder.ins().jump(target_block, &args);
            } else {
                ifnonnull(builder, blocks, stack, bci, *a)?;
            }
        }
        Instruction::Tableswitch(ts) => tableswitch(builder, blocks, stack, bci, ts)?,
        Instruction::Lookupswitch(ls) => lookupswitch(builder, blocks, stack, bci, ls)?,

        Instruction::Ireturn => {
            let v = stack.pop_int(builder)?;
            // JVMS §6.5.ireturn: narrow sub-int return values according to method descriptor.
            let narrowed = match emit.return_base_type {
                Some(BaseType::Boolean) => builder.ins().band_imm_s(v, 1),
                Some(BaseType::Byte) => {
                    let b = builder.ins().ireduce(types::I8, v);
                    builder.ins().sextend(types::I32, b)
                }
                Some(BaseType::Char) => {
                    let c = builder.ins().ireduce(types::I16, v);
                    builder.ins().uextend(types::I32, c)
                }
                Some(BaseType::Short) => {
                    let s = builder.ins().ireduce(types::I16, v);
                    builder.ins().sextend(types::I32, s)
                }
                _ => v,
            };
            let raw = builder.ins().sextend(types::I64, narrowed);
            emit.return_emitted = true;
            builder
                .ins()
                .jump(emit.return_block, &[BlockArg::Value(raw)]);
        }
        Instruction::Lreturn => {
            let v = stack.pop_long(builder)?;
            emit.return_emitted = true;
            builder.ins().jump(emit.return_block, &[BlockArg::Value(v)]);
        }
        Instruction::Freturn => {
            let v = stack.pop_float(builder)?;
            let bits = builder.ins().bitcast(types::I32, MemFlagsData::new(), v);
            let raw = builder.ins().uextend(types::I64, bits);
            emit.return_emitted = true;
            builder
                .ins()
                .jump(emit.return_block, &[BlockArg::Value(raw)]);
        }
        Instruction::Dreturn => {
            let v = stack.pop_double(builder)?;
            let raw = builder.ins().bitcast(types::I64, MemFlagsData::new(), v);
            emit.return_emitted = true;
            builder
                .ins()
                .jump(emit.return_block, &[BlockArg::Value(raw)]);
        }
        Instruction::Areturn => {
            let v = stack.pop_object(builder)?;
            let raw = ptr_to_i64(builder, emit.ptr_type, v);
            emit.return_emitted = true;
            builder
                .ins()
                .jump(emit.return_block, &[BlockArg::Value(raw)]);
        }
        Instruction::Return => {
            if emit.emit_final_freeze {
                // JLS §17.5: freeze instance `final` fields before normal `<init>` exit so
                // weakly ordered architectures (AArch64 / RISC-V) cannot reorder final-field
                // stores past publication of `this`.
                builder.ins().fence();
            }
            let zero = builder.ins().iconst(types::I64, 0);
            emit.return_emitted = true;
            builder
                .ins()
                .jump(emit.return_block, &[BlockArg::Value(zero)]);
        }

        // Allocations
        Instruction::New(cp_idx) => emit_new(emit, builder, locals, stack, bci, *cp_idx)?,
        Instruction::Newarray(atype) => emit_newarray(emit, builder, locals, stack, bci, atype)?,
        Instruction::Anewarray(cp_idx) => {
            emit_anewarray(emit, builder, locals, stack, bci, *cp_idx)?;
        }
        Instruction::Multianewarray(cp_idx, dims) => {
            emit_multianewarray(emit, builder, locals, stack, bci, *cp_idx, *dims)?;
        }
        Instruction::Arraylength => emit_arraylength(emit, builder, locals, stack, bci)?,

        // Fields & Statics
        Instruction::Getfield(cp_idx) => emit_getfield(emit, builder, locals, stack, bci, *cp_idx)?,
        Instruction::Putfield(cp_idx) => emit_putfield(emit, builder, locals, stack, bci, *cp_idx)?,
        Instruction::Getstatic(cp_idx) => {
            emit_getstatic(emit, builder, locals, stack, bci, *cp_idx)?;
        }
        Instruction::Putstatic(cp_idx) => {
            emit_putstatic(emit, builder, locals, stack, bci, *cp_idx)?;
        }

        // Type Checks
        Instruction::Checkcast(cp_idx) => {
            emit_checkcast(emit, builder, locals, stack, bci, *cp_idx)?;
        }
        Instruction::Instanceof(cp_idx) => {
            emit_instanceof(emit, builder, locals, stack, bci, *cp_idx)?;
        }

        // Invocations
        Instruction::Invokestatic(_)
        | Instruction::Invokespecial(_)
        | Instruction::Invokevirtual(_)
        | Instruction::Invokeinterface(_, _) => {
            let target = CallTarget::from_instruction(instruction)
                .ok_or_else(|| UnsupportedInstruction(instruction.clone()))?;
            emit_invoke(emit, builder, locals, stack, bci, target)?;
        }
        Instruction::Invokedynamic(cp_idx) => {
            emit_invokedynamic(emit, builder, locals, stack, bci, *cp_idx)?;
        }

        // Monitors (with Escape-Analysis Lock Elision on provably thread-local `NoEscape` objects)
        Instruction::Monitorenter => {
            let obj = stack.pop_object(builder)?;
            if !emit
                .ea_plan
                .no_escape_lock_sites
                .contains(&(emit.scope_id, bci))
            {
                let refs = stack_live_refs(stack);
                emit.emit_null_check(builder, locals, &refs, obj, bci)?;
                let ctx_ptr = emit.ctx_ptr;
                let heap = emit.heap;
                let helper = emit.helpers.monitorenter;
                let shadow = emit.shadow;
                emit.begin_coop_site(builder);
                emit_inline_thin_monitorenter(
                    builder,
                    ctx_ptr,
                    heap,
                    obj,
                    bci,
                    helper,
                    |b| shadow.spill(b, locals, &refs, &[obj], bci),
                    |b, done| {
                        emit.emit_pending_exception_check(b, bci);
                        b.ins().jump(done, &[]);
                    },
                )?;
                let mon_cont = builder.create_block();
                builder.ins().jump(mon_cont, &[]);
                emit.finish_coop_site(builder, locals, stack, bci);
                builder.seal_block(mon_cont);
                builder.switch_to_block(mon_cont);
                emit.barrier_elision.on_safepoint_or_call();
            }
            emit.barrier_elision.record_non_null(obj);
        }
        Instruction::Monitorexit => {
            let obj = stack.pop_object(builder)?;
            if !emit
                .ea_plan
                .no_escape_lock_sites
                .contains(&(emit.scope_id, bci))
            {
                let refs = stack_live_refs(stack);
                emit.emit_null_check(builder, locals, &refs, obj, bci)?;
                let ctx_ptr = emit.ctx_ptr;
                let heap = emit.heap;
                let helper = emit.helpers.monitorexit;
                let shadow = emit.shadow;
                emit_inline_thin_monitorexit(
                    builder,
                    ctx_ptr,
                    heap,
                    obj,
                    bci,
                    helper,
                    |b| shadow.spill(b, locals, &refs, &[obj], bci),
                    |b, done| {
                        emit.emit_pending_exception_check(b, bci);
                        b.ins().jump(done, &[]);
                    },
                )?;
                emit.barrier_elision.on_safepoint_or_call();
            }
            emit.barrier_elision.record_non_null(obj);
        }

        // Exceptions
        Instruction::Athrow => {
            let exc = stack.pop_object(builder)?;
            let refs = stack_live_refs(stack);
            let leaf_prev = emit
                .shadow
                .spill_and_link(builder, locals, &refs, &[exc], bci)?;
            let bci_v = builder.ins().iconst(types::I32, bci as i64);
            let exc64 = ptr_to_i64(builder, emit.ptr_type, exc);
            builder
                .ins()
                .call(emit.helpers.athrow, &[emit.ctx_ptr, bci_v, exc64]);
            emit.shadow.unlink_if_leaf(builder, leaf_prev);
            emit.jump_to_throw(builder, bci);
        }

        Instruction::Wide => wide()?,
        Instruction::Breakpoint => breakpoint(builder, stack),
        Instruction::Impdep1 => impdep1(builder, stack),
        Instruction::Impdep2 => impdep2(builder, stack),

        _ => return Err(UnsupportedInstruction(instruction.clone())),
    }
    Ok(())
}

fn emit_int_div_rem(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    is_rem: bool,
) -> Result<()> {
    let rhs = stack.pop_int(builder)?;
    let lhs = stack.pop_int(builder)?;
    let refs = stack_live_refs(stack);

    let nz_block = builder.create_block();
    let zero_block = builder.create_block();
    builder.set_cold_block(zero_block);
    builder.ins().brif(rhs, nz_block, &[], zero_block, &[]);

    builder.switch_to_block(zero_block);
    let leaf_prev = emit
        .shadow
        .spill_and_link(builder, locals, &refs, &[], bci)?;
    let bci_v = builder.ins().iconst(types::I32, bci as i64);
    builder
        .ins()
        .call(emit.helpers.throw_arith, &[emit.ctx_ptr, bci_v]);
    emit.shadow.unlink_if_leaf(builder, leaf_prev);
    emit.jump_to_throw(builder, bci);

    builder.switch_to_block(nz_block);
    let is_min = builder
        .ins()
        .icmp_imm_s(IntCC::Equal, lhs, i64::from(i32::MIN));
    let is_m1 = builder.ins().icmp_imm_s(IntCC::Equal, rhs, -1);
    let is_ovf = builder.ins().band(is_min, is_m1);
    let ovf_block = builder.create_block();
    let normal_block = builder.create_block();
    let done_block = builder.create_block();
    builder.append_block_param(done_block, types::I32);
    builder
        .ins()
        .brif(is_ovf, ovf_block, &[], normal_block, &[]);

    builder.switch_to_block(ovf_block);
    let ovf_res = if is_rem {
        builder.ins().iconst(types::I32, 0)
    } else {
        builder.ins().iconst(types::I32, i64::from(i32::MIN))
    };
    builder.ins().jump(done_block, &[BlockArg::Value(ovf_res)]);

    builder.switch_to_block(normal_block);
    let norm_res = if is_rem {
        builder.ins().srem(lhs, rhs)
    } else {
        builder.ins().sdiv(lhs, rhs)
    };
    builder.ins().jump(done_block, &[BlockArg::Value(norm_res)]);

    builder.switch_to_block(done_block);
    let quot = builder.block_params(done_block)[0];
    stack.push_int(builder, quot)
}

fn emit_long_div_rem(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    stack: &mut OperandStack,
    bci: usize,
    is_rem: bool,
) -> Result<()> {
    let rhs = stack.pop_long(builder)?;
    let lhs = stack.pop_long(builder)?;
    let refs = stack_live_refs(stack);

    let nz_block = builder.create_block();
    let zero_block = builder.create_block();
    builder.set_cold_block(zero_block);
    builder.ins().brif(rhs, nz_block, &[], zero_block, &[]);

    builder.switch_to_block(zero_block);
    let leaf_prev = emit
        .shadow
        .spill_and_link(builder, locals, &refs, &[], bci)?;
    let bci_v = builder.ins().iconst(types::I32, bci as i64);
    builder
        .ins()
        .call(emit.helpers.throw_arith, &[emit.ctx_ptr, bci_v]);
    emit.shadow.unlink_if_leaf(builder, leaf_prev);
    emit.jump_to_throw(builder, bci);

    builder.switch_to_block(nz_block);
    let min_v = builder.ins().iconst(types::I64, i64::MIN);
    let is_min = builder.ins().icmp(IntCC::Equal, lhs, min_v);
    let is_m1 = builder.ins().icmp_imm_s(IntCC::Equal, rhs, -1);
    let is_ovf = builder.ins().band(is_min, is_m1);
    let ovf_block = builder.create_block();
    let normal_block = builder.create_block();
    let done_block = builder.create_block();
    builder.append_block_param(done_block, types::I64);
    builder
        .ins()
        .brif(is_ovf, ovf_block, &[], normal_block, &[]);

    builder.switch_to_block(ovf_block);
    let ovf_res = if is_rem {
        builder.ins().iconst(types::I64, 0)
    } else {
        min_v
    };
    builder.ins().jump(done_block, &[BlockArg::Value(ovf_res)]);

    builder.switch_to_block(normal_block);
    let norm_res = if is_rem {
        builder.ins().srem(lhs, rhs)
    } else {
        builder.ins().sdiv(lhs, rhs)
    };
    builder.ins().jump(done_block, &[BlockArg::Value(norm_res)]);

    builder.switch_to_block(done_block);
    let quot = builder.block_params(done_block)[0];
    stack.push_long(builder, quot)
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum ByteArraySource {
    Local(usize),
    InstanceField { owner_local: usize, cp_idx: u16 },
}

#[derive(Clone, Copy)]
enum CombinedByteArrayOp {
    LoadLe32 {
        arr_src: ByteArraySource,
        idx_local: usize,
        res_local: usize,
        end_ins_idx: usize,
    },
    LoadLe16 {
        arr_src: ByteArraySource,
        idx_local: usize,
        res_local: usize,
        unsigned: bool,
        end_ins_idx: usize,
    },
    StoreLe32 {
        arr_src: ByteArraySource,
        idx_local: usize,
        val_local: usize,
        end_ins_idx: usize,
    },
    StoreLe16 {
        arr_src: ByteArraySource,
        idx_local: usize,
        val_local: usize,
        end_ins_idx: usize,
    },
}

fn parse_aload(ins: &Instruction) -> Option<usize> {
    match *ins {
        Instruction::Aload_0 => Some(0),
        Instruction::Aload_1 => Some(1),
        Instruction::Aload_2 => Some(2),
        Instruction::Aload_3 => Some(3),
        Instruction::Aload(i) => Some(usize::from(i)),
        Instruction::Aload_w(i) => Some(usize::from(i)),
        _ => None,
    }
}

fn parse_iload(ins: &Instruction) -> Option<usize> {
    match *ins {
        Instruction::Iload_0 => Some(0),
        Instruction::Iload_1 => Some(1),
        Instruction::Iload_2 => Some(2),
        Instruction::Iload_3 => Some(3),
        Instruction::Iload(i) => Some(usize::from(i)),
        Instruction::Iload_w(i) => Some(usize::from(i)),
        _ => None,
    }
}

fn parse_istore(ins: &Instruction) -> Option<usize> {
    match *ins {
        Instruction::Istore_0 => Some(0),
        Instruction::Istore_1 => Some(1),
        Instruction::Istore_2 => Some(2),
        Instruction::Istore_3 => Some(3),
        Instruction::Istore(i) => Some(usize::from(i)),
        Instruction::Istore_w(i) => Some(usize::from(i)),
        _ => None,
    }
}

fn parse_iinc_one(ins: &Instruction) -> Option<usize> {
    match *ins {
        Instruction::Iinc(i, 1) => Some(usize::from(i)),
        Instruction::Iinc_w(i, 1) => Some(usize::from(i)),
        _ => None,
    }
}

fn parse_arr_source(instructions: &[Instruction], pos: usize) -> Option<(ByteArraySource, usize)> {
    let local = parse_aload(instructions.get(pos)?)?;
    if let Some(Instruction::Getfield(cp_idx)) = instructions.get(pos + 1) {
        Some((
            ByteArraySource::InstanceField {
                owner_local: local,
                cp_idx: *cp_idx,
            },
            pos + 2,
        ))
    } else {
        Some((ByteArraySource::Local(local), pos + 1))
    }
}

fn parse_arr_source_exact(
    instructions: &[Instruction],
    pos: usize,
    expected: ByteArraySource,
) -> Option<usize> {
    match expected {
        ByteArraySource::Local(l) => (parse_aload(instructions.get(pos)?)? == l).then_some(pos + 1),
        ByteArraySource::InstanceField {
            owner_local,
            cp_idx,
        } => {
            let l = parse_aload(instructions.get(pos)?)?;
            (l == owner_local
                && matches!(instructions.get(pos + 1), Some(Instruction::Getfield(c)) if *c == cp_idx))
                .then_some(pos + 2)
        }
    }
}

/// Parses one byte load (`arr[idx]` or `255 & arr[idx]` or `arr[idx] & 255`), returning
/// `(arr_src, idx_local, masked_u8, next_pos)`.
fn parse_byte_load(
    instructions: &[Instruction],
    pos: usize,
    expected_arr: Option<ByteArraySource>,
    expected_idx: Option<usize>,
) -> Option<(ByteArraySource, usize, bool, usize)> {
    // Form A: `sipush 255; <arr>; iload idx; baload; iand`
    if matches!(instructions.get(pos), Some(Instruction::Sipush(255))) {
        let (arr_src, p1) = if let Some(exp) = expected_arr {
            (exp, parse_arr_source_exact(instructions, pos + 1, exp)?)
        } else {
            parse_arr_source(instructions, pos + 1)?
        };
        let idx = parse_iload(instructions.get(p1)?)?;
        if expected_idx.is_some_and(|e| e != idx) {
            return None;
        }
        if matches!(instructions.get(p1 + 1), Some(Instruction::Baload))
            && matches!(instructions.get(p1 + 2), Some(Instruction::Iand))
        {
            return Some((arr_src, idx, true, p1 + 3));
        }
        return None;
    }
    // Form B: `<arr>; iload idx; baload; [sipush 255; iand]`
    let (arr_src, p1) = if let Some(exp) = expected_arr {
        (exp, parse_arr_source_exact(instructions, pos, exp)?)
    } else {
        parse_arr_source(instructions, pos)?
    };
    let idx = parse_iload(instructions.get(p1)?)?;
    if expected_idx.is_some_and(|e| e != idx) {
        return None;
    }
    if !matches!(instructions.get(p1 + 1), Some(Instruction::Baload)) {
        return None;
    }
    if matches!(instructions.get(p1 + 2), Some(Instruction::Sipush(255)))
        && matches!(instructions.get(p1 + 3), Some(Instruction::Iand))
    {
        Some((arr_src, idx, true, p1 + 4))
    } else {
        Some((arr_src, idx, false, p1 + 2))
    }
}

fn match_combined_byte_array_op(
    instructions: &[Instruction],
    start: usize,
) -> Option<CombinedByteArrayOp> {
    // 1. Try 4-byte / 2-byte little-endian `byte[]` load (with `iinc idx, 1`).
    if let Some((arr_src, idx_local, true, p0)) = parse_byte_load(instructions, start, None, None)
        && let Some(res_local) = instructions.get(p0).and_then(parse_istore)
        && res_local != idx_local
        && instructions.get(p0 + 1).and_then(parse_iinc_one) == Some(idx_local)
        && instructions.get(p0 + 2).and_then(parse_iload) == Some(res_local)
        && let Some((_, _, masked1, p1)) =
            parse_byte_load(instructions, p0 + 3, Some(arr_src), Some(idx_local))
        && matches!(instructions.get(p1), Some(Instruction::Bipush(8)))
        && matches!(instructions.get(p1 + 1), Some(Instruction::Ishl))
        && matches!(instructions.get(p1 + 2), Some(Instruction::Ior))
        && instructions.get(p1 + 3).and_then(parse_istore) == Some(res_local)
    {
        let end16 = p1 + 4;
        // Check if bytes 2 and 3 continue for a 4-byte LE load.
        if masked1
            && instructions.get(end16).and_then(parse_iinc_one) == Some(idx_local)
            && instructions.get(end16 + 1).and_then(parse_iload) == Some(res_local)
            && let Some((_, _, true, p2)) =
                parse_byte_load(instructions, end16 + 2, Some(arr_src), Some(idx_local))
            && matches!(instructions.get(p2), Some(Instruction::Bipush(16)))
            && matches!(instructions.get(p2 + 1), Some(Instruction::Ishl))
            && matches!(instructions.get(p2 + 2), Some(Instruction::Ior))
            && instructions.get(p2 + 3).and_then(parse_istore) == Some(res_local)
            && instructions.get(p2 + 4).and_then(parse_iinc_one) == Some(idx_local)
            && instructions.get(p2 + 5).and_then(parse_iload) == Some(res_local)
            && let Some((_, _, _, p3)) =
                parse_byte_load(instructions, p2 + 6, Some(arr_src), Some(idx_local))
            && matches!(instructions.get(p3), Some(Instruction::Bipush(24)))
            && matches!(instructions.get(p3 + 1), Some(Instruction::Ishl))
            && matches!(instructions.get(p3 + 2), Some(Instruction::Ior))
            && instructions.get(p3 + 3).and_then(parse_istore) == Some(res_local)
        {
            return Some(CombinedByteArrayOp::LoadLe32 {
                arr_src,
                idx_local,
                res_local,
                end_ins_idx: p3 + 4,
            });
        }
        return Some(CombinedByteArrayOp::LoadLe16 {
            arr_src,
            idx_local,
            res_local,
            unsigned: masked1,
            end_ins_idx: end16,
        });
    }

    // 2. Try 4-byte / 2-byte little-endian `byte[]` store (with `iinc idx, 1`).
    if let Some((arr_src, p0)) = parse_arr_source(instructions, start)
        && let Some(idx_local) = instructions.get(p0).and_then(parse_iload)
        && let Some(val_local) = instructions.get(p0 + 1).and_then(parse_iload)
        && idx_local != val_local
        && matches!(instructions.get(p0 + 2), Some(Instruction::I2b))
        && matches!(instructions.get(p0 + 3), Some(Instruction::Bastore))
        && instructions.get(p0 + 4).and_then(parse_iinc_one) == Some(idx_local)
    {
        let p_step1 = p0 + 5;
        // 4-byte store: `iload val; bipush 8; ishr; istore val; <arr>; iload idx; iload val; i2b; bastore` x3
        let mut cur = p_step1;
        let mut ok32 = true;
        for step in 0..3 {
            if step > 0 {
                if instructions.get(cur).and_then(parse_iinc_one) != Some(idx_local) {
                    ok32 = false;
                    break;
                }
                cur += 1;
            }
            if instructions.get(cur).and_then(parse_iload) != Some(val_local)
                || !matches!(instructions.get(cur + 1), Some(Instruction::Bipush(8)))
                || !matches!(instructions.get(cur + 2), Some(Instruction::Ishr))
                || instructions.get(cur + 3).and_then(parse_istore) != Some(val_local)
            {
                ok32 = false;
                break;
            }
            let Some(after_arr) = parse_arr_source_exact(instructions, cur + 4, arr_src) else {
                ok32 = false;
                break;
            };
            if instructions.get(after_arr).and_then(parse_iload) != Some(idx_local)
                || instructions.get(after_arr + 1).and_then(parse_iload) != Some(val_local)
                || !matches!(instructions.get(after_arr + 2), Some(Instruction::I2b))
                || !matches!(instructions.get(after_arr + 3), Some(Instruction::Bastore))
            {
                ok32 = false;
                break;
            }
            cur = after_arr + 4;
        }
        if ok32 {
            return Some(CombinedByteArrayOp::StoreLe32 {
                arr_src,
                idx_local,
                val_local,
                end_ins_idx: cur,
            });
        }
        // 2-byte store: `<arr>; iload idx; iload val; bipush 8; ishr; i2b; bastore`
        if let Some(after_arr) = parse_arr_source_exact(instructions, p_step1, arr_src)
            && instructions.get(after_arr).and_then(parse_iload) == Some(idx_local)
            && instructions.get(after_arr + 1).and_then(parse_iload) == Some(val_local)
            && matches!(
                instructions.get(after_arr + 2),
                Some(Instruction::Bipush(8))
            )
            && matches!(instructions.get(after_arr + 3), Some(Instruction::Ishr))
            && matches!(instructions.get(after_arr + 4), Some(Instruction::I2b))
            && matches!(instructions.get(after_arr + 5), Some(Instruction::Bastore))
        {
            return Some(CombinedByteArrayOp::StoreLe16 {
                arr_src,
                idx_local,
                val_local,
                end_ins_idx: after_arr + 6,
            });
        }
    }

    None
}

#[expect(
    clippy::too_many_arguments,
    reason = "peephole combiner lowers multi-byte little-endian byte[] idioms with exact OOB fallback"
)]
fn try_emit_combined_byte_array_access(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    blocks: &AHashMap<usize, Block>,
    working_blocks: &AHashMap<usize, Block>,
    locals: &LocalVariables,
    instructions: &[Instruction],
    pc_of_ins: &[usize],
    ins_idx: usize,
) -> Result<Option<usize>> {
    let Some(op) = match_combined_byte_array_op(instructions, ins_idx) else {
        return Ok(None);
    };
    let (arr_src, idx_local, width, end_ins_idx, is_store) = match op {
        CombinedByteArrayOp::LoadLe32 {
            arr_src,
            idx_local,
            end_ins_idx,
            ..
        } => (arr_src, idx_local, 4i64, end_ins_idx, false),
        CombinedByteArrayOp::LoadLe16 {
            arr_src,
            idx_local,
            end_ins_idx,
            ..
        } => (arr_src, idx_local, 2i64, end_ins_idx, false),
        CombinedByteArrayOp::StoreLe32 {
            arr_src,
            idx_local,
            end_ins_idx,
            ..
        } => (arr_src, idx_local, 4i64, end_ins_idx, true),
        CombinedByteArrayOp::StoreLe16 {
            arr_src,
            idx_local,
            end_ins_idx,
            ..
        } => (arr_src, idx_local, 2i64, end_ins_idx, true),
    };
    // Require straight-line interior with zero internal block leaders.
    if (ins_idx + 1..end_ins_idx).any(|k| blocks.contains_key(&pc_of_ins[k])) {
        return Ok(None);
    }

    // For instance-field sources, require a compile-time resolved non-volatile `byte[]` field.
    let field_info = match arr_src {
        ByteArraySource::Local(_) => None,
        ByteArraySource::InstanceField {
            owner_local,
            cp_idx,
        } => {
            let desc = crate::instruction::resolve_field_descriptor(emit.constant_pool, cp_idx)?;
            if desc.as_bytes() != b"[B" {
                return Ok(None);
            }
            let Some(resolved) = emit
                .inliner
                .resolve_instance_field(emit.declaring_class_ptr, cp_idx)
            else {
                return Ok(None);
            };
            if resolved.is_volatile {
                return Ok(None);
            }
            if let Some(owner) = resolved.owner {
                emit.ic_table.retain_owner(owner);
            }
            Some((owner_local, resolved.byte_offset as i32))
        }
    };

    let saved_facts = emit.barrier_elision.snapshot_immutable();
    let saved_cha_epoch = emit.barrier_elision.is_cha_epoch_verified();
    let idx = locals.get_int(builder, idx_local)?;

    let fast_block = builder.create_block();
    let slow_block = builder.create_block();
    let after_block = builder.create_block();
    builder.set_cold_block(slow_block);

    // Resolve `arr` safely: any null owner or null array jumps straight into `slow_block` so the
    // original bytecodes throw the exact JVMS NPE at the exact bytecode offset.
    let (arr_val, known_byte_array) = if let Some((owner_local, field_off)) = field_info {
        let owner = locals.get_object(builder, owner_local)?;
        if !emit.barrier_elision.is_known_non_null(owner) {
            let owner_ok = builder.create_block();
            builder.ins().brif(owner, owner_ok, &[], slow_block, &[]);
            builder.seal_block(owner_ok);
            builder.switch_to_block(owner_ok);
        }
        let arr = if let Some(cached) = emit.barrier_elision.known_field_load(owner, field_off) {
            cached
        } else {
            builder
                .ins()
                .load(emit.ptr_type, MemFlagsData::trusted(), owner, field_off)
        };
        (arr, true)
    } else {
        let ByteArraySource::Local(arr_local) = arr_src else {
            return Ok(None);
        };
        let arr = locals.get_object(builder, arr_local)?;
        let is_ba = emit.barrier_elision.known_type_id(arr) == Some(emit.heap.type_id_byte_array);
        (arr, is_ba)
    };

    if !emit.barrier_elision.is_known_non_null(arr_val) {
        let arr_ok = builder.create_block();
        builder.ins().brif(arr_val, arr_ok, &[], slow_block, &[]);
        builder.seal_block(arr_ok);
        builder.switch_to_block(arr_ok);
    }

    // For `bastore` on an unverified local array, confirm `type_id == byte[]` (boolean[] masks & 1).
    if is_store && !known_byte_array {
        let tid = builder.ins().load(
            types::I32,
            MemFlagsData::trusted().with_readonly(true),
            arr_val,
            emit.heap.type_id_offset as i32,
        );
        let is_ba =
            builder
                .ins()
                .icmp_imm_s(IntCC::Equal, tid, i64::from(emit.heap.type_id_byte_array));
        let ba_ok = builder.create_block();
        builder.ins().brif(is_ba, ba_ok, &[], slow_block, &[]);
        builder.seal_block(ba_ok);
        builder.switch_to_block(ba_ok);
    }

    // Overflow-proof combined range check: `idx <_u len && (len - idx) >=_u width`.
    let len = if let Some(cached) = emit.barrier_elision.known_array_length(arr_val) {
        cached
    } else {
        builder.ins().load(
            types::I32,
            MemFlagsData::trusted().with_readonly(true),
            arr_val,
            emit.heap.aux_offset as i32,
        )
    };
    let in_len = builder.ins().icmp(IntCC::UnsignedLessThan, idx, len);
    let rem = builder.ins().isub(len, idx);
    let has_width = builder
        .ins()
        .icmp_imm_s(IntCC::UnsignedGreaterThanOrEqual, rem, width);
    let in_bounds = builder.ins().band(in_len, has_width);
    builder
        .ins()
        .brif(in_bounds, fast_block, &[], slow_block, &[]);
    builder.seal_block(fast_block);
    builder.seal_block(slow_block);

    // Fast path: single unaligned little-endian 16-bit or 32-bit linear-memory load/store.
    builder.switch_to_block(fast_block);
    let idx_ptr = i32_to_ptr_unsigned(builder, emit.ptr_type, idx);
    let elem_addr = builder.ins().iadd(arr_val, idx_ptr);
    let hdr_off = emit.heap.header_size as i32;
    match op {
        CombinedByteArrayOp::LoadLe32 {
            idx_local,
            res_local,
            ..
        } => {
            let loaded =
                builder
                    .ins()
                    .load(types::I32, MemFlagsData::trusted(), elem_addr, hdr_off);
            let next_idx = builder.ins().iadd_imm_s(idx, 3);
            locals.set_int(builder, idx_local, next_idx)?;
            locals.set_int(builder, res_local, loaded)?;
        }
        CombinedByteArrayOp::LoadLe16 {
            idx_local,
            res_local,
            unsigned,
            ..
        } => {
            let loaded = if unsigned {
                builder
                    .ins()
                    .uload16(types::I32, MemFlagsData::trusted(), elem_addr, hdr_off)
            } else {
                builder
                    .ins()
                    .sload16(types::I32, MemFlagsData::trusted(), elem_addr, hdr_off)
            };
            let next_idx = builder.ins().iadd_imm_s(idx, 1);
            locals.set_int(builder, idx_local, next_idx)?;
            locals.set_int(builder, res_local, loaded)?;
        }
        CombinedByteArrayOp::StoreLe32 {
            idx_local,
            val_local,
            ..
        } => {
            let val = locals.get_int(builder, val_local)?;
            builder
                .ins()
                .store(MemFlagsData::trusted(), val, elem_addr, hdr_off);
            let next_idx = builder.ins().iadd_imm_s(idx, 3);
            let next_val = builder.ins().sshr_imm_s(val, 24);
            locals.set_int(builder, idx_local, next_idx)?;
            locals.set_int(builder, val_local, next_val)?;
        }
        CombinedByteArrayOp::StoreLe16 {
            idx_local,
            val_local,
            ..
        } => {
            let val = locals.get_int(builder, val_local)?;
            builder
                .ins()
                .istore16(MemFlagsData::trusted(), val, elem_addr, hdr_off);
            let next_idx = builder.ins().iadd_imm_s(idx, 1);
            locals.set_int(builder, idx_local, next_idx)?;
        }
    }
    builder.ins().jump(after_block, &[]);

    // Cold fallback: emit exact original byte-by-byte instructions so null checks, OOB indices,
    // and partial writes before `AIOOBE` match JVMS semantics bit-for-bit.
    builder.switch_to_block(slow_block);
    emit.barrier_elision.restore_from_dominator(&saved_facts);
    let prev_cold = emit.in_cold_bytecode;
    emit.in_cold_bytecode = true;
    let mut slow_stack = OperandStack::with_capacity_and_ptr(8, emit.ptr_type);
    for k in ins_idx..end_ins_idx {
        emit_instruction(
            emit,
            builder,
            working_blocks,
            locals,
            &mut slow_stack,
            pc_of_ins[k],
            &instructions[k],
        )?;
    }
    emit.in_cold_bytecode = prev_cold;
    builder.ins().jump(after_block, &[]);

    builder.seal_block(after_block);
    builder.switch_to_block(after_block);
    emit.barrier_elision.restore_from_dominator(&saved_facts);
    if saved_cha_epoch {
        emit.barrier_elision.record_cha_epoch_verified();
    }
    Ok(Some(end_ins_idx))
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
fn populate_direct_exception_handlers(
    emit: &mut EmitCtx<'_>,
    blocks: &AHashMap<usize, Block>,
    instructions: &[Instruction],
    pc_of_ins: &[usize],
) {
    let mut unused_cache: AHashMap<usize, bool> = AHashMap::default();
    let mut is_unused = |handler_pc: usize| -> bool {
        *unused_cache.entry(handler_pc).or_insert_with(|| {
            is_handler_exc_unused(instructions, pc_of_ins, &emit.shadow.liveness, handler_pc)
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
                if is_unused(hpc)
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
                if is_unused(hpc)
                    && let Some(&blk) = blocks.get(&hpc)
                {
                    emit.direct_aioobe_handlers.insert(bci, blk);
                }
                break;
            }
        }
    }
}
