//! Bytecode CFG, dominator tree, and counted-loop range-check elimination (RCE) analysis.

use super::InlineProvider;
use crate::Result;
use crate::control_flow_graph::{InstructionControlFlow, falls_through};
use ahash::{AHashMap, AHashSet};
use ristretto_classfile::ConstantPool;
use ristretto_classfile::attributes::{ExceptionTableEntry, Instruction};

/// Bytecode basic-block control-flow graph with Cooper-Harvey-Kennedy immediate dominators.
pub(super) struct BytecodeCfg {
    /// Sorted bytecode offsets of all reachable basic-block leaders (`leaders[0] == 0`).
    pub(super) leaders: Vec<usize>,
    /// Map from block leader bytecode offset -> dense block index in `0..leaders.len()`.
    pub(super) leader_index: AHashMap<usize, usize>,
    /// Instruction slice range `(start_idx, end_idx)` in `instructions` for each block.
    pub(super) block_ranges: Vec<(usize, usize)>,
    /// Normal control-flow successors (dense block indices).
    pub(super) succs: Vec<Vec<usize>>,
    /// Normal control-flow predecessors (dense block indices).
    pub(super) preds: Vec<Vec<usize>>,
    /// Blocks that serve as exception handlers (inherit only method-entry facts).
    pub(super) handler_blocks: AHashSet<usize>,
    /// Immediate dominator (dense block index) for normal reachable blocks from entry `0`.
    /// `None` for entry block `0`, unreachable blocks, and exception-handler roots.
    pub(super) idom: Vec<Option<usize>>,
}

impl BytecodeCfg {
    pub(super) fn analyze(
        instructions: &[Instruction],
        blocks: &AHashMap<usize, cranelift::prelude::Block>,
        exception_table: &[ExceptionTableEntry],
        entry_bci: usize,
    ) -> Result<Self> {
        let mut leaders: Vec<usize> = blocks.keys().copied().collect();
        leaders.sort_unstable();
        let leader_index: AHashMap<usize, usize> =
            leaders.iter().enumerate().map(|(i, &pc)| (pc, i)).collect();
        let n = leaders.len();

        let pc_to_ins_idx: Vec<usize> = Instruction::with_offsets(instructions)
            .map(|(pc, _)| pc)
            .collect();
        let mut block_ranges = vec![(0usize, 0usize); n];
        for (bi, &start_pc) in leaders.iter().enumerate() {
            let start_idx = pc_to_ins_idx.partition_point(|&pc| pc < start_pc);
            let next_leader_idx = if bi + 1 < n {
                let next_pc = leaders[bi + 1];
                pc_to_ins_idx.partition_point(|&pc| pc < next_pc)
            } else {
                instructions.len()
            };
            // Terminate the block at its first control-flow instruction so unreachable dead code
            // immediately following an unconditional jump/throw/return (e.g. Scala 3's `nop; nop;
            // athrow` after `goto`) does not mask the real terminator and erase outgoing CFG edges.
            let end_idx = instructions[start_idx..next_leader_idx]
                .iter()
                .position(InstructionControlFlow::changes_control_flow)
                .map_or(next_leader_idx, |rel| start_idx + rel + 1);
            block_ranges[bi] = (start_idx, end_idx);
        }

        let mut succs = vec![Vec::new(); n];
        let mut preds = vec![Vec::new(); n];
        for bi in 0..n {
            let (start_idx, end_idx) = block_ranges[bi];
            if start_idx >= end_idx {
                continue;
            }
            let last_idx = end_idx - 1;
            let last_pc = pc_to_ins_idx[last_idx];
            let last_ins = &instructions[last_idx];
            for offset in last_ins.branch_offsets() {
                if let Ok(target_pc) = usize::try_from(i64::try_from(last_pc)? + i64::from(offset))
                    && let Some(&target_bi) = leader_index.get(&target_pc)
                    && !succs[bi].contains(&target_bi)
                {
                    succs[bi].push(target_bi);
                    preds[target_bi].push(bi);
                }
            }
            if falls_through(last_ins) && bi + 1 < n && !succs[bi].contains(&(bi + 1)) {
                succs[bi].push(bi + 1);
                preds[bi + 1].push(bi);
            }
        }

        let mut handler_blocks = AHashSet::default();
        for entry in exception_table {
            let hpc = usize::from(entry.handler_pc);
            if let Some(&bi) = leader_index.get(&hpc) {
                handler_blocks.insert(bi);
            }
        }

        // Compute RPO over normal CFG starting at `entry_bci` (`0` for normal calls, `osr_bci` for OSR).
        let mut visited = vec![false; n];
        let mut postorder = Vec::with_capacity(n);
        if let Some(&entry_bi) = leader_index.get(&entry_bci) {
            let mut stack: Vec<(usize, usize)> = vec![(entry_bi, 0)];
            visited[entry_bi] = true;
            while let Some((node, next_edge)) = stack.last_mut() {
                let node_idx = *node;
                if *next_edge < succs[node_idx].len() {
                    let child = succs[node_idx][*next_edge];
                    *next_edge += 1;
                    if !visited[child] && !handler_blocks.contains(&child) {
                        visited[child] = true;
                        stack.push((child, 0));
                    }
                } else {
                    postorder.push(node_idx);
                    stack.pop();
                }
            }
        }
        postorder.reverse();
        let rpo = postorder;
        let mut rpo_num = vec![usize::MAX; n];
        for (order, &bi) in rpo.iter().enumerate() {
            rpo_num[bi] = order;
        }

        let mut idom: Vec<Option<usize>> = vec![None; n];
        if let Some(&entry_bi) = rpo.first() {
            idom[entry_bi] = Some(entry_bi);
            let intersect = |mut b1: usize, mut b2: usize, idom: &[Option<usize>]| -> usize {
                while b1 != b2 {
                    while rpo_num[b1] > rpo_num[b2] {
                        b1 = idom[b1].unwrap_or(entry_bi);
                    }
                    while rpo_num[b2] > rpo_num[b1] {
                        b2 = idom[b2].unwrap_or(entry_bi);
                    }
                }
                b1
            };
            let mut changed = true;
            while changed {
                changed = false;
                for &bi in rpo.iter().skip(1) {
                    let mut new_idom: Option<usize> = None;
                    for &p in &preds[bi] {
                        if idom[p].is_none() {
                            continue;
                        }
                        new_idom = Some(match new_idom {
                            None => p,
                            Some(cur) => intersect(p, cur, &idom),
                        });
                    }
                    if new_idom.is_some() && idom[bi] != new_idom {
                        idom[bi] = new_idom;
                        changed = true;
                    }
                }
            }
            // Entry block has no strict dominator.
            idom[entry_bi] = None;
        }

        Ok(Self {
            leaders,
            leader_index,
            block_ranges,
            succs,
            preds,
            handler_blocks,
            idom,
        })
    }

