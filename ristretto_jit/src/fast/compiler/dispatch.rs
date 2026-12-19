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
    EmitCtx, ImmutableFacts, PendingSafepoint, emit_inline_thin_monitorenter,
    emit_inline_thin_monitorexit,
};
use crate::Error::{InternalError, InvalidBlockAddress, UnsupportedInstruction};
use crate::Result;
use crate::control_flow_graph::{InstructionControlFlow, StackType};
use crate::fast::abi::{FastJitContext, FastValueKind};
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
    let cfg = BytecodeCfg::analyze(instructions, blocks, emit.exception_table)?;
    if emit.scope_id == 0 && !emit.has_monitors && emit.ea_plan.scalar_allocs.is_empty() {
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
            );
        }
    }
    let entry_facts = emit.barrier_elision.snapshot_immutable();
    let mut block_exit_facts: AHashMap<usize, ImmutableFacts> = AHashMap::default();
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
    let mut block_is_terminated = false;
    let mut cur_block_pc = 0usize;
    let mut active_checked_loop: Option<usize> = None;

    let pc_of_ins: Vec<usize> = Instruction::with_offsets(instructions)
        .map(|(pc, _)| pc)
        .collect();

    for (ins_idx, (bci, instruction)) in Instruction::with_offsets(instructions).enumerate() {
        if let Some(a) = analysis
            && !a.reachable[ins_idx]
        {
            block_is_terminated = true;
            continue;
        }
        if let Some(&block) = blocks.get(&bci) {
            if bci != 0 {
                block_exit_facts.insert(cur_block_pc, emit.barrier_elision.snapshot_immutable());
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
                builder.switch_to_block(block);
                if analysis.is_some_and(|a| !a.is_hot[ins_idx]) {
                    builder.set_cold_block(block);
                }
                stack.reset(builder)?;
                let dom_facts = cfg
                    .idom_pc(bci)
                    .and_then(|dom_pc| block_exit_facts.get(&dom_pc))
                    .unwrap_or(&entry_facts);
                emit.barrier_elision.restore_from_dominator(dom_facts);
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
                    if cfg.single_pred_pc(next_pc) == Some(cur_block_pc) {
                        edge_non_null.insert(next_pc, val);
                    }
                }
            }
            Instruction::Ifnonnull(off) => {
                if let Some(&val) = stack.as_slice().last()
                    && let Ok(target_pc) = usize::try_from(i64::try_from(bci)? + i64::from(*off))
                    && cfg.single_pred_pc(target_pc) == Some(cur_block_pc)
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

        let dom_facts = cfg
            .idom_pc(vl.header_pc)
            .and_then(|dom_pc| block_exit_facts.get(&dom_pc))
            .unwrap_or(&entry_facts);
        let mut fast_working_blocks = outside_blocks.clone();
        for (&pc, &blk) in &fast_blocks {
            fast_working_blocks.insert(pc, blk);
        }

        let mut fast_stack = OperandStack::with_capacity(stack.capacity());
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
        builder
            .ins()
            .brif(flag, cold_poll, &[], sp.real_block, &block_args);

        builder.switch_to_block(cold_poll);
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
        builder.ins().jump(sp.real_block, &block_args);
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
        _ => raw,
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
        FastValueKind::Long | FastValueKind::Object => val,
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
        Instruction::Aload(i) => aload_ref(builder, locals, stack, *i)?,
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
        Instruction::Aload_0 => aload_ref_0(builder, locals, stack)?,
        Instruction::Aload_1 => aload_ref_1(builder, locals, stack)?,
        Instruction::Aload_2 => aload_ref_2(builder, locals, stack)?,
        Instruction::Aload_3 => aload_ref_3(builder, locals, stack)?,
        Instruction::Iload_w(i) => iload_w(builder, locals, stack, *i)?,
        Instruction::Lload_w(i) => lload_w(builder, locals, stack, *i)?,
        Instruction::Fload_w(i) => fload_w(builder, locals, stack, *i)?,
        Instruction::Dload_w(i) => dload_w(builder, locals, stack, *i)?,
        Instruction::Aload_w(i) => aload_ref_w(builder, locals, stack, *i)?,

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
        Instruction::Astore(i) => astore_ref(builder, locals, stack, *i)?,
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
        Instruction::Astore_0 => astore_ref_0(builder, locals, stack)?,
        Instruction::Astore_1 => astore_ref_1(builder, locals, stack)?,
        Instruction::Astore_2 => astore_ref_2(builder, locals, stack)?,
        Instruction::Astore_3 => astore_ref_3(builder, locals, stack)?,
        Instruction::Istore_w(i) => istore_w(builder, locals, stack, *i)?,
        Instruction::Lstore_w(i) => lstore_w(builder, locals, stack, *i)?,
        Instruction::Fstore_w(i) => fstore_w(builder, locals, stack, *i)?,
        Instruction::Dstore_w(i) => dstore_w(builder, locals, stack, *i)?,
        Instruction::Astore_w(i) => astore_ref_w(builder, locals, stack, *i)?,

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
            emit.return_emitted = true;
            builder.ins().jump(emit.return_block, &[BlockArg::Value(v)]);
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
            builder
                .ins()
                .call(emit.helpers.athrow, &[emit.ctx_ptr, bci_v, exc]);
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
) -> Result<()> {
    let v = kind.value(builder, bits);
    match kind {
        FieldKind::Int => stack.push_int(builder, v),
        FieldKind::Long => stack.push_long(builder, v),
        FieldKind::Float => stack.push_float(builder, v),
        FieldKind::Double => stack.push_double(builder, v),
        FieldKind::Object => stack.push_object(builder, v),
    }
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
        FastValueKind::Object => stack.push_object(builder, bits),
    }
}
