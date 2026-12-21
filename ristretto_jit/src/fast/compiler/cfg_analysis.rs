//! Bytecode CFG, dominator tree, and counted-loop range-check elimination (RCE) analysis.

mod loop_rce;

pub(super) use loop_rce::{
    ArraySource, LoopBound, LoopStep, VersionedCountedLoop, detect_versioned_counted_loops,
};

use crate::Result;
use crate::control_flow_graph::{InstructionControlFlow, falls_through};
use ahash::{AHashMap, AHashSet};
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

        // Build full CFG edges (normal edges + exception-table edges from any `try`-covered
        // block to its covering catch handler) for dominance computation so blocks reachable
        // via BOTH normal exits and catch handlers never falsely inherit mid-`try` dominators.
        let mut dom_succs = succs.clone();
        let mut dom_preds = preds.clone();
        if !exception_table.is_empty() {
            for (bi, &(start_idx, end_idx)) in block_ranges.iter().enumerate() {
                for &ins_pc in &pc_to_ins_idx[start_idx..end_idx] {
                    let Ok(pc_u16) = u16::try_from(ins_pc) else {
                        continue;
                    };
                    for entry in exception_table {
                        if entry.range_pc.contains(&pc_u16)
                            && let Some(&h_bi) = leader_index.get(&usize::from(entry.handler_pc))
                            && !dom_succs[bi].contains(&h_bi)
                        {
                            dom_succs[bi].push(h_bi);
                            dom_preds[h_bi].push(bi);
                        }
                    }
                }
            }
        }

        // Compute RPO over full CFG (including exception edges) starting at `entry_bci`.
        let mut visited = vec![false; n];
        let mut postorder = Vec::with_capacity(n);
        if let Some(&entry_bi) = leader_index.get(&entry_bci) {
            let mut stack: Vec<(usize, usize)> = vec![(entry_bi, 0)];
            visited[entry_bi] = true;
            while let Some((node, next_edge)) = stack.last_mut() {
                let node_idx = *node;
                if *next_edge < dom_succs[node_idx].len() {
                    let child = dom_succs[node_idx][*next_edge];
                    *next_edge += 1;
                    if !visited[child] {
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
                    for &p in &dom_preds[bi] {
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

    /// Returns `true` if block `dom_pc` dominates block `node_pc` (reflexive).
    #[inline]
    pub(super) fn dominates_pc(&self, dom_pc: usize, node_pc: usize) -> bool {
        let (Some(&a), Some(&b)) = (
            self.leader_index.get(&dom_pc),
            self.leader_index.get(&node_pc),
        ) else {
            return false;
        };
        self.dominates_idx(a, b)
    }

    /// Returns all live normal predecessor PCs of `bci` after pruning unreachable blocks and
    /// constant-folded branch edges in `analysis`, or `None` if `bci` is an exception handler or
    /// has no live predecessors.
    pub(super) fn live_preds_pc(
        &self,
        bci: usize,
        instructions: &[Instruction],
        pc_of_ins: &[usize],
        analysis: Option<&super::pipeline::BytecodeAnalysis>,
    ) -> Option<Vec<usize>> {
        let &bi = self.leader_index.get(&bci)?;
        if self.handler_blocks.contains(&bi) || self.preds[bi].is_empty() {
            return None;
        }
        let mut live = Vec::with_capacity(self.preds[bi].len());
        for &p in &self.preds[bi] {
            if let Some(a) = analysis {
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
            }
            live.push(self.leaders[p]);
        }
        (!live.is_empty()).then_some(live)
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

    /// Returns the set of bytecode block leader PCs reachable (via zero or more normal edges)
    /// from any exception handler in this CFG. Blocks outside this set can never be entered via
    /// an exception edge, so normal-exit facts of every dominating block strictly dominate them.
    pub(super) fn catch_reachable_pcs(&self) -> AHashSet<usize> {
        let mut reachable_idx = AHashSet::default();
        if self.handler_blocks.is_empty() {
            return reachable_idx;
        }
        let mut queue = std::collections::VecDeque::new();
        for &h in &self.handler_blocks {
            if reachable_idx.insert(h) {
                queue.push_back(h);
            }
        }
        while let Some(bi) = queue.pop_front() {
            for &succ in &self.succs[bi] {
                if reachable_idx.insert(succ) {
                    queue.push_back(succ);
                }
            }
        }
        reachable_idx
            .into_iter()
            .map(|bi| self.leaders[bi])
            .collect()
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