    /// Returns the immediate strict dominator bytecode offset of `bci`, if any.
    #[inline]
    pub(super) fn idom_pc(&self, bci: usize) -> Option<usize> {
        let &bi = self.leader_index.get(&bci)?;
        if self.handler_blocks.contains(&bi) {
            return None;
        }
        self.idom[bi].map(|dom_bi| self.leaders[dom_bi])
    }

    /// Returns `true` if block `a` dominates block `b` (reflexive).
    #[inline]
    pub(super) fn dominates_idx(&self, a: usize, mut b: usize) -> bool {
        if a == b {
            return true;
        }
        let mut steps = 0usize;
        while let Some(d) = self.idom[b] {
            if d == a {
                return true;
            }
            if d == b || steps > self.leaders.len() {
                break;
            }
            b = d;
            steps += 1;
        }
        false
    }

    /// Returns the unique normal predecessor PC of `bci` if `bci` has exactly one normal
    /// predecessor and is not an exception handler.
    #[inline]
    pub(super) fn single_pred_pc(&self, bci: usize) -> Option<usize> {
        let &bi = self.leader_index.get(&bci)?;
        if self.handler_blocks.contains(&bi) || self.preds[bi].len() != 1 {
            return None;
        }
        Some(self.leaders[self.preds[bi][0]])
    }

    /// Returns the unique live normal predecessor PC of `bci` after pruning unreachable blocks
    /// and constant-folded branch edges in `analysis`.
    pub(super) fn single_live_pred_pc(
        &self,
        bci: usize,
        instructions: &[Instruction],
        pc_of_ins: &[usize],
        analysis: Option<&super::pipeline::BytecodeAnalysis>,
    ) -> Option<usize> {
        let Some(a) = analysis else {
            return self.single_pred_pc(bci);
        };
        let &bi = self.leader_index.get(&bci)?;
        if self.handler_blocks.contains(&bi) {
            return None;
        }
        let mut live_pred: Option<usize> = None;
        for &p in &self.preds[bi] {
            let (start_idx, end_idx) = self.block_ranges[p];
            if start_idx >= end_idx || !a.reachable[start_idx] {
                continue;
            }
            let last_idx = end_idx - 1;
            if let Some(taken) = a.folded_branch[last_idx] {
                let edge_live = if taken {
                    let last_pc = pc_of_ins[last_idx];
                    instructions[last_idx].branch_offsets().any(|off| {
                        i64::try_from(last_pc)
                            .ok()
                            .and_then(|pc| usize::try_from(pc + i64::from(off)).ok())
                            == Some(bci)
                    })
                } else {
                    pc_of_ins.get(end_idx).copied() == Some(bci)
                };
                if !edge_live {
                    continue;
                }
            }
            if live_pred.is_some() {
                return None;
            }
            live_pred = Some(self.leaders[p]);
        }
        live_pred
    }

    /// Returns `true` if `bci` is an exception handler entry point in this CFG.
    #[inline]
    pub(super) fn is_handler_pc(&self, bci: usize) -> bool {
        self.leader_index
            .get(&bci)
            .is_some_and(|bi| self.handler_blocks.contains(bi))
    }

    /// Returns `true` if `bci` is not an exception handler, has at least one normal predecessor,
    /// and every normal predecessor block leader satisfies `pred_ok`.
    #[inline]
    pub(super) fn all_preds_satisfy(
        &self,
        bci: usize,
        mut pred_ok: impl FnMut(usize) -> bool,
    ) -> bool {
        let Some(&bi) = self.leader_index.get(&bci) else {
            return false;
        };
        if self.handler_blocks.contains(&bi) || self.preds[bi].is_empty() {
            return false;
        }
        self.preds[bi].iter().all(|&p| pred_ok(self.leaders[p]))
    }

