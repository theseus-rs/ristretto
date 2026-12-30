//! Pre-loop range-check guard emission, hoisted loop-invariant field loading, and unchecked fast
//! loop lowering for versioned counted loops.

use super::super::cfg_analysis::{
    ArraySource, BytecodeCfg, LoopBound, LoopStep, VersionedCountedLoop,
};
use super::super::pipeline::BytecodeAnalysis;
use super::super::{EmitCtx, ImmutableFacts, PendingSafepoint};
use super::if_convert::{try_emit_fused_cmp_branch, try_emit_standalone_if_convert};
use super::instructions::emit_instruction;
use super::loop_opt::try_emit_optimized_counted_loop;
use crate::Error::InvalidBlockAddress;
use crate::Result;
use crate::control_flow_graph::InstructionControlFlow;
use crate::fast::abi::FastFieldKind;
use crate::local_variables::LocalVariables;
use crate::operand_stack::OperandStack;
use ahash::{AHashMap, AHashSet};
use cranelift::codegen::ir::MemFlagsData;
use cranelift::prelude::*;
use ristretto_classfile::attributes::Instruction;

fn load_hoisted_field_on_value(
    emit: &EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    fast_dom_facts: &mut ImmutableFacts,
    obj: Value,
    byte_offset: i32,
    kind: FastFieldKind,
    checked_header: Block,
) -> Value {
    if !fast_dom_facts.known_non_null.contains(&obj) {
        let non_null_blk = builder.create_block();
        builder
            .ins()
            .brif(obj, non_null_blk, &[], checked_header, &[]);
        builder.switch_to_block(non_null_blk);
        fast_dom_facts.known_non_null.insert(obj);
    }
    if let Some(&cached) = fast_dom_facts.immutable_fields.get(&(obj, byte_offset)) {
        return cached;
    }
    let flags = MemFlagsData::trusted();
    let loaded = match kind {
        FastFieldKind::Boolean | FastFieldKind::Byte => {
            builder.ins().sload8(types::I32, flags, obj, byte_offset)
        }
        FastFieldKind::Char => builder.ins().uload16(types::I32, flags, obj, byte_offset),
        FastFieldKind::Short => builder.ins().sload16(types::I32, flags, obj, byte_offset),
        FastFieldKind::Int => builder.ins().load(types::I32, flags, obj, byte_offset),
        FastFieldKind::Long => builder.ins().load(types::I64, flags, obj, byte_offset),
        FastFieldKind::Float => builder.ins().load(types::F32, flags, obj, byte_offset),
        FastFieldKind::Double => builder.ins().load(types::F64, flags, obj, byte_offset),
        FastFieldKind::Reference => builder.ins().load(emit.ptr_type, flags, obj, byte_offset),
    };
    fast_dom_facts
        .immutable_fields
        .insert((obj, byte_offset), loaded);
    loaded
}

#[expect(
    clippy::too_many_arguments,
    reason = "hoisted field loader threads builder, locals, dominator facts, and fallback target"
)]
fn load_hoisted_instance_field(
    emit: &EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    fast_dom_facts: &mut ImmutableFacts,
    obj_local: usize,
    byte_offset: i32,
    kind: FastFieldKind,
    checked_header: Block,
) -> Result<Value> {
    let obj = locals.get_object(builder, obj_local)?;
    Ok(load_hoisted_field_on_value(
        emit,
        builder,
        fast_dom_facts,
        obj,
        byte_offset,
        kind,
        checked_header,
    ))
}

