//! CFG analysis and Beyond-Relooper structurization for Cranelift IR -> WebAssembly.
//!
//! Computes reverse-postorder (RPO) ordering (with cold blocks placed after hot blocks for better
//! fallthrough locality), natural loop membership, and dominator-tree merge children so reducible
//! CLIF functions lower directly into nested Wasm `block`/`loop`/`if`/`br`/`br_if`/`br_table`
//! without any state-machine dispatch variable. Rare irreducible CFGs fall back cleanly to a
//! sound flat `loop { br_table $pc }` dispatcher.

use ahash::{AHashMap, AHashSet};
use cranelift::codegen::dominator_tree::DominatorTree;
use cranelift::codegen::ir::{Block, Function, InstructionData};

/// Precomputed CFG and dominator-tree metadata driving WebAssembly structured control-flow emission.
pub(crate) struct StructuredCfg {
    /// Reachable blocks in reverse-postorder starting with the function entry block.
    pub(crate) rpo: Vec<Block>,
    /// RPO position (`0..rpo.len()`) for each reachable block.
    pub(crate) rpo_pos: AHashMap<Block, usize>,
    /// Predecessors for each reachable block (unique reachable predecessors).
    pub(crate) preds: AHashMap<Block, Vec<Block>>,
    /// Immediate dominator of each reachable block (except entry).
    pub(crate) idom: AHashMap<Block, Block>,
    /// `true` if every backedge `u -> v` (`rpo_pos[v] <= rpo_pos[u]`) satisfies `v` dominates `u`.
    pub(crate) is_reducible: bool,
    /// `true` for loop headers (blocks with at least one incoming backedge).
    pub(crate) is_loop_header: AHashSet<Block>,
    /// For each loop header `h`, the exact set of blocks inside the natural loop of `h`.
    pub(crate) loop_nodes: AHashMap<Block, AHashSet<Block>>,
    /// Blocks wrapped in an enclosing Wasm `block $b` inside their immediate dominator (`>= 2`
    /// forward predecessors OR targeted by a `br_table` in their immediate dominator).
    pub(crate) is_block_wrapped: AHashSet<Block>,
    /// For each block `b`, its block-wrapped dominator-tree children that lie OUTSIDE `b`'s loop
    /// (sorted in ascending RPO order; emitted outermost = highest RPO).
    pub(crate) outer_merge_children: AHashMap<Block, Vec<Block>>,
    /// For each loop header `b`, its block-wrapped dominator-tree children that lie INSIDE `b`'s
    /// natural loop (sorted in ascending RPO order; emitted outermost = highest RPO).
    pub(crate) inner_merge_children: AHashMap<Block, Vec<Block>>,
}

/// Collects the distinct successor blocks of `block`'s terminator instruction.
pub(crate) fn block_successors(func: &Function, block: Block) -> Vec<Block> {
    let Some(term) = func.layout.last_inst(block) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut push_unique = |b: Block| {
        if !out.contains(&b) {
            out.push(b);
        }
    };
    match &func.dfg.insts[term] {
        InstructionData::Jump { destination, .. } => {
            push_unique(destination.block(&func.dfg.value_lists));
        }
        InstructionData::Brif { blocks, .. } => {
            let t = blocks[0].block(&func.dfg.value_lists);
            let e = blocks[1].block(&func.dfg.value_lists);
            // Visit cold blocks first in DFS so reverse-postorder keeps hot blocks adjacent.
            if func.layout.is_cold(e) && !func.layout.is_cold(t) {
                push_unique(e);
                push_unique(t);
            } else {
                push_unique(t);
                push_unique(e);
            }
        }
        InstructionData::BranchTable { table, .. } => {
            if let Some(jt) = func.stencil.dfg.jump_tables.get(*table) {
                push_unique(jt.default_block().block(&func.dfg.value_lists));
                for bc in jt.as_slice() {
                    push_unique(bc.block(&func.dfg.value_lists));
                }
            }
        }
        _ => {}
    }
    out
}

/// Returns `true` if `block` terminates with a `br_table`.
fn is_br_table_block(func: &Function, block: Block) -> bool {
    func.layout
        .last_inst(block)
        .is_some_and(|term| matches!(func.dfg.insts[term], InstructionData::BranchTable { .. }))
}