    /// Computes exact live JVM local variable types (`(slot, FastValueKind)`) at each requested
    /// bytecode offset in `target_bcis` via forward dataflow over the CFG (including exception
    /// edges). Handles `javac` local-slot reuse across disjoint loops and branches cleanly.
    pub(super) fn compute_local_types_for_bcis(
        &self,
        instructions: &[Instruction],
        exception_table: &[ExceptionTableEntry],
        max_locals: usize,
        param_slots: &[(usize, crate::control_flow_graph::StackType)],
        target_bcis: &AHashSet<usize>,
        entry_bci: usize,
    ) -> AHashMap<usize, Vec<(u16, crate::fast::abi::FastValueKind)>> {
        use crate::control_flow_graph::StackType;
        use crate::fast::abi::FastValueKind;
        use cranelift::prelude::types;
        use std::collections::VecDeque;

        #[derive(Clone, Copy, PartialEq, Eq)]
        enum SlotType {
            Bot,
            Exact(FastValueKind),
            Conflict,
        }

        impl SlotType {
            #[inline]
            fn join(self, other: Self) -> Self {
                match (self, other) {
                    (Self::Bot, x) | (x, Self::Bot) => x,
                    (Self::Exact(a), Self::Exact(b)) if a == b => Self::Exact(a),
                    _ => Self::Conflict,
                }
            }
        }

        fn apply_local_write(state: &mut [SlotType], ins: &Instruction) {
            let write = match ins {
                Instruction::Istore_0 => Some((0usize, FastValueKind::Int)),
                Instruction::Istore_1 => Some((1, FastValueKind::Int)),
                Instruction::Istore_2 => Some((2, FastValueKind::Int)),
                Instruction::Istore_3 => Some((3, FastValueKind::Int)),
                Instruction::Istore(i) | Instruction::Iinc(i, ..) => {
                    Some((usize::from(*i), FastValueKind::Int))
                }
                Instruction::Istore_w(i) | Instruction::Iinc_w(i, ..) => {
                    Some((usize::from(*i), FastValueKind::Int))
                }
                Instruction::Lstore_0 => Some((0, FastValueKind::Long)),
                Instruction::Lstore_1 => Some((1, FastValueKind::Long)),
                Instruction::Lstore_2 => Some((2, FastValueKind::Long)),
                Instruction::Lstore_3 => Some((3, FastValueKind::Long)),
                Instruction::Lstore(i) => Some((usize::from(*i), FastValueKind::Long)),
                Instruction::Lstore_w(i) => Some((usize::from(*i), FastValueKind::Long)),
                Instruction::Fstore_0 => Some((0, FastValueKind::Float)),
                Instruction::Fstore_1 => Some((1, FastValueKind::Float)),
                Instruction::Fstore_2 => Some((2, FastValueKind::Float)),
                Instruction::Fstore_3 => Some((3, FastValueKind::Float)),
                Instruction::Fstore(i) => Some((usize::from(*i), FastValueKind::Float)),
                Instruction::Fstore_w(i) => Some((usize::from(*i), FastValueKind::Float)),
                Instruction::Dstore_0 => Some((0, FastValueKind::Double)),
                Instruction::Dstore_1 => Some((1, FastValueKind::Double)),
                Instruction::Dstore_2 => Some((2, FastValueKind::Double)),
                Instruction::Dstore_3 => Some((3, FastValueKind::Double)),
                Instruction::Dstore(i) => Some((usize::from(*i), FastValueKind::Double)),
                Instruction::Dstore_w(i) => Some((usize::from(*i), FastValueKind::Double)),
                Instruction::Astore_0 => Some((0, FastValueKind::Object)),
                Instruction::Astore_1 => Some((1, FastValueKind::Object)),
                Instruction::Astore_2 => Some((2, FastValueKind::Object)),
                Instruction::Astore_3 => Some((3, FastValueKind::Object)),
                Instruction::Astore(i) => Some((usize::from(*i), FastValueKind::Object)),
                Instruction::Astore_w(i) => Some((usize::from(*i), FastValueKind::Object)),
                _ => None,
            };
            if let Some((idx, kind)) = write
                && idx < state.len()
            {
                if idx > 0
                    && matches!(
                        state[idx - 1],
                        SlotType::Exact(FastValueKind::Long | FastValueKind::Double)
                    )
                {
                    state[idx - 1] = SlotType::Conflict;
                }
                state[idx] = SlotType::Exact(kind);
                if matches!(kind, FastValueKind::Long | FastValueKind::Double)
                    && idx + 1 < state.len()
                {
                    state[idx + 1] = SlotType::Conflict;
                }
            }
        }

        let mut out = AHashMap::default();
        if target_bcis.is_empty() || self.leaders.is_empty() {
            return out;
        }
        let n = self.leaders.len();
        let pc_of_ins: Vec<usize> = Instruction::with_offsets(instructions)
            .map(|(pc, _)| pc)
            .collect();
        let mut in_states: Vec<Vec<SlotType>> = vec![vec![SlotType::Bot; max_locals]; n];
        let Some(&start_block_idx) = self.leader_index.get(&entry_bci) else {
            return out;
        };
        in_states[start_block_idx].fill(SlotType::Conflict);
        for &(slot, st) in param_slots {
            if slot < max_locals {
                let kind = match st {
                    StackType::Reference => FastValueKind::Object,
                    StackType::Primitive(types::I32) => FastValueKind::Int,
                    StackType::Primitive(types::I64) => FastValueKind::Long,
                    StackType::Primitive(types::F32) => FastValueKind::Float,
                    StackType::Primitive(types::F64) => FastValueKind::Double,
                    StackType::Primitive(_) => continue,
                };
                in_states[start_block_idx][slot] = SlotType::Exact(kind);
            }
        }

        let mut worklist = VecDeque::new();
        let mut in_queue = vec![false; n];
        worklist.push_back(start_block_idx);
        in_queue[start_block_idx] = true;

        let merge_into = |dst: &mut [SlotType], src: &[SlotType]| -> bool {
            let mut changed = false;
            for (d, &s) in dst.iter_mut().zip(src.iter()) {
                let joined = d.join(s);
                if joined != *d {
                    *d = joined;
                    changed = true;
                }
            }
            changed
        };

        while let Some(bi) = worklist.pop_front() {
            in_queue[bi] = false;
            let mut cur = in_states[bi].clone();
            let (start_idx, end_idx) = self.block_ranges[bi];
            for ins_idx in start_idx..end_idx {
                if !exception_table.is_empty() {
                    let pc_u16 = u16::try_from(pc_of_ins[ins_idx]).unwrap_or(u16::MAX);
                    for entry in exception_table {
                        if entry.range_pc.contains(&pc_u16)
                            && let Some(&hbi) =
                                self.leader_index.get(&usize::from(entry.handler_pc))
                            && merge_into(&mut in_states[hbi], &cur)
                            && !in_queue[hbi]
                        {
                            in_queue[hbi] = true;
                            worklist.push_back(hbi);
                        }
                    }
                }
                apply_local_write(&mut cur, &instructions[ins_idx]);
            }
            for &succ_bi in &self.succs[bi] {
                if merge_into(&mut in_states[succ_bi], &cur) && !in_queue[succ_bi] {
                    in_queue[succ_bi] = true;
                    worklist.push_back(succ_bi);
                }
            }
        }

        for bi in 0..n {
            if in_states[bi].iter().all(|&s| s == SlotType::Bot) {
                continue;
            }
            let mut cur = in_states[bi].clone();
            let (start_idx, end_idx) = self.block_ranges[bi];
            for ins_idx in start_idx..end_idx {
                let bci = pc_of_ins[ins_idx];
                if target_bcis.contains(&bci) {
                    let mut live = Vec::new();
                    for (slot, &st) in cur.iter().enumerate() {
                        if let SlotType::Exact(kind) = st
                            && let Ok(slot_u16) = u16::try_from(slot)
                        {
                            live.push((slot_u16, kind));
                        }
                    }
                    out.insert(bci, live);
                }
                apply_local_write(&mut cur, &instructions[ins_idx]);
            }
        }

        out
    }
}

/// Loop upper-bound expression recognized in a counted-loop header.
#[derive(Clone, Copy, Debug)]
pub(super) enum LoopBound {
    /// Bound is a loop-invariant `int` local variable (`iload limit_local`).
    Local(usize),
    /// Bound is a compile-time `i32` constant.
    Const(i32),
    /// Bound is `arr.length` for a loop-invariant array local (`aload arr_local; arraylength`).
    ArrayLength(usize),
}

/// Loop induction-variable step expression recognized in a counted loop.
#[derive(Clone, Copy, Debug)]
pub(super) enum LoopStep {
    /// Constant positive `iinc iv, step` (`step >= 1`).
    Const(i32),
    /// Loop-invariant `int` local variable (`iload iv; iload step_local; iadd; istore iv`).
    Local(usize),
}

/// Guarded array range requirement `[iv + min_off, iv + max_off]` for a loop-invariant array local.
#[derive(Clone, Copy, Debug)]
pub(super) struct GuardedArrayRange {
    pub(super) arr_local: usize,
    pub(super) min_off: i32,
    pub(super) max_off: i32,
}

/// Pure, versionable inner counted loop whose pre-loop guard enables eliminating all checked array
/// bounds & null checks inside the cloned fast loop body.
#[derive(Debug)]
pub(super) struct VersionedCountedLoop {
    /// Bytecode offset of the loop header (`header_pc`).
    pub(super) header_pc: usize,
    /// Inclusive instruction slice `(start_idx, end_idx)` covering all blocks in the loop.
    pub(super) start_ins_idx: usize,
    pub(super) end_ins_idx: usize,
    /// Bytecode offsets of all blocks belonging to this loop.
    pub(super) loop_block_pcs: AHashSet<usize>,
    /// Induction variable Java local slot.
    pub(super) iv_local: usize,
    /// Loop upper bound expression.
    pub(super) bound: LoopBound,
    /// `true` for `iv < bound` (`if_icmpge exit`); `false` for `iv <= bound` (`if_icmpgt exit`).
    pub(super) strict_lt: bool,
    /// Positive induction-variable step.
    pub(super) step: LoopStep,
    /// Pre-loop guard array checks required to enter the unchecked fast version.
    pub(super) guarded_arrays: Vec<GuardedArrayRange>,
    /// Exact bytecode offsets (`*aload` / primitive `*astore`) whose null + bounds checks can be
    /// skipped inside the fast loop version.
    pub(super) elided_bcis: AHashSet<usize>,
}