fn load_array_source(
    emit: &EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    fast_dom_facts: &mut ImmutableFacts,
    source: ArraySource,
    checked_header: Block,
) -> Result<Value> {
    match source {
        ArraySource::Local(arr_local) => locals.get_object(builder, arr_local),
        ArraySource::Field {
            obj_local,
            byte_offset,
        } => load_hoisted_instance_field(
            emit,
            builder,
            locals,
            fast_dom_facts,
            obj_local,
            byte_offset,
            FastFieldKind::Reference,
            checked_header,
        ),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "versioned loop guard emits null, bounds, and hoisted field/array checks"
)]
#[expect(
    clippy::too_many_lines,
    reason = "handles bound/step overflow guards, affine ranges, and hoisted field/array checks"
)]
pub(super) fn emit_versioned_loop_guard(
    emit: &EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    locals: &LocalVariables,
    vl: &VersionedCountedLoop,
    guard_block: Block,
    checked_header: Block,
    post_guard_block: Block,
    dom_facts: &ImmutableFacts,
) -> Result<(Value, ImmutableFacts)> {
    let mut fast_dom_facts = dom_facts.clone();
    builder.switch_to_block(guard_block);
    let init = locals.get_int(builder, vl.iv_local)?;
    let limit = match vl.bound {
        LoopBound::Local(l) => locals.get_int(builder, l)?,
        LoopBound::Const(c) => builder.ins().iconst(types::I32, i64::from(c)),
        LoopBound::ArrayLength(arr_l) => {
            let arr = locals.get_object(builder, arr_l)?;
            if !fast_dom_facts.known_non_null.contains(&arr) {
                let non_null_blk = builder.create_block();
                builder
                    .ins()
                    .brif(arr, non_null_blk, &[], checked_header, &[]);
                builder.switch_to_block(non_null_blk);
                fast_dom_facts.known_non_null.insert(arr);
            }
            if let Some(&cached_len) = fast_dom_facts.known_array_length.get(&arr) {
                cached_len
            } else {
                let loaded = builder.ins().load(
                    types::I32,
                    MemFlagsData::trusted().with_readonly(true),
                    arr,
                    emit.heap.aux_offset as i32,
                );
                fast_dom_facts.known_array_length.insert(arr, loaded);
                loaded
            }
        }
        LoopBound::InstanceField {
            obj_local,
            byte_offset,
        } => load_hoisted_instance_field(
            emit,
            builder,
            locals,
            &mut fast_dom_facts,
            obj_local,
            byte_offset,
            FastFieldKind::Int,
            checked_header,
        )?,
        LoopBound::NestedInstanceField {
            obj_local,
            outer_offset,
            inner_offset,
        } => {
            let outer = load_hoisted_instance_field(
                emit,
                builder,
                locals,
                &mut fast_dom_facts,
                obj_local,
                outer_offset,
                FastFieldKind::Reference,
                checked_header,
            )?;
            load_hoisted_field_on_value(
                emit,
                builder,
                &mut fast_dom_facts,
                outer,
                inner_offset,
                FastFieldKind::Int,
                checked_header,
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

    let has_affine = vl
        .guarded_arrays
        .iter()
        .any(|g| g.iv_scale != 1 || g.inv_count != 0);
    let need_tight_last = has_affine || vl.guarded_arrays.iter().any(|g| g.max_off > 0);

    let last_iv64 = match vl.step {
        LoopStep::Const(1) if vl.strict_lt => max_iv64,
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
            if need_tight_last && s > 1 && (s as u32).is_power_of_two() {
                let span = builder.ins().isub(max_iv64, init64);
                let aligned = builder.ins().band_imm_s(span, -i64::from(s));
                builder.ins().iadd(init64, aligned)
            } else {
                max_iv64
            }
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
            if need_tight_last {
                let step_m1 = builder.ins().iadd_imm_s(step64, -1);
                let is_pow2_bits = builder.ins().band(step64, step_m1);
                let is_pow2 = builder.ins().icmp_imm_s(IntCC::Equal, is_pow2_bits, 0);
                let span = builder.ins().isub(max_iv64, init64);
                let neg_step = builder.ins().ineg(step64);
                let aligned = builder.ins().band(span, neg_step);
                let exact_last = builder.ins().iadd(init64, aligned);
                builder.ins().select(is_pow2, exact_last, max_iv64)
            } else {
                max_iv64
            }
        }
        LoopStep::ScaledLocal { scale, local } => {
            let step_val = locals.get_int(builder, local)?;
            let step_pos = builder
                .ins()
                .icmp_imm_s(IntCC::SignedGreaterThan, step_val, 0);
            let step64 = builder.ins().sextend(types::I64, step_val);
            let scaled64 = builder.ins().imul_imm_s(step64, i64::from(scale));
            let scaled_fits = builder.ins().icmp_imm_s(
                IntCC::SignedLessThanOrEqual,
                scaled64,
                i64::from(i32::MAX),
            );
            let max_next = builder.ins().iadd(max_iv64, scaled64);
            let no_ovf = builder.ins().icmp_imm_s(
                IntCC::SignedLessThanOrEqual,
                max_next,
                i64::from(i32::MAX),
            );
            let ok1 = builder.ins().band(step_pos, scaled_fits);
            let step_ok = builder.ins().band(ok1, no_ovf);
            let next_blk = builder.create_block();
            builder
                .ins()
                .brif(step_ok, next_blk, &[], checked_header, &[]);
            builder.switch_to_block(next_blk);
            if need_tight_last {
                let step_m1 = builder.ins().iadd_imm_s(scaled64, -1);
                let is_pow2_bits = builder.ins().band(scaled64, step_m1);
                let is_pow2 = builder.ins().icmp_imm_s(IntCC::Equal, is_pow2_bits, 0);
                let span = builder.ins().isub(max_iv64, init64);
                let neg_step = builder.ins().ineg(scaled64);
                let aligned = builder.ins().band(span, neg_step);
                let exact_last = builder.ins().iadd(init64, aligned);
                builder.ins().select(is_pow2, exact_last, max_iv64)
            } else {
                max_iv64
            }
        }
    };

    let mut checked_inv_locals: AHashMap<usize, Value> = AHashMap::default();
    let mut combined_ok = if has_affine {
        const HALF_SAFE: i64 = 1i64 << 25;
        const SPAN_SAFE: i64 = 1i64 << 26;
        let init_shifted = builder.ins().iadd_imm_s(init64, HALF_SAFE);
        let init_safe = builder
            .ins()
            .icmp_imm_u(IntCC::UnsignedLessThan, init_shifted, SPAN_SAFE);
        let max_shifted = builder.ins().iadd_imm_s(last_iv64, HALF_SAFE);
        let max_safe = builder
            .ins()
            .icmp_imm_u(IntCC::UnsignedLessThan, max_shifted, SPAN_SAFE);
        let mut all_safe = builder.ins().band(init_safe, max_safe);
        for g in &vl.guarded_arrays {
            for &(loc, _) in &g.inv_terms[..usize::from(g.inv_count)] {
                if !checked_inv_locals.contains_key(&loc) {
                    let v32 = locals.get_int(builder, loc)?;
                    let v64 = builder.ins().sextend(types::I64, v32);
                    let shifted = builder.ins().iadd_imm_s(v64, HALF_SAFE);
                    let ok = builder
                        .ins()
                        .icmp_imm_u(IntCC::UnsignedLessThan, shifted, SPAN_SAFE);
                    all_safe = builder.ins().band(all_safe, ok);
                    checked_inv_locals.insert(loc, v64);
                }
            }
        }
        Some(all_safe)
    } else {
        None
    };

    let all_zero_off_strict = vl.strict_lt
        && !has_affine
        && vl
            .guarded_arrays
            .iter()
            .all(|g| g.min_off == 0 && g.max_off == 0);
    if all_zero_off_strict {
        let init_ge0 = builder
            .ins()
            .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, init, 0);
        let next_blk = builder.create_block();
        builder
            .ins()
            .brif(init_ge0, next_blk, &[], checked_header, &[]);
        builder.switch_to_block(next_blk);
    }

    for g in &vl.guarded_arrays {
        let arr = load_array_source(
            emit,
            builder,
            locals,
            &mut fast_dom_facts,
            g.arr_source,
            checked_header,
        )?;
        if !fast_dom_facts.known_non_null.contains(&arr) {
            let arr_non_null = builder.create_block();
            builder
                .ins()
                .brif(arr, arr_non_null, &[], checked_header, &[]);
            builder.switch_to_block(arr_non_null);
            fast_dom_facts.known_non_null.insert(arr);
        }

        let len32 = if let Some(&cached_len) = fast_dom_facts.known_array_length.get(&arr) {
            cached_len
        } else {
            let loaded = builder.ins().load(
                types::I32,
                MemFlagsData::trusted().with_readonly(true),
                arr,
                emit.heap.aux_offset as i32,
            );
            fast_dom_facts.known_array_length.insert(arr, loaded);
            loaded
        };
        let in_bounds = if all_zero_off_strict {
            builder
                .ins()
                .icmp(IntCC::SignedLessThanOrEqual, limit, len32)
        } else {
            let len64 = builder.ins().uextend(types::I64, len32);
            let mut min_base = if g.iv_scale == 1 {
                init64
            } else {
                builder.ins().imul_imm_s(init64, i64::from(g.iv_scale))
            };
            let mut max_base = if g.iv_scale == 1 {
                last_iv64
            } else {
                builder.ins().imul_imm_s(last_iv64, i64::from(g.iv_scale))
            };
            for &(loc, coeff) in &g.inv_terms[..usize::from(g.inv_count)] {
                let v64 = checked_inv_locals[&loc];
                let term = match coeff {
                    1 => v64,
                    -1 => builder.ins().ineg(v64),
                    c => builder.ins().imul_imm_s(v64, i64::from(c)),
                };
                min_base = builder.ins().iadd(min_base, term);
                max_base = builder.ins().iadd(max_base, term);
            }
            let min_idx = if g.min_off == 0 {
                min_base
            } else {
                builder.ins().iadd_imm_s(min_base, i64::from(g.min_off))
            };
            let min_ok = builder
                .ins()
                .icmp_imm_s(IntCC::SignedGreaterThanOrEqual, min_idx, 0);
            let max_idx = if g.max_off == 0 {
                max_base
            } else {
                builder.ins().iadd_imm_s(max_base, i64::from(g.max_off))
            };
            let max_ok = builder.ins().icmp(IntCC::SignedLessThan, max_idx, len64);
            builder.ins().band(min_ok, max_ok)
        };
        if has_affine {
            combined_ok = Some(match combined_ok {
                Some(prev) => builder.ins().band(prev, in_bounds),
                None => in_bounds,
            });
        } else {
            let next_arr = builder.create_block();
            builder
                .ins()
                .brif(in_bounds, next_arr, &[], checked_header, &[]);
            builder.switch_to_block(next_arr);
        }
    }
    if let Some(ok) = combined_ok {
        let next_blk = builder.create_block();
        builder.ins().brif(ok, next_blk, &[], checked_header, &[]);
        builder.switch_to_block(next_blk);
    }

    // Hoist null checks and length loads for loop-invariant indirectly-indexed arrays.
    for &inv_arr_src in &vl.invariant_arrays {
        let arr = load_array_source(
            emit,
            builder,
            locals,
            &mut fast_dom_facts,
            inv_arr_src,
            checked_header,
        )?;
        if !fast_dom_facts.known_non_null.contains(&arr) {
            let arr_non_null = builder.create_block();
            builder
                .ins()
                .brif(arr, arr_non_null, &[], checked_header, &[]);
            builder.switch_to_block(arr_non_null);
            fast_dom_facts.known_non_null.insert(arr);
        }
        if !fast_dom_facts.known_array_length.contains_key(&arr) {
            let loaded = builder.ins().load(
                types::I32,
                MemFlagsData::trusted().with_readonly(true),
                arr,
                emit.heap.aux_offset as i32,
            );
            fast_dom_facts.known_array_length.insert(arr, loaded);
        }
    }

    // Hoist any remaining non-volatile loop-invariant instance fields once before entering the loop.
    for hf in &vl.hoisted_fields {
        let _ = load_hoisted_instance_field(
            emit,
            builder,
            locals,
            &mut fast_dom_facts,
            hf.obj_local,
            hf.byte_offset,
            hf.kind,
            checked_header,
        )?;
    }

    builder.ins().jump(post_guard_block, &[]);
    Ok((last_iv64, fast_dom_facts))
}

#[expect(
    clippy::too_many_arguments,
    reason = "fast loop emitter threads CFG, blocks, guard facts, and safepoint trampoline state"
)]
pub(super) fn emit_versioned_fast_loop(
    emit: &mut EmitCtx<'_>,
    builder: &mut FunctionBuilder<'_>,
    cfg: &BytecodeCfg,
    analysis: Option<&BytecodeAnalysis>,
    blocks: &AHashMap<usize, Block>,
    outside_blocks: &AHashMap<usize, Block>,
    block_stack_params: &AHashMap<usize, Vec<(Type, bool)>>,
    header_guards: &AHashMap<usize, Block>,
    block_to_loop_idx: &AHashMap<usize, usize>,
    dead_after_cut_pcs: &AHashSet<usize>,
    cold_throw_cut_pcs: &AHashSet<usize>,
    pending_safepoints: &mut Vec<PendingSafepoint>,
    locals: &LocalVariables,
    stack_capacity: u16,
    instructions: &[Instruction],
    pc_of_ins: &[usize],
    vl: VersionedCountedLoop,
    fast_blocks: &AHashMap<usize, Block>,
    fast_ref_params: Vec<Value>,
    dom_facts: &ImmutableFacts,
) -> Result<()> {
    let guard_block = header_guards[&vl.header_pc];
    let checked_header = blocks[&vl.header_pc];
    let fast_header = fast_blocks[&vl.header_pc];
    let post_guard_block = builder.create_block();
    let (max_iv64, fast_dom_facts) = emit_versioned_loop_guard(
        emit,
        builder,
        locals,
        &vl,
        guard_block,
        checked_header,
        post_guard_block,
        dom_facts,
    )?;

    let mut fast_working_blocks = outside_blocks.clone();
    for (&pc, &blk) in fast_blocks {
        fast_working_blocks.insert(pc, blk);
    }

    if !try_emit_optimized_counted_loop(
        emit,
        builder,
        locals,
        stack_capacity,
        &vl,
        &fast_dom_facts,
        &fast_working_blocks,
        pending_safepoints,
        instructions,
        pc_of_ins,
        post_guard_block,
        fast_header,
        max_iv64,
    )? {
        builder.switch_to_block(post_guard_block);
        builder.ins().jump(fast_header, &[]);
    }

    let mut fast_stack = OperandStack::with_capacity_and_ptr(stack_capacity, emit.ptr_type);
    fast_stack.mark_references(fast_ref_params);
    let mut fast_terminated = false;
    let mut cur_fast_block_pc = vl.header_pc;
    let mut fast_skip_until = vl.start_ins_idx;
    emit.in_cold_bytecode = false;
    emit.in_throw_only_bytecode = false;
    emit.rce_elided_bcis = vl.elided_bcis;

    for ins_idx in vl.start_ins_idx..vl.end_ins_idx {
        if ins_idx < fast_skip_until {
            continue;
        }
        let bci = pc_of_ins[ins_idx];
        let instruction = &instructions[ins_idx];
        if let Some(&fblk) = fast_blocks.get(&bci) {
            if ins_idx != vl.start_ins_idx && !fast_terminated {
                let args = fast_stack.as_block_arguments();
                builder.ins().jump(fblk, &args);
            }
            builder.switch_to_block(fblk);
            fast_stack.reset(builder)?;
            emit.barrier_elision.restore_from_dominator(&fast_dom_facts);
            cur_fast_block_pc = bci;
            fast_terminated = false;
        } else if blocks.contains_key(&bci) {
            // Non-loop block sitting inside `start_ins_idx..end_ins_idx` (e.g. an early-return
            // block in `Vector.hasSome`): route any fallthrough straight to the shared outside
            // block and skip emitting its body inside the fast loop.
            if !fast_terminated && let Some(&out_blk) = outside_blocks.get(&bci) {
                let args = fast_stack.as_block_arguments();
                builder.ins().jump(out_blk, &args);
            }
            fast_terminated = true;
            continue;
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

        if redirected.is_empty()
            && let Some(next_ins_idx) = try_emit_fused_cmp_branch(
                emit,
                builder,
                cfg,
                analysis,
                blocks,
                block_stack_params,
                header_guards,
                block_to_loop_idx,
                dead_after_cut_pcs,
                cold_throw_cut_pcs,
                &fast_working_blocks,
                pending_safepoints,
                locals,
                &mut fast_stack,
                instructions,
                pc_of_ins,
                cur_fast_block_pc,
                ins_idx,
            )?
        {
            fast_skip_until = next_ins_idx;
            fast_terminated = true;
            continue;
        }

        if redirected.is_empty()
            && let Some(next_ins_idx) = try_emit_standalone_if_convert(
                emit,
                builder,
                cfg,
                analysis,
                block_stack_params,
                header_guards,
                block_to_loop_idx,
                dead_after_cut_pcs,
                cold_throw_cut_pcs,
                &fast_working_blocks,
                locals,
                &mut fast_stack,
                instructions,
                pc_of_ins,
                cur_fast_block_pc,
                ins_idx,
            )?
        {
            fast_skip_until = next_ins_idx;
            fast_terminated = true;
            continue;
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
        if instruction.changes_control_flow() || emit.take_terminated() {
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
    Ok(())
}