/// Computes reverse-postorder (RPO) over blocks reachable from `entry`.
///
/// Because [`block_successors`] orders cold targets before hot targets, visiting successors in
/// order places cold blocks earlier in postorder and therefore later in RPO (keeping hot blocks
/// adjacent for better fallthrough locality).
fn compute_rpo(func: &Function, entry: Block) -> Vec<Block> {
    let mut visited: AHashSet<Block> = AHashSet::default();
    let mut postorder: Vec<Block> = Vec::new();
    let mut dfs_stack: Vec<(Block, Vec<Block>, usize)> = Vec::new();
    visited.insert(entry);
    dfs_stack.push((entry, block_successors(func, entry), 0));
    while let Some((blk, succs, idx)) = dfs_stack.last_mut() {
        if let Some(&next) = succs.get(*idx) {
            *idx += 1;
            if visited.insert(next) {
                let next_succs = block_successors(func, next);
                dfs_stack.push((next, next_succs, 0));
            }
        } else {
            postorder.push(*blk);
            dfs_stack.pop();
        }
    }
    postorder.reverse();
    postorder
}

/// Computes exact natural loop membership for every loop header in a reducible CFG.
fn compute_natural_loops(
    backedge_sources: &AHashMap<Block, Vec<Block>>,
    preds: &AHashMap<Block, Vec<Block>>,
) -> AHashMap<Block, AHashSet<Block>> {
    let mut loop_nodes: AHashMap<Block, AHashSet<Block>> = AHashMap::default();
    for (&header, sources) in backedge_sources {
        let mut members: AHashSet<Block> = AHashSet::default();
        members.insert(header);
        let mut worklist: Vec<Block> = Vec::new();
        for &src in sources {
            if members.insert(src) {
                worklist.push(src);
            }
        }
        while let Some(cur) = worklist.pop() {
            if let Some(cur_preds) = preds.get(&cur) {
                for &p in cur_preds {
                    if members.insert(p) {
                        worklist.push(p);
                    }
                }
            }
        }
        loop_nodes.insert(header, members);
    }
    loop_nodes
}

/// Block-wrapped merge nodes partitioned into inner-loop and outer-loop dominator-tree children.
struct MergeChildren {
    wrapped: AHashSet<Block>,
    outer: AHashMap<Block, Vec<Block>>,
    inner: AHashMap<Block, Vec<Block>>,
}

/// Identifies block-wrapped merge targets and partitions them into inner-loop and outer-loop
/// dominator-tree merge children (sorted in ascending RPO order).
fn compute_merge_children(
    func: &Function,
    entry: Block,
    rpo: &[Block],
    forward_pred_count: &AHashMap<Block, usize>,
    idom: &AHashMap<Block, Block>,
    is_reducible: bool,
    loop_nodes: &AHashMap<Block, AHashSet<Block>>,
) -> MergeChildren {
    let mut is_block_wrapped: AHashSet<Block> = AHashSet::default();
    for &b in rpo {
        if b != entry && forward_pred_count.get(&b).copied().unwrap_or(0) >= 2 {
            is_block_wrapped.insert(b);
        }
    }
    for &b in rpo {
        if is_br_table_block(func, b) {
            for target in block_successors(func, b) {
                if target != entry && idom.get(&target).copied() == Some(b) {
                    is_block_wrapped.insert(target);
                }
            }
        }
    }

    let mut outer_merge_children: AHashMap<Block, Vec<Block>> = AHashMap::default();
    let mut inner_merge_children: AHashMap<Block, Vec<Block>> = AHashMap::default();
    if is_reducible {
        for &child in rpo {
            if !is_block_wrapped.contains(&child) {
                continue;
            }
            let Some(&parent) = idom.get(&child) else {
                continue;
            };
            if loop_nodes
                .get(&parent)
                .is_some_and(|members| members.contains(&child))
            {
                inner_merge_children.entry(parent).or_default().push(child);
            } else {
                outer_merge_children.entry(parent).or_default().push(child);
            }
        }
    }
    MergeChildren {
        wrapped: is_block_wrapped,
        outer: outer_merge_children,
        inner: inner_merge_children,
    }
}