/// Detects pure inner counted loops eligible for pre-loop range-check versioning.
pub(super) fn detect_versioned_counted_loops(
    cfg: &BytecodeCfg,
    instructions: &[Instruction],
    exception_table: &[ExceptionTableEntry],
    block_stack_params: &AHashMap<usize, Vec<(cranelift::prelude::Type, bool)>>,
    constant_pool: &ConstantPool<'_>,
    inliner: &dyn InlineProvider,
    declaring_class_ptr: usize,
    method_kind_flags: i32,
) -> Vec<VersionedCountedLoop> {
    let pc_of_ins: Vec<usize> = Instruction::with_offsets(instructions)
        .map(|(pc, _)| pc)
        .collect();

    // Collect backedges grouped by loop header block index.
    let mut header_backedges: AHashMap<usize, Vec<usize>> = AHashMap::default();
    for bi in 0..cfg.leaders.len() {
        for &succ in &cfg.succs[bi] {
            if cfg.dominates_idx(succ, bi) {
                header_backedges.entry(succ).or_default().push(bi);
            }
        }
    }

    let mut result = Vec::new();
    let mut claimed_blocks: AHashSet<usize> = AHashSet::default();

    // Sort candidate headers deterministically (inner loops have higher header PCs, so process
    // from highest header PC downward to prefer innermost loops when nested!).
    let mut headers: Vec<usize> = header_backedges.keys().copied().collect();
    headers.sort_unstable_by(|a, b| b.cmp(a));

    for header_bi in headers {
        let backedges = &header_backedges[&header_bi];
        let header_pc = cfg.leaders[header_bi];
        // Require empty Java operand stack at loop header and at least one pre-header entry.
        if !block_stack_params
            .get(&header_pc)
            .is_some_and(Vec::is_empty)
        {
            continue;
        }
        if cfg.handler_blocks.contains(&header_bi) {
            continue;
        }
        let has_preheader = cfg.preds[header_bi]
            .iter()
            .any(|&p| !backedges.contains(&p));
        if !has_preheader {
            continue;
        }

        // Compute natural loop block set via backward DFS from all backedge tails.
        let mut loop_bis: AHashSet<usize> = AHashSet::default();
        loop_bis.insert(header_bi);
        let mut work = Vec::new();
        for &tail in backedges {
            if loop_bis.insert(tail) {
                work.push(tail);
            }
        }
        while let Some(cur) = work.pop() {
            for &p in &cfg.preds[cur] {
                if loop_bis.insert(p) {
                    work.push(p);
                }
            }
        }

        // Skip if overlaps any already-claimed inner loop or has multiple entries or nested loops.
        if loop_bis.iter().any(|b| claimed_blocks.contains(b)) {
            continue;
        }
        let mut valid_structure = true;
        let mut min_bi = usize::MAX;
        let mut max_bi = 0usize;
        for &bi in &loop_bis {
            min_bi = min_bi.min(bi);
            max_bi = max_bi.max(bi);
            if cfg.handler_blocks.contains(&bi) {
                valid_structure = false;
                break;
            }
            if bi != header_bi && cfg.preds[bi].iter().any(|p| !loop_bis.contains(p)) {
                valid_structure = false;
                break;
            }
            // Reject nested loops inside this loop.
            for &s in &cfg.succs[bi] {
                if loop_bis.contains(&s) && s != header_bi && cfg.dominates_idx(s, bi) {
                    valid_structure = false;
                    break;
                }
            }
            if !valid_structure {
                break;
            }
        }
        // Require header to be the first block in a contiguous block range so slice emission is exact.
        if !valid_structure || min_bi != header_bi || (max_bi - min_bi + 1) != loop_bis.len() {
            continue;
        }

        let start_ins_idx = cfg.block_ranges[min_bi].0;
        let end_ins_idx = cfg.block_ranges[max_bi].1;
        if start_ins_idx >= end_ins_idx || end_ins_idx > instructions.len() {
            continue;
        }
        let loop_start_pc = pc_of_ins[start_ins_idx];
        let loop_end_pc = pc_of_ins[end_ins_idx - 1];

        // Reject loops covered by any exception handler.
        if exception_table.iter().any(|e| {
            let rs = usize::from(e.range_pc.start);
            let re = usize::from(e.range_pc.end);
            rs <= loop_end_pc && re > loop_start_pc
        }) {
            continue;
        }

        // Verify the loop body consumes ZERO inline-cache slots and has no calls/allocs/monitors.
        let mut pure_loop = true;
        for ins in &instructions[start_ins_idx..end_ins_idx] {
            if instruction_disqualifies_versioning(
                ins,
                constant_pool,
                inliner,
                declaring_class_ptr,
                method_kind_flags,
            ) {
                pure_loop = false;
                break;
            }
        }
        if !pure_loop {
            continue;
        }

        // Parse canonical counted-loop header condition.
        let (h_start, h_end) = cfg.block_ranges[header_bi];
        let header_ins = &instructions[h_start..h_end];
        let Some((iv_local, bound, strict_lt, exit_pc)) =
            parse_header_condition(header_ins, &pc_of_ins[h_start..h_end])
        else {
            continue;
        };
        if cfg
            .leader_index
            .get(&exit_pc)
            .is_some_and(|bi| loop_bis.contains(bi))
        {
            continue;
        }

        // Collect all locals modified anywhere in the loop and find the unique IV update.
        let Some((modified_locals, step, iv_update_ins_idx)) = analyze_loop_modifications(
            &instructions[start_ins_idx..end_ins_idx],
            start_ins_idx,
            iv_local,
        ) else {
            continue;
        };

        // Bound and step locals must be loop-invariant!
        match bound {
            LoopBound::Local(l) | LoopBound::ArrayLength(l) if modified_locals.contains(&l) => {
                continue;
            }
            _ => {}
        }
        if let LoopStep::Local(step_local) = step
            && (modified_locals.contains(&step_local) || step_local == iv_local)
        {
            continue;
        }

        // Symbolically simulate stack over loop blocks to find all `arr[iv + const_off]` accesses.
        let (guarded_arrays, elided_bcis) = find_rce_accesses(
            cfg,
            instructions,
            &pc_of_ins,
            constant_pool,
            header_bi,
            &loop_bis,
            iv_local,
            iv_update_ins_idx,
            &modified_locals,
        );
        if elided_bcis.is_empty() || guarded_arrays.is_empty() || guarded_arrays.len() > 8 {
            continue;
        }

        let loop_block_pcs: AHashSet<usize> = loop_bis.iter().map(|&bi| cfg.leaders[bi]).collect();
        claimed_blocks.extend(loop_bis);
        result.push(VersionedCountedLoop {
            header_pc,
            start_ins_idx,
            end_ins_idx,
            loop_block_pcs,
            iv_local,
            bound,
            strict_lt,
            step,
            guarded_arrays,
            elided_bcis,
        });
    }

    result
}

