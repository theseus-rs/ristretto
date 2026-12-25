//! Whole-inline-tree scalar-replaced field invariants (single-write fields & bounded `[0, U]`
//! integer fields) derived directly from [`super::EaPlan`].
//!
//! Because every scalar-replaced [`AllocKey`] is proven `NoEscape`, the complete set of all writes
//! to any of its fields across the entire JVM execution is the set of `Putfield` instructions
//! recorded in `EaPlan::scalar_field_access`. This enables 100% sound whole-function proofs:
//! - **Single-write fields (`scalar_field_single_write`)**: a field with exactly one `Putfield`
//!   site in the entire inline tree can never be overwritten after that site dominates a use, so
//!   immutable reference properties (non-null, constant array length, exact `type_id`) propagate
//!   cleanly out of inlined constructors/initializers across all loops and callees.
//! - **Non-negative bounded integer fields (`scalar_int_upper_bound`)**: a scalar `int` field
//!   (default-initialized to `0`) whose every `Putfield` across all scopes writes either a
//!   non-negative constant `C`, a non-negative bitmask `x & M`, a guarded decrement `f - 1`
//!   reached only when `f != 0` / `f > 0`, or a guarded increment `f + 1` reached only when
//!   `f < M` / `f != M`, is proven inductively to satisfy `0 <= f <= U` at every program point.

use super::{AllocKey, EaPlan};
use crate::control_flow_graph::{InstructionControlFlow, falls_through};
use crate::fast::abi::FastFieldKind;
use crate::fast::compiler::{
    GuardedTargetBody, IndyPlanEntry, InlinePlanEntry, InlineProvider, call_target_info,
};
use crate::instruction::CallTarget;
use ahash::{AHashMap, AHashSet};
use ristretto_classfile::attributes::{Attribute, ExceptionTableEntry, Instruction};
use ristretto_classfile::{ClassFile, Constant, ConstantPool, Method};

#[derive(Clone, Copy, Debug)]
enum IntWriteKind {
    Const(u32),
    GuardedDec,
    GuardedIncLt(u32),
    GuardedIncNe(u32),
    Unknown,
}

#[derive(Default)]
struct FieldWriteSummary {
    write_count: usize,
    int_writes: Vec<IntWriteKind>,
    has_unknown_int_write: bool,
}