impl StructuredCfg {
    /// Analyzes `func` and `domtree` to build the structured control-flow plan.
    pub(crate) fn analyze(func: &Function, domtree: &DominatorTree) -> Self {
        let Some(entry) = func.layout.entry_block() else {
            return Self {
                rpo: Vec::new(),
                rpo_pos: AHashMap::default(),
                preds: AHashMap::default(),
                idom: AHashMap::default(),
                is_reducible: true,
                is_loop_header: AHashSet::default(),
                loop_nodes: AHashMap::default(),
                is_block_wrapped: AHashSet::default(),
                outer_merge_children: AHashMap::default(),
                inner_merge_children: AHashMap::default(),
            };
        };

        // 1. Iterative DFS postorder -> reverse postorder (RPO).
        let rpo = compute_rpo(func, entry);
        let mut rpo_pos: AHashMap<Block, usize> = AHashMap::with_capacity(rpo.len());
        for (i, &b) in rpo.iter().enumerate() {
            rpo_pos.insert(b, i);
        }

        // 2. Collect reachable predecessors, forward predecessors, backedges, and reducibility.
        let mut preds: AHashMap<Block, Vec<Block>> = AHashMap::with_capacity(rpo.len());
        let mut forward_pred_count: AHashMap<Block, usize> = AHashMap::with_capacity(rpo.len());
        let mut backedge_sources: AHashMap<Block, Vec<Block>> = AHashMap::default();
        let mut is_reducible = true;

        for &b in &rpo {
            preds.entry(b).or_default();
        }
        for &u in &rpo {
            let Some(&u_pos) = rpo_pos.get(&u) else {
                continue;
            };
            for v in block_successors(func, u) {
                let Some(&v_pos) = rpo_pos.get(&v) else {
                    continue;
                };
                preds.entry(v).or_default().push(u);
                if v_pos <= u_pos {
                    backedge_sources.entry(v).or_default().push(u);
                    if !domtree.dominates(v, u, &func.layout) {
                        is_reducible = false;
                    }
                } else {
                    *forward_pred_count.entry(v).or_insert(0) += 1;
                }
            }
        }

        // 3. Extract immediate dominators from Cranelift's `DominatorTree`.
        let mut idom: AHashMap<Block, Block> = AHashMap::with_capacity(rpo.len());
        for &b in &rpo {
            if b != entry
                && let Some(dom_blk) = domtree.idom(b)
            {
                idom.insert(b, dom_blk);
            }
        }

        // 4. Compute natural loop membership for every loop header (when reducible).
        let is_loop_header: AHashSet<Block> = backedge_sources.keys().copied().collect();
        let loop_nodes = if is_reducible {
            compute_natural_loops(&backedge_sources, &preds)
        } else {
            AHashMap::default()
        };

        // 5-6. Identify block-wrapped merge children and partition them inside/outside loops.
        let MergeChildren {
            wrapped: is_block_wrapped,
            outer: outer_merge_children,
            inner: inner_merge_children,
        } = compute_merge_children(
            func,
            entry,
            &rpo,
            &forward_pred_count,
            &idom,
            is_reducible,
            &loop_nodes,
        );

        Self {
            rpo,
            rpo_pos,
            preds,
            idom,
            is_reducible,
            is_loop_header,
            loop_nodes,
            is_block_wrapped,
            outer_merge_children,
            inner_merge_children,
        }
    }

    /// Returns `true` if `target` should be emitted directly inline inside `src`'s branch arm
    /// rather than jumping to a Wasm label.
    #[inline]
    pub(crate) fn should_inline(&self, src: Block, target: Block) -> bool {
        if !self.is_reducible {
            return false;
        }
        // Only forward edges to non-wrapped dominator children are inlined.
        let src_pos = self.rpo_pos.get(&src).copied().unwrap_or(usize::MAX);
        let dst_pos = self.rpo_pos.get(&target).copied().unwrap_or(0);
        dst_pos > src_pos
            && !self.is_block_wrapped.contains(&target)
            && self.idom.get(&target).copied() == Some(src)
    }
}