fn instruction_disqualifies_versioning(
    ins: &Instruction,
    constant_pool: &ConstantPool<'_>,
    inliner: &dyn InlineProvider,
    declaring_class_ptr: usize,
    method_kind_flags: i32,
) -> bool {
    match ins {
        Instruction::New(_)
        | Instruction::Newarray(_)
        | Instruction::Anewarray(_)
        | Instruction::Multianewarray(_, _)
        | Instruction::Checkcast(_)
        | Instruction::Instanceof(_)
        | Instruction::Aastore
        | Instruction::Invokedynamic(_)
        | Instruction::Invokestatic(_)
        | Instruction::Invokespecial(_)
        | Instruction::Invokevirtual(_)
        | Instruction::Invokeinterface(_, _)
        | Instruction::Monitorenter
        | Instruction::Monitorexit
        | Instruction::Athrow
        | Instruction::Putstatic(_) => true,
        Instruction::Ldc(idx) => !matches!(
            constant_pool.get(u16::from(*idx)),
            Some(
                ristretto_classfile::Constant::Integer(_)
                    | ristretto_classfile::Constant::Float(_)
                    | ristretto_classfile::Constant::Long(_)
                    | ristretto_classfile::Constant::Double(_)
            )
        ),
        Instruction::Ldc_w(idx) => !matches!(
            constant_pool.get(*idx),
            Some(
                ristretto_classfile::Constant::Integer(_)
                    | ristretto_classfile::Constant::Float(_)
                    | ristretto_classfile::Constant::Long(_)
                    | ristretto_classfile::Constant::Double(_)
            )
        ),
        Instruction::Getfield(idx) => inliner
            .resolve_instance_field(declaring_class_ptr, *idx)
            .is_none(),
        Instruction::Putfield(idx) => !matches!(
            inliner.resolve_instance_field(declaring_class_ptr, *idx),
            Some(r)
                if !r.is_final
                    || (method_kind_flags == (1 << 30)
                        && declaring_class_ptr == r.declaring_class_ptr)
        ),
        Instruction::Getstatic(idx) => inliner
            .resolve_static_field(declaring_class_ptr, *idx)
            .is_none(),
        _ => false,
    }
}

fn iload_index(ins: &Instruction) -> Option<usize> {
    match ins {
        Instruction::Iload_0 => Some(0),
        Instruction::Iload_1 => Some(1),
        Instruction::Iload_2 => Some(2),
        Instruction::Iload_3 => Some(3),
        Instruction::Iload(i) => Some(usize::from(*i)),
        Instruction::Iload_w(i) => Some(usize::from(*i)),
        _ => None,
    }
}

fn aload_index(ins: &Instruction) -> Option<usize> {
    match ins {
        Instruction::Aload_0 => Some(0),
        Instruction::Aload_1 => Some(1),
        Instruction::Aload_2 => Some(2),
        Instruction::Aload_3 => Some(3),
        Instruction::Aload(i) => Some(usize::from(*i)),
        Instruction::Aload_w(i) => Some(usize::from(*i)),
        _ => None,
    }
}

fn istore_index(ins: &Instruction) -> Option<usize> {
    match ins {
        Instruction::Istore_0 => Some(0),
        Instruction::Istore_1 => Some(1),
        Instruction::Istore_2 => Some(2),
        Instruction::Istore_3 => Some(3),
        Instruction::Istore(i) => Some(usize::from(*i)),
        Instruction::Istore_w(i) => Some(usize::from(*i)),
        _ => None,
    }
}

fn int_const_value(ins: &Instruction) -> Option<i32> {
    match ins {
        Instruction::Iconst_m1 => Some(-1),
        Instruction::Iconst_0 => Some(0),
        Instruction::Iconst_1 => Some(1),
        Instruction::Iconst_2 => Some(2),
        Instruction::Iconst_3 => Some(3),
        Instruction::Iconst_4 => Some(4),
        Instruction::Iconst_5 => Some(5),
        Instruction::Bipush(v) => Some(i32::from(*v)),
        Instruction::Sipush(v) => Some(i32::from(*v)),
        _ => None,
    }
}

fn written_local(ins: &Instruction) -> [Option<usize>; 2] {
    let (idx, wide) = match ins {
        Instruction::Istore_0 | Instruction::Fstore_0 | Instruction::Astore_0 => (0, false),
        Instruction::Istore_1 | Instruction::Fstore_1 | Instruction::Astore_1 => (1, false),
        Instruction::Istore_2 | Instruction::Fstore_2 | Instruction::Astore_2 => (2, false),
        Instruction::Istore_3 | Instruction::Fstore_3 | Instruction::Astore_3 => (3, false),
        Instruction::Istore(i)
        | Instruction::Fstore(i)
        | Instruction::Astore(i)
        | Instruction::Iinc(i, _) => (usize::from(*i), false),
        Instruction::Istore_w(i)
        | Instruction::Fstore_w(i)
        | Instruction::Astore_w(i)
        | Instruction::Iinc_w(i, _) => (usize::from(*i), false),
        Instruction::Lstore_0 | Instruction::Dstore_0 => (0, true),
        Instruction::Lstore_1 | Instruction::Dstore_1 => (1, true),
        Instruction::Lstore_2 | Instruction::Dstore_2 => (2, true),
        Instruction::Lstore_3 | Instruction::Dstore_3 => (3, true),
        Instruction::Lstore(i) | Instruction::Dstore(i) => (usize::from(*i), true),
        Instruction::Lstore_w(i) | Instruction::Dstore_w(i) => (usize::from(*i), true),
        _ => return [None, None],
    };
    [Some(idx), wide.then_some(idx + 1)]
}

fn parse_header_condition(
    header_ins: &[Instruction],
    header_pcs: &[usize],
) -> Option<(usize, LoopBound, bool, usize)> {
    let (strict_lt, rel_off, branch_pc) = match (header_ins.last()?, *header_pcs.last()?) {
        (Instruction::If_icmpge(off), pc) => (true, *off, pc),
        (Instruction::If_icmpgt(off), pc) => (false, *off, pc),
        _ => return None,
    };
    let exit_pc = usize::try_from(i64::try_from(branch_pc).ok()? + i64::from(rel_off)).ok()?;

    // Case 1: `[iload iv, iload limit, if_icmpge/gt]`
    if let [first, second, _] = header_ins {
        let iv = iload_index(first)?;
        if let Some(lim) = iload_index(second) {
            return Some((iv, LoopBound::Local(lim), strict_lt, exit_pc));
        }
        if let Some(c) = int_const_value(second) {
            return Some((iv, LoopBound::Const(c), strict_lt, exit_pc));
        }
    }
    // Case 2: `[iload iv, aload arr, arraylength, if_icmpge/gt]`
    if let [first, second, Instruction::Arraylength, _] = header_ins
        && let Some(iv) = iload_index(first)
        && let Some(arr) = aload_index(second)
    {
        return Some((iv, LoopBound::ArrayLength(arr), strict_lt, exit_pc));
    }
    None
}