/// Populates `plan.scalar_field_single_write` and `plan.scalar_int_upper_bound` over the complete
/// inline tree rooted at `(root_cf, root_method)`.
pub(super) fn populate_scalar_field_invariants(
    inliner: &dyn InlineProvider,
    inline_plan: &AHashMap<(usize, usize), InlinePlanEntry>,
    indy_plan: &AHashMap<(usize, usize), IndyPlanEntry>,
    root_cf: &ClassFile<'_>,
    root_method: &Method,
    root_class_ptr: usize,
    plan: &mut EaPlan,
) {
    if plan.scalar_allocs.is_empty() || plan.scalar_field_access.is_empty() {
        return;
    }
    let mut summaries: AHashMap<(AllocKey, u32), FieldWriteSummary> = AHashMap::default();
    let mut visited_scopes: AHashSet<usize> = AHashSet::default();
    walk_scope(
        0,
        root_cf,
        root_method,
        root_class_ptr,
        inliner,
        inline_plan,
        indy_plan,
        plan,
        &mut visited_scopes,
        &mut summaries,
    );

    for ((alloc_key, off), summary) in summaries {
        if summary.write_count == 1 {
            plan.scalar_field_single_write.insert((alloc_key, off));
        }
        if !summary.has_unknown_int_write && !summary.int_writes.is_empty() {
            let mut upper: u32 = 0;
            for &wk in &summary.int_writes {
                match wk {
                    IntWriteKind::Const(c)
                    | IntWriteKind::GuardedIncLt(c)
                    | IntWriteKind::GuardedIncNe(c) => {
                        upper = upper.max(c);
                    }
                    IntWriteKind::GuardedDec | IntWriteKind::Unknown => {}
                }
            }
            let ne_ok = summary.int_writes.iter().all(|&wk| match wk {
                IntWriteKind::GuardedIncNe(m) => m == upper,
                IntWriteKind::GuardedIncLt(m) => m >= 1 && m <= upper,
                _ => true,
            });
            if ne_ok {
                plan.scalar_int_upper_bound.insert((alloc_key, off), upper);
            }
        }
    }

    // Boolean and char scalar fields always have JVM-enforced non-negative upper bounds.
    for (&alloc_key, info) in &plan.scalar_allocs {
        for field in &info.fields {
            match field.kind {
                FastFieldKind::Boolean => {
                    plan.scalar_int_upper_bound
                        .entry((alloc_key, field.byte_offset))
                        .or_insert(1);
                }
                FastFieldKind::Char => {
                    plan.scalar_int_upper_bound
                        .entry((alloc_key, field.byte_offset))
                        .or_insert(0xFFFF);
                }
                _ => {}
            }
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "recursive inline-tree walker threads provider, plans, and field summary accumulator"
)]
fn walk_scope(
    scope_id: usize,
    class_file: &ClassFile<'_>,
    method: &Method,
    class_ptr: usize,
    inliner: &dyn InlineProvider,
    inline_plan: &AHashMap<(usize, usize), InlinePlanEntry>,
    indy_plan: &AHashMap<(usize, usize), IndyPlanEntry>,
    plan: &EaPlan,
    visited_scopes: &mut AHashSet<usize>,
    summaries: &mut AHashMap<(AllocKey, u32), FieldWriteSummary>,
) {
    if !visited_scopes.insert(scope_id) {
        return;
    }
    let Some((instructions, exception_table)) = method.attributes.iter().find_map(|attr| {
        if let Attribute::Code {
            code,
            exception_table,
            ..
        } = attr
        {
            Some((code.as_slice(), exception_table.as_slice()))
        } else {
            None
        }
    }) else {
        return;
    };
    let pc_of_ins: Vec<usize> = Instruction::with_offsets(instructions)
        .map(|(pc, _)| pc)
        .collect();
    let cfg = ScopeCfg::build(instructions, &pc_of_ins, exception_table);

    for (ins_idx, ins) in instructions.iter().enumerate() {
        let bci = pc_of_ins[ins_idx];
        match ins {
            Instruction::Putfield(_) => {
                let Some((alloc_key, off, fkind)) = plan.scalar_field(scope_id, bci) else {
                    continue;
                };
                let entry = summaries.entry((alloc_key, off)).or_default();
                entry.write_count += 1;
                if fkind == FastFieldKind::Int {
                    let wk = classify_int_putfield(
                        scope_id,
                        alloc_key,
                        off,
                        ins_idx,
                        instructions,
                        &pc_of_ins,
                        &class_file.constant_pool,
                        &cfg,
                        plan,
                    );
                    if matches!(wk, IntWriteKind::Unknown) {
                        entry.has_unknown_int_write = true;
                    } else {
                        entry.int_writes.push(wk);
                    }
                }
            }
            Instruction::Invokedynamic(_) => match indy_plan.get(&(scope_id, bci)) {
                Some(IndyPlanEntry::Construct {
                    ctor_class_ptr,
                    ctor_method_ptr,
                    child_scope_id,
                    ..
                }) => {
                    let child_sid = *child_scope_id;
                    let _ = inliner.with_indy_ctor(
                        *ctor_class_ptr,
                        *ctor_method_ptr,
                        &mut |cf, m, cptr, _, _, _| {
                            walk_scope(
                                child_sid,
                                cf,
                                m,
                                cptr,
                                inliner,
                                inline_plan,
                                indy_plan,
                                plan,
                                visited_scopes,
                                summaries,
                            );
                        },
                    );
                }
                Some(IndyPlanEntry::DirectCall {
                    target_class_ptr,
                    target_method_ptr,
                    child_scope_id,
                    ..
                }) => {
                    let child_sid = *child_scope_id;
                    let _ = inliner.with_indy_direct(
                        *target_class_ptr,
                        *target_method_ptr,
                        &mut |cf, m, cptr, _, _, _| {
                            walk_scope(
                                child_sid,
                                cf,
                                m,
                                cptr,
                                inliner,
                                inline_plan,
                                indy_plan,
                                plan,
                                visited_scopes,
                                summaries,
                            );
                        },
                    );
                }
                Some(IndyPlanEntry::ConstantObject { .. }) | None => {}
            },
            _ => {
                let Some(target) = CallTarget::from_instruction(ins) else {
                    continue;
                };
                let Some(plan_entry) = inline_plan.get(&(scope_id, bci)) else {
                    continue;
                };
                let (cp_idx, _, kind_code) = call_target_info(target);
                match plan_entry {
                    InlinePlanEntry::Unconditional {
                        child_scope_id,
                        exact_tid,
                        ..
                    } => {
                        let child_sid = *child_scope_id;
                        if let Some(tid) = *exact_tid {
                            let mut done = false;
                            let _ = inliner.with_tids_callees(
                                class_ptr,
                                kind_code,
                                cp_idx,
                                &[tid],
                                &mut |_, cf, m, cptr, _, _| {
                                    if !done {
                                        done = true;
                                        walk_scope(
                                            child_sid,
                                            cf,
                                            m,
                                            cptr,
                                            inliner,
                                            inline_plan,
                                            indy_plan,
                                            plan,
                                            visited_scopes,
                                            summaries,
                                        );
                                    }
                                },
                            );
                        } else {
                            let _ = inliner.with_inline_callee(
                                class_ptr,
                                kind_code,
                                cp_idx,
                                &mut |cf, m, cptr, _, _, _| {
                                    walk_scope(
                                        child_sid,
                                        cf,
                                        m,
                                        cptr,
                                        inliner,
                                        inline_plan,
                                        indy_plan,
                                        plan,
                                        visited_scopes,
                                        summaries,
                                    );
                                },
                            );
                        }
                    }
                    InlinePlanEntry::Guarded { targets, .. } => {
                        for gt in targets {
                            let GuardedTargetBody::Inline { child_scope_id, .. } = gt.body else {
                                continue;
                            };
                            let mut walked = false;
                            let _ = inliner.with_tids_callees(
                                class_ptr,
                                kind_code,
                                cp_idx,
                                &gt.expected_type_ids,
                                &mut |_, cf, m, cptr, _, _| {
                                    if !walked {
                                        walked = true;
                                        walk_scope(
                                            child_scope_id,
                                            cf,
                                            m,
                                            cptr,
                                            inliner,
                                            inline_plan,
                                            indy_plan,
                                            plan,
                                            visited_scopes,
                                            summaries,
                                        );
                                    }
                                },
                            );
                        }
                    }
                    InlinePlanEntry::PartialEarlyReturn { .. }
                    | InlinePlanEntry::BundledCall { .. } => {}
                }
            }
        }
    }
}

struct ScopeCfg {
    /// Sorted leader instruction indices (`leader_ins[bi]`).
    leader_ins: Vec<usize>,
    /// Exclusive end instruction index for each block (`block_end[bi]`).
    block_end: Vec<usize>,
    /// Normal predecessors for each block index.
    preds: Vec<Vec<usize>>,
    /// Block indices that are exception handler entry points.
    handler_blocks: AHashSet<usize>,
}

impl ScopeCfg {
    fn build(
        instructions: &[Instruction],
        pc_of_ins: &[usize],
        exception_table: &[ExceptionTableEntry],
    ) -> Self {
        let mut leader_pcs: AHashSet<usize> = AHashSet::default();
        if !pc_of_ins.is_empty() {
            leader_pcs.insert(pc_of_ins[0]);
        }
        for (i, ins) in instructions.iter().enumerate() {
            let pc = pc_of_ins[i];
            for off in ins.branch_offsets() {
                if let Ok(target) = usize::try_from(i64::try_from(pc).unwrap_or(0) + i64::from(off))
                {
                    leader_pcs.insert(target);
                }
            }
            if ins.changes_control_flow() && i + 1 < pc_of_ins.len() {
                leader_pcs.insert(pc_of_ins[i + 1]);
            }
        }
        let mut handler_pcs: AHashSet<usize> = AHashSet::default();
        for entry in exception_table {
            let hpc = usize::from(entry.handler_pc);
            leader_pcs.insert(hpc);
            handler_pcs.insert(hpc);
        }
        let mut leader_ins: Vec<usize> = pc_of_ins
            .iter()
            .enumerate()
            .filter_map(|(idx, pc)| leader_pcs.contains(pc).then_some(idx))
            .collect();
        leader_ins.sort_unstable();
        let n = leader_ins.len();
        let mut pc_to_bi: AHashMap<usize, usize> = AHashMap::default();
        for (bi, &ins_idx) in leader_ins.iter().enumerate() {
            pc_to_bi.insert(pc_of_ins[ins_idx], bi);
        }
        let mut block_end = vec![0usize; n];
        let mut preds = vec![Vec::new(); n];
        let mut handler_blocks = AHashSet::default();
        for bi in 0..n {
            let start = leader_ins[bi];
            if handler_pcs.contains(&pc_of_ins[start]) {
                handler_blocks.insert(bi);
            }
            let next_start = if bi + 1 < n {
                leader_ins[bi + 1]
            } else {
                instructions.len()
            };
            let end = instructions[start..next_start]
                .iter()
                .position(InstructionControlFlow::changes_control_flow)
                .map_or(next_start, |rel| start + rel + 1);
            block_end[bi] = end;
            if start >= end {
                continue;
            }
            let last_idx = end - 1;
            let last_pc = pc_of_ins[last_idx];
            let last_ins = &instructions[last_idx];
            for off in last_ins.branch_offsets() {
                if let Ok(target_pc) =
                    usize::try_from(i64::try_from(last_pc).unwrap_or(0) + i64::from(off))
                    && let Some(&tbi) = pc_to_bi.get(&target_pc)
                    && !preds[tbi].contains(&bi)
                {
                    preds[tbi].push(bi);
                }
            }
            if falls_through(last_ins) && bi + 1 < n && !preds[bi + 1].contains(&bi) {
                preds[bi + 1].push(bi);
            }
        }
        Self {
            leader_ins,
            block_end,
            preds,
            handler_blocks,
        }
    }

    fn block_of_ins(&self, ins_idx: usize) -> Option<usize> {
        let pos = self.leader_ins.partition_point(|&start| start <= ins_idx);
        pos.checked_sub(1)
    }

    fn is_leader(&self, ins_idx: usize) -> bool {
        self.leader_ins.binary_search(&ins_idx).is_ok()
    }
}

fn nonneg_const_int(ins: &Instruction, cp: &ConstantPool<'_>) -> Option<u32> {
    let val: i32 = match *ins {
        Instruction::Iconst_0 => 0,
        Instruction::Iconst_1 => 1,
        Instruction::Iconst_2 => 2,
        Instruction::Iconst_3 => 3,
        Instruction::Iconst_4 => 4,
        Instruction::Iconst_5 => 5,
        Instruction::Bipush(v) => i32::from(v),
        Instruction::Sipush(v) => i32::from(v),
        Instruction::Ldc(idx) => match cp.get(u16::from(idx)) {
            Some(Constant::Integer(v)) => *v,
            _ => return None,
        },
        Instruction::Ldc_w(idx) => match cp.get(idx) {
            Some(Constant::Integer(v)) => *v,
            _ => return None,
        },
        _ => return None,
    };
    u32::try_from(val).ok()
}

fn is_pure_ref_prefix(ins: &Instruction) -> bool {
    matches!(
        ins,
        Instruction::Nop
            | Instruction::Dup
            | Instruction::Aload(_)
            | Instruction::Aload_0
            | Instruction::Aload_1
            | Instruction::Aload_2
            | Instruction::Aload_3
            | Instruction::Aload_w(_)
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "local bytecode pattern matcher inspects surrounding block and single predecessor branch"
)]
fn classify_int_putfield(
    scope_id: usize,
    alloc_key: AllocKey,
    off: u32,
    ins_idx: usize,
    instructions: &[Instruction],
    pc_of_ins: &[usize],
    cp: &ConstantPool<'_>,
    cfg: &ScopeCfg,
    plan: &EaPlan,
) -> IntWriteKind {
    // Pattern 1: direct non-negative constant write (`const C; putfield f`).
    if ins_idx >= 1
        && !cfg.is_leader(ins_idx)
        && let Some(c) = nonneg_const_int(&instructions[ins_idx - 1], cp)
    {
        return IntWriteKind::Const(c);
    }

    // Pattern 2: bitmask write (`...; const M; iand; putfield f` with `M >= 0`).
    if ins_idx >= 2
        && !cfg.is_leader(ins_idx)
        && !cfg.is_leader(ins_idx - 1)
        && matches!(instructions[ins_idx - 1], Instruction::Iand)
        && let Some(mask) = nonneg_const_int(&instructions[ins_idx - 2], cp)
    {
        return IntWriteKind::Const(mask);
    }

    // Pattern 3 & 4: guarded `f - 1` or `f + 1` in a single-predecessor block dominated by a
    // zero/upper-bound guard on the exact same scalar field `(alloc_key, off)`.
    if ins_idx < 3 {
        return IntWriteKind::Unknown;
    }
    let is_dec = matches!(instructions[ins_idx - 1], Instruction::Isub)
        && matches!(instructions[ins_idx - 2], Instruction::Iconst_1);
    let is_inc = matches!(instructions[ins_idx - 1], Instruction::Iadd)
        && matches!(instructions[ins_idx - 2], Instruction::Iconst_1);
    if !is_dec && !is_inc {
        return IntWriteKind::Unknown;
    }
    let get_idx = ins_idx - 3;
    if !matches!(instructions[get_idx], Instruction::Getfield(_))
        || plan.scalar_field(scope_id, pc_of_ins[get_idx])
            != Some((alloc_key, off, FastFieldKind::Int))
    {
        return IntWriteKind::Unknown;
    }
    let Some(bi) = cfg.block_of_ins(ins_idx) else {
        return IntWriteKind::Unknown;
    };
    let bb_start = cfg.leader_ins[bi];
    if bb_start == 0
        || get_idx < bb_start
        || cfg.handler_blocks.contains(&bi)
        || cfg.preds[bi].len() != 1
    {
        return IntWriteKind::Unknown;
    }
    if ((bb_start + 1)..=ins_idx).any(|idx| cfg.is_leader(idx)) {
        return IntWriteKind::Unknown;
    }
    if !instructions[bb_start..get_idx]
        .iter()
        .all(is_pure_ref_prefix)
    {
        return IntWriteKind::Unknown;
    }

    let pred_bi = cfg.preds[bi][0];
    let pred_start = cfg.leader_ins[pred_bi];
    let pred_end = cfg.block_end[pred_bi];
    if pred_end <= pred_start + 1 {
        return IntWriteKind::Unknown;
    }
    let br_idx = pred_end - 1;
    let br_pc = pc_of_ins[br_idx];
    let block_pc = pc_of_ins[bb_start];
    let branch_target = |off_val: i16| -> Option<usize> {
        usize::try_from(i64::try_from(br_pc).ok()? + i64::from(off_val)).ok()
    };
    let fall_pc = pc_of_ins.get(br_idx + 1).copied();

    if is_dec {
        let pred_get_idx = br_idx - 1;
        if !matches!(instructions[pred_get_idx], Instruction::Getfield(_))
            || plan.scalar_field(scope_id, pc_of_ins[pred_get_idx])
                != Some((alloc_key, off, FastFieldKind::Int))
        {
            return IntWriteKind::Unknown;
        }
        let guarded = match instructions[br_idx] {
            Instruction::Ifne(delta) | Instruction::Ifgt(delta) => {
                branch_target(delta) == Some(block_pc) && fall_pc != Some(block_pc)
            }
            Instruction::Ifeq(delta) | Instruction::Ifle(delta) => {
                fall_pc == Some(block_pc) && branch_target(delta) != Some(block_pc)
            }
            _ => false,
        };
        if guarded {
            return IntWriteKind::GuardedDec;
        }
    } else if br_idx >= pred_start + 2 {
        let const_idx = br_idx - 1;
        let pred_get_idx = br_idx - 2;
        if let Some(limit) = nonneg_const_int(&instructions[const_idx], cp)
            && matches!(instructions[pred_get_idx], Instruction::Getfield(_))
            && plan.scalar_field(scope_id, pc_of_ins[pred_get_idx])
                == Some((alloc_key, off, FastFieldKind::Int))
        {
            match instructions[br_idx] {
                Instruction::If_icmplt(delta)
                    if branch_target(delta) == Some(block_pc) && fall_pc != Some(block_pc) =>
                {
                    return IntWriteKind::GuardedIncLt(limit);
                }
                Instruction::If_icmpge(delta)
                    if fall_pc == Some(block_pc) && branch_target(delta) != Some(block_pc) =>
                {
                    return IntWriteKind::GuardedIncLt(limit);
                }
                Instruction::If_icmpne(delta)
                    if branch_target(delta) == Some(block_pc) && fall_pc != Some(block_pc) =>
                {
                    return IntWriteKind::GuardedIncNe(limit);
                }
                Instruction::If_icmpeq(delta)
                    if fall_pc == Some(block_pc) && branch_target(delta) != Some(block_pc) =>
                {
                    return IntWriteKind::GuardedIncNe(limit);
                }
                _ => {}
            }
        }
    }

    IntWriteKind::Unknown
}