fn analyze_loop_modifications(
    loop_ins: &[Instruction],
    base_idx: usize,
    iv_local: usize,
) -> Option<(AHashSet<usize>, LoopStep, usize)> {
    let mut modified = AHashSet::default();
    let mut iv_step: Option<(LoopStep, usize)> = None;

    for (rel, ins) in loop_ins.iter().enumerate() {
        let abs = base_idx + rel;
        for local in written_local(ins).into_iter().flatten() {
            modified.insert(local);
            if local == iv_local {
                if iv_step.is_some() {
                    // Multiple updates to `iv` inside the loop — bail out conservatively.
                    return None;
                }
                match ins {
                    Instruction::Iinc(i, d) if usize::from(*i) == iv_local && *d > 0 => {
                        iv_step = Some((LoopStep::Const(i32::from(*d)), abs));
                    }
                    Instruction::Iinc_w(i, d) if usize::from(*i) == iv_local && *d > 0 => {
                        iv_step = Some((LoopStep::Const(i32::from(*d)), abs));
                    }
                    _ if istore_index(ins) == Some(iv_local) && rel >= 3 => {
                        // Recognize `iload iv; iload step_local; iadd; istore iv` (e.g. Sieve `k += i`)
                        // or `iload iv; iconst/bipush k; iadd; istore iv`.
                        let prev3 = &loop_ins[rel - 3..rel];
                        if matches!(prev3[2], Instruction::Iadd) {
                            let (a, b) = (&prev3[0], &prev3[1]);
                            let step = if iload_index(a) == Some(iv_local) {
                                iload_index(b).map(LoopStep::Local).or_else(|| {
                                    int_const_value(b).filter(|&c| c > 0).map(LoopStep::Const)
                                })
                            } else if iload_index(b) == Some(iv_local) {
                                iload_index(a).map(LoopStep::Local).or_else(|| {
                                    int_const_value(a).filter(|&c| c > 0).map(LoopStep::Const)
                                })
                            } else {
                                None
                            };
                            let step = step?;
                            iv_step = Some((step, abs));
                        } else {
                            return None;
                        }
                    }
                    _ => return None,
                }
            }
        }
    }

    let (step, update_idx) = iv_step?;
    Some((modified, step, update_idx))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SymVal {
    Unknown,
    LocalRef(usize),
    IvPlus(i32),
    IntConst(i32),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SymSlot {
    val: SymVal,
    cat2: bool,
}

const SYM_CAT1: SymSlot = SymSlot {
    val: SymVal::Unknown,
    cat2: false,
};
const SYM_CAT2: SymSlot = SymSlot {
    val: SymVal::Unknown,
    cat2: true,
};

fn merge_sym(a: SymSlot, b: SymSlot) -> SymSlot {
    if a == b {
        a
    } else {
        SymSlot {
            val: SymVal::Unknown,
            cat2: a.cat2 && b.cat2,
        }
    }
}

fn field_is_cat2(constant_pool: &ConstantPool<'_>, cp_idx: u16) -> bool {
    crate::instruction::resolve_field_descriptor(constant_pool, cp_idx)
        .is_ok_and(|desc| matches!(desc.as_bytes().first(), Some(b'J' | b'D')))
}

fn find_rce_accesses(
    cfg: &BytecodeCfg,
    instructions: &[Instruction],
    pc_of_ins: &[usize],
    constant_pool: &ConstantPool<'_>,
    header_bi: usize,
    loop_bis: &AHashSet<usize>,
    iv_local: usize,
    iv_update_ins_idx: usize,
    modified_locals: &AHashSet<usize>,
) -> (Vec<GuardedArrayRange>, AHashSet<usize>) {
    // Track per-block entry symbolic stack and whether `iv` may already have been updated.
    let mut entry_stacks: AHashMap<usize, (Vec<SymSlot>, bool)> = AHashMap::default();
    entry_stacks.insert(header_bi, (Vec::new(), false));
    let mut worklist = vec![header_bi];

    let mut array_ranges: AHashMap<usize, (i32, i32)> = AHashMap::default();
    let mut elided_bcis: AHashSet<usize> = AHashSet::default();
    // Track any bci where a path reached it with an unproven index/array (must NOT elide!).
    let mut disqualified_bcis: AHashSet<usize> = AHashSet::default();

    while let Some(bi) = worklist.pop() {
        let Some((mut stack, mut iv_modified)) = entry_stacks.get(&bi).cloned() else {
            continue;
        };
        let (start_idx, end_idx) = cfg.block_ranges[bi];
        for ins_idx in start_idx..end_idx {
            let ins = &instructions[ins_idx];
            let bci = pc_of_ins[ins_idx];
            if ins_idx == iv_update_ins_idx {
                iv_modified = true;
            }
            match ins {
                ins if aload_index(ins).is_some() => {
                    let idx = aload_index(ins).unwrap_or(0);
                    let val = if modified_locals.contains(&idx) {
                        SymVal::Unknown
                    } else {
                        SymVal::LocalRef(idx)
                    };
                    stack.push(SymSlot { val, cat2: false });
                }
                ins if iload_index(ins).is_some() => {
                    let idx = iload_index(ins).unwrap_or(0);
                    let val = if idx == iv_local && !iv_modified {
                        SymVal::IvPlus(0)
                    } else {
                        SymVal::Unknown
                    };
                    stack.push(SymSlot { val, cat2: false });
                }
                ins if int_const_value(ins).is_some() => {
                    stack.push(SymSlot {
                        val: SymVal::IntConst(int_const_value(ins).unwrap_or(0)),
                        cat2: false,
                    });
                }
                Instruction::Iadd => {
                    let b = stack.pop().unwrap_or(SYM_CAT1).val;
                    let a = stack.pop().unwrap_or(SYM_CAT1).val;
                    let val = match (a, b) {
                        (SymVal::IvPlus(o), SymVal::IntConst(c))
                        | (SymVal::IntConst(c), SymVal::IvPlus(o)) => o
                            .checked_add(c)
                            .filter(|&v| (-16..=16).contains(&v))
                            .map_or(SymVal::Unknown, SymVal::IvPlus),
                        _ => SymVal::Unknown,
                    };
                    stack.push(SymSlot { val, cat2: false });
                }
                Instruction::Isub => {
                    let b = stack.pop().unwrap_or(SYM_CAT1).val;
                    let a = stack.pop().unwrap_or(SYM_CAT1).val;
                    let val = match (a, b) {
                        (SymVal::IvPlus(o), SymVal::IntConst(c)) => o
                            .checked_sub(c)
                            .filter(|&v| (-16..=16).contains(&v))
                            .map_or(SymVal::Unknown, SymVal::IvPlus),
                        _ => SymVal::Unknown,
                    };
                    stack.push(SymSlot { val, cat2: false });
                }
                Instruction::Dup => {
                    let top = stack.last().copied().unwrap_or(SYM_CAT1);
                    stack.push(top);
                }
                Instruction::Dup2 => {
                    // Handles both cat-2 single-slot dup2 and `aload arr; iload idx; dup2` (`a[i] += ...`).
                    if let Some(&top) = stack.last() {
                        if top.cat2 {
                            stack.push(top);
                        } else if stack.len() >= 2 {
                            let a = stack[stack.len() - 2];
                            stack.push(a);
                            stack.push(top);
                        } else {
                            stack.push(SYM_CAT1);
                        }
                    }
                }
                Instruction::Dup_x1 => {
                    if stack.len() >= 2 {
                        let v1 = stack.pop().unwrap_or(SYM_CAT1);
                        let v2 = stack.pop().unwrap_or(SYM_CAT1);
                        stack.push(v1);
                        stack.push(v2);
                        stack.push(v1);
                    }
                }
                Instruction::Dup_x2 => {
                    if let Some(v1) = stack.pop()
                        && let Some(v2) = stack.pop()
                    {
                        if v2.cat2 {
                            stack.push(v1);
                            stack.push(v2);
                            stack.push(v1);
                        } else if let Some(v3) = stack.pop() {
                            stack.push(v1);
                            stack.push(v3);
                            stack.push(v2);
                            stack.push(v1);
                        }
                    }
                }
                Instruction::Dup2_x1 => {
                    if let Some(v1) = stack.pop() {
                        if v1.cat2 {
                            if let Some(v2) = stack.pop() {
                                stack.push(v1);
                                stack.push(v2);
                                stack.push(v1);
                            }
                        } else if let (Some(v2), Some(v3)) = (stack.pop(), stack.pop()) {
                            stack.push(v2);
                            stack.push(v1);
                            stack.push(v3);
                            stack.push(v2);
                            stack.push(v1);
                        }
                    }
                }
                Instruction::Dup2_x2 => {
                    if let Some(v1) = stack.pop() {
                        if v1.cat2 {
                            if let Some(v2) = stack.pop() {
                                if v2.cat2 {
                                    stack.push(v1);
                                    stack.push(v2);
                                    stack.push(v1);
                                } else if let Some(v3) = stack.pop() {
                                    stack.push(v1);
                                    stack.push(v3);
                                    stack.push(v2);
                                    stack.push(v1);
                                }
                            }
                        } else if let Some(v2) = stack.pop()
                            && let Some(v3) = stack.pop()
                        {
                            if v3.cat2 {
                                stack.push(v2);
                                stack.push(v1);
                                stack.push(v3);
                                stack.push(v2);
                                stack.push(v1);
                            } else if let Some(v4) = stack.pop() {
                                stack.push(v2);
                                stack.push(v1);
                                stack.push(v4);
                                stack.push(v3);
                                stack.push(v2);
                                stack.push(v1);
                            }
                        }
                    }
                }
                Instruction::Pop => {
                    let _ = stack.pop();
                }
                Instruction::Pop2 => {
                    if let Some(top) = stack.pop()
                        && !top.cat2
                    {
                        let _ = stack.pop();
                    }
                }
                Instruction::Swap => {
                    let len = stack.len();
                    if len >= 2 {
                        stack.swap(len - 1, len - 2);
                    }
                }
                Instruction::Iaload
                | Instruction::Laload
                | Instruction::Faload
                | Instruction::Daload
                | Instruction::Aaload
                | Instruction::Baload
                | Instruction::Caload
                | Instruction::Saload => {
                    let idx_sym = stack.pop().unwrap_or(SYM_CAT1).val;
                    let arr_sym = stack.pop().unwrap_or(SYM_CAT1).val;
                    if let (SymVal::LocalRef(arr_local), SymVal::IvPlus(off)) = (arr_sym, idx_sym) {
                        elided_bcis.insert(bci);
                        array_ranges
                            .entry(arr_local)
                            .and_modify(|(mn, mx)| {
                                *mn = (*mn).min(off);
                                *mx = (*mx).max(off);
                            })
                            .or_insert((off, off));
                    } else {
                        disqualified_bcis.insert(bci);
                    }
                    let cat2 = matches!(ins, Instruction::Laload | Instruction::Daload);
                    stack.push(if cat2 { SYM_CAT2 } else { SYM_CAT1 });
                }
                Instruction::Iastore
                | Instruction::Lastore
                | Instruction::Fastore
                | Instruction::Dastore
                | Instruction::Bastore
                | Instruction::Castore
                | Instruction::Sastore => {
                    let _val = stack.pop();
                    let idx_sym = stack.pop().unwrap_or(SYM_CAT1).val;
                    let arr_sym = stack.pop().unwrap_or(SYM_CAT1).val;
                    if let (SymVal::LocalRef(arr_local), SymVal::IvPlus(off)) = (arr_sym, idx_sym) {
                        elided_bcis.insert(bci);
                        array_ranges
                            .entry(arr_local)
                            .and_modify(|(mn, mx)| {
                                *mn = (*mn).min(off);
                                *mx = (*mx).max(off);
                            })
                            .or_insert((off, off));
                    } else {
                        disqualified_bcis.insert(bci);
                    }
                }
                Instruction::Getfield(idx) => {
                    let _ = stack.pop();
                    let cat2 = field_is_cat2(constant_pool, *idx);
                    stack.push(if cat2 { SYM_CAT2 } else { SYM_CAT1 });
                }
                Instruction::Getstatic(idx) => {
                    let cat2 = field_is_cat2(constant_pool, *idx);
                    stack.push(if cat2 { SYM_CAT2 } else { SYM_CAT1 });
                }
                // Generic stack-depth effect for all other pure instructions inside the loop.
                other => {
                    let (pops, push_slot) = generic_stack_effect(other);
                    for _ in 0..pops {
                        let _ = stack.pop();
                    }
                    if let Some(slot) = push_slot {
                        stack.push(slot);
                    }
                }
            }
        }

        for &succ in &cfg.succs[bi] {
            if !loop_bis.contains(&succ) || succ == header_bi {
                continue;
            }
            match entry_stacks.get_mut(&succ) {
                None => {
                    entry_stacks.insert(succ, (stack.clone(), iv_modified));
                    worklist.push(succ);
                }
                Some((existing_stack, existing_mod)) => {
                    let mut changed = if iv_modified && !*existing_mod {
                        *existing_mod = true;
                        true
                    } else {
                        false
                    };
                    if existing_stack.len() == stack.len() {
                        for (slot, &incoming) in existing_stack.iter_mut().zip(&stack) {
                            let merged = merge_sym(*slot, incoming);
                            if merged != *slot {
                                *slot = merged;
                                changed = true;
                            }
                        }
                    } else {
                        for slot in existing_stack.iter_mut() {
                            if slot.val != SymVal::Unknown {
                                slot.val = SymVal::Unknown;
                                changed = true;
                            }
                        }
                    }
                    if changed {
                        worklist.push(succ);
                    }
                }
            }
        }
    }

    for bad in disqualified_bcis {
        elided_bcis.remove(&bad);
    }

    let mut guarded: Vec<GuardedArrayRange> = array_ranges
        .into_iter()
        .map(|(arr_local, (min_off, max_off))| GuardedArrayRange {
            arr_local,
            min_off,
            max_off,
        })
        .collect();
    guarded.sort_unstable_by_key(|g| g.arr_local);
    (guarded, elided_bcis)
}

/// Conservative `(pops, push_slot)` for pure JVM instructions inside a loop.
fn generic_stack_effect(ins: &Instruction) -> (usize, Option<SymSlot>) {
    match ins {
        Instruction::Lconst_0
        | Instruction::Lconst_1
        | Instruction::Dconst_0
        | Instruction::Dconst_1
        | Instruction::Ldc2_w(_)
        | Instruction::Lload(_)
        | Instruction::Dload(_)
        | Instruction::Lload_0
        | Instruction::Lload_1
        | Instruction::Lload_2
        | Instruction::Lload_3
        | Instruction::Dload_0
        | Instruction::Dload_1
        | Instruction::Dload_2
        | Instruction::Dload_3
        | Instruction::Lload_w(_)
        | Instruction::Dload_w(_) => (0, Some(SYM_CAT2)),
        Instruction::Aconst_null
        | Instruction::Iconst_m1
        | Instruction::Iconst_0
        | Instruction::Iconst_1
        | Instruction::Iconst_2
        | Instruction::Iconst_3
        | Instruction::Iconst_4
        | Instruction::Iconst_5
        | Instruction::Fconst_0
        | Instruction::Fconst_1
        | Instruction::Fconst_2
        | Instruction::Bipush(_)
        | Instruction::Sipush(_)
        | Instruction::Ldc(_)
        | Instruction::Ldc_w(_)
        | Instruction::Iload(_)
        | Instruction::Fload(_)
        | Instruction::Aload(_)
        | Instruction::Iload_0
        | Instruction::Iload_1
        | Instruction::Iload_2
        | Instruction::Iload_3
        | Instruction::Fload_0
        | Instruction::Fload_1
        | Instruction::Fload_2
        | Instruction::Fload_3
        | Instruction::Aload_0
        | Instruction::Aload_1
        | Instruction::Aload_2
        | Instruction::Aload_3
        | Instruction::Iload_w(_)
        | Instruction::Fload_w(_)
        | Instruction::Aload_w(_) => (0, Some(SYM_CAT1)),
        Instruction::Istore(_)
        | Instruction::Lstore(_)
        | Instruction::Fstore(_)
        | Instruction::Dstore(_)
        | Instruction::Astore(_)
        | Instruction::Istore_0
        | Instruction::Istore_1
        | Instruction::Istore_2
        | Instruction::Istore_3
        | Instruction::Lstore_0
        | Instruction::Lstore_1
        | Instruction::Lstore_2
        | Instruction::Lstore_3
        | Instruction::Fstore_0
        | Instruction::Fstore_1
        | Instruction::Fstore_2
        | Instruction::Fstore_3
        | Instruction::Dstore_0
        | Instruction::Dstore_1
        | Instruction::Dstore_2
        | Instruction::Dstore_3
        | Instruction::Astore_0
        | Instruction::Astore_1
        | Instruction::Astore_2
        | Instruction::Astore_3
        | Instruction::Istore_w(_)
        | Instruction::Lstore_w(_)
        | Instruction::Fstore_w(_)
        | Instruction::Dstore_w(_)
        | Instruction::Astore_w(_)
        | Instruction::Ifeq(_)
        | Instruction::Ifne(_)
        | Instruction::Iflt(_)
        | Instruction::Ifge(_)
        | Instruction::Ifgt(_)
        | Instruction::Ifle(_)
        | Instruction::Ifnull(_)
        | Instruction::Ifnonnull(_)
        | Instruction::Tableswitch(_)
        | Instruction::Lookupswitch(_)
        | Instruction::Ireturn
        | Instruction::Lreturn
        | Instruction::Freturn
        | Instruction::Dreturn
        | Instruction::Areturn => (1, None),
        Instruction::If_icmpeq(_)
        | Instruction::If_icmpne(_)
        | Instruction::If_icmplt(_)
        | Instruction::If_icmpge(_)
        | Instruction::If_icmpgt(_)
        | Instruction::If_icmple(_)
        | Instruction::If_acmpeq(_)
        | Instruction::If_acmpne(_)
        | Instruction::Putfield(_) => (2, None),
        Instruction::Lneg
        | Instruction::Dneg
        | Instruction::I2l
        | Instruction::I2d
        | Instruction::F2l
        | Instruction::F2d
        | Instruction::L2d
        | Instruction::D2l => (1, Some(SYM_CAT2)),
        Instruction::Ineg
        | Instruction::Fneg
        | Instruction::I2f
        | Instruction::L2i
        | Instruction::L2f
        | Instruction::F2i
        | Instruction::D2i
        | Instruction::D2f
        | Instruction::I2b
        | Instruction::I2c
        | Instruction::I2s
        | Instruction::Arraylength => (1, Some(SYM_CAT1)),
        Instruction::Ladd
        | Instruction::Dadd
        | Instruction::Lsub
        | Instruction::Dsub
        | Instruction::Lmul
        | Instruction::Dmul
        | Instruction::Ldiv
        | Instruction::Ddiv
        | Instruction::Lrem
        | Instruction::Drem
        | Instruction::Lshl
        | Instruction::Lshr
        | Instruction::Lushr
        | Instruction::Land
        | Instruction::Lor
        | Instruction::Lxor => (2, Some(SYM_CAT2)),
        Instruction::Iadd
        | Instruction::Fadd
        | Instruction::Isub
        | Instruction::Fsub
        | Instruction::Imul
        | Instruction::Fmul
        | Instruction::Idiv
        | Instruction::Fdiv
        | Instruction::Irem
        | Instruction::Frem
        | Instruction::Ishl
        | Instruction::Ishr
        | Instruction::Iushr
        | Instruction::Iand
        | Instruction::Ior
        | Instruction::Ixor
        | Instruction::Lcmp
        | Instruction::Fcmpl
        | Instruction::Fcmpg
        | Instruction::Dcmpl
        | Instruction::Dcmpg => (2, Some(SYM_CAT1)),
        _ => (0, None),
    }
}
